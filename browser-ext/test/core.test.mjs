// node --test browser-ext/test
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const here = dirname(fileURLToPath(import.meta.url));
const N = require('../core/normalize.js');
const L = require('../core/layout.js');
const T = require('../core/timeline.js');

// ---------------- 归一与相似 ----------------
test('normalize: 全角、繁简、标点、末尾玩梗括号、叠字', () => {
  assert.equal(N.normalizeForDedup('我方戰爭巨獸已部署！'), '我方战争巨兽已部署');
  assert.equal(N.normalizeForDedup('超时空自爆卡车（bushi）'), '超时空自爆卡车');
  assert.equal(N.normalizeForDedup('超时空自爆卡车('), '超时空自爆卡车');
  assert.equal(N.normalizeForDedup('ＡＢＣ 哈哈哈哈'), 'abc哈哈');
  assert.equal(N.normalizeForDedup('6666666'), '66');
  assert.equal(N.normalizeForDedup('？？？'), '?');
  assert.equal(N.normalizeForDedup('好 ×3'), '好');
});

test('similar: 近似合并但不误合数字不同或太短的', () => {
  const s = (a, b) => N.areSimilar(N.normalizeForDedup(a), N.normalizeForDedup(b));
  assert.ok(s('战争巨兽已部署', '我方战争巨兽已部署'));
  assert.ok(s('恐惧来源于火力不足', '一切恐惧来源于火力不足'));
  assert.ok(!s('第1死', '第2死'));
  assert.ok(!s('土豆:我没意见', '巨兽:我没意见'));
  assert.ok(!s('好耶', '好的'));
  assert.equal(N.formatMerged('好 ×2', 5), '好 ×5');
  assert.ok(N.heatScore(3, 1, 1) > N.heatScore(1, 1, 1));
});

// ---------------- 时间跟随 ----------------
test('parseBiliUrl: BV 号与分 P', () => {
  assert.deepEqual(T.parseBiliUrl('https://www.bilibili.com/video/BV1Km421H7J3'), { bvid: 'BV1Km421H7J3', p: 1 });
  assert.deepEqual(T.parseBiliUrl('https://www.bilibili.com/video/BV1Km421H7J3/?p=3&t=60'), { bvid: 'BV1Km421H7J3', p: 3 });
  assert.deepEqual(T.parseBiliUrl('https://www.bilibili.com/video/BV1Zp421S739?spm_id_from=333&vd_source=x'), {
    bvid: 'BV1Zp421S739',
    p: 1,
  });
  assert.equal(T.parseBiliUrl('https://www.bilibili.com/list/watchlater'), null);
  assert.equal(T.parseBiliUrl('https://example.com/video/BV1Km421H7J3'), null);
  assert.equal(T.parseBiliUrl('not a url'), null);
});

test('SeekDetector: 连续播放、倍速、暂停都不算跳转；拖动算', () => {
  const d = new T.SeekDetector(1200);
  assert.equal(d.update(10_000, 0, 1, false), true); // 首帧
  assert.equal(d.update(10_016, 16, 1, false), false);
  assert.equal(d.update(10_048, 32, 2, false), false); // 2 倍速
  assert.equal(d.update(10_048, 5_000, 1, true), false); // 暂停 5 秒
  assert.equal(d.update(70_000, 5_016, 1, false), true); // 向后拖
  assert.equal(d.update(30_000, 5_032, 1, false), true); // 向前拖
  assert.equal(d.update(30_016, 5_048, 1, false), false);
  // 标签页在后台被节流 10 秒后恢复：视频也走了 10 秒，不算跳转
  assert.equal(d.update(40_016, 15_048, 1, false), false);
});

test('prepareItems: 过滤来源、补默认值、按时间排序', () => {
  const items = T.prepareItems(
    [
      { t_ms: 2000, text: 'b', source: 'A', mode: 5, color: 255 },
      { t_ms: 1000, text: 'a', source: 'B' },
      { t_ms: 1500, text: '', source: 'A' },
    ],
    ['B']
  );
  assert.equal(items.length, 1);
  assert.equal(items[0].mode, 5);
  assert.equal(T.colorCss(0xfe0302), '#fe0302');
  assert.equal(T.strokeFor(0x000000), 'rgba(255,255,255,0.85)');
});

// ---------------- 排布 ----------------
function engine(opts) {
  return new L.LayoutEngine(Object.assign({ width: 1280, height: 720, measure: L.approxMeasure }, opts));
}

function assertNoOverlapOver(e, t0, t1, step) {
  let maxVisible = 0;
  for (let t = t0; t <= t1; t += step) {
    e.advance(t);
    const vis = e.visibleAt(t);
    maxVisible = Math.max(maxVisible, vis.length);
    const bad = L.findOverlaps(vis);
    assert.equal(bad.length, 0, `t=${t} 重叠: ${bad.map(([a, b]) => a.text + ' / ' + b.text).join('; ')}`);
    for (const v of vis) assert.equal(v.y % L.ROW_QUANTUM_PX, 0, `行没有按 4px 量化: y=${v.y}`);
    assert.ok(vis.length <= e.maxVisible(), `同屏 ${vis.length} 超过上限 ${e.maxVisible()}`);
  }
  return maxVisible;
}

const BURST_TEXTS = [
  '前方高能',
  '伊内丝：难道她真是个天才？',
  '我方戰爭巨獸已部署',
  '我方战争巨兽已部署',
  '6',
  '战术规划：卓越',
  '超时空自爆卡车（bushi）',
  'W 你在干什么',
  '哈哈哈哈哈哈',
  '巨兽表示我没意见',
  '泪目',
  '“我们还有最后一个办法……”',
];

function burst(n, t0, spanMs) {
  const out = [];
  for (let i = 0; i < n; i++) {
    out.push({
      t: t0 + Math.floor((i * spanMs) / n),
      text: BURST_TEXTS[i % BURST_TEXTS.length] + '！'.repeat(i % 3),
      mode: i % 9 === 0 ? 5 : i % 13 === 0 ? 4 : 1,
      color: i % 7 === 0 ? 0xfe0302 : 0xffffff,
      fontsize: 25,
      source: i % 2 ? 'BV1eT421X7Nc#p1' : 'BV1Zp421S739#p1',
      weight: (i * 7) % 11,
      merged_count: i % 17 === 0 ? 3 : 1,
    });
  }
  return out;
}

test('爆点 60 条/3 秒：任意时刻零相交、行 4px 量化、不超同屏上限、出现 ×N', () => {
  for (const [w, h, area] of [
    [1280, 720, 0.5],
    [640, 360, 0.5],
    [1920, 1080, 1],
    [854, 480, 0.25],
  ]) {
    const e = engine({ width: w, height: h, areaFrac: area });
    e.setItems(burst(60, 10_000, 3_000));
    e.seek(9_000);
    const maxVis = assertNoOverlapOver(e, 9_000, 24_000, 1000 / 60);
    assert.ok(maxVis >= 2, `${w}x${h} 至少要显示几条`);
    assert.ok(e.stats.merged > 0, '同句/近似句应合并');
  }
  const e = engine();
  e.setItems(burst(60, 10_000, 3_000));
  e.seek(11_500);
  const texts = e.visibleAt(11_500).map((v) => v.text);
  assert.ok(texts.some((t) => / ×\d+$/.test(t)), texts.join(' | '));
});

test('热度挑选：同屏放不下时，合并数高的弹幕优先留下', () => {
  const e = engine({ width: 640, height: 120, areaFrac: 1, maxVisible: 2, maxDeferMs: 0 });
  const items = [];
  for (let i = 0; i < 6; i++) {
    items.push({ t: 1000, text: '普通弹幕' + '甲乙丙丁戊己'[i], mode: 1, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 1 });
  }
  items.push({ t: 1100, text: '大家都在刷的那句', mode: 1, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 9 });
  e.setItems(items);
  e.seek(1500);
  const vis = e.visibleAt(1500).map((v) => v.text);
  assert.ok(vis.includes('大家都在刷的那句 ×9'), vis.join(' | '));
  assert.ok(vis.length <= 2);
});

test('暂停：同一视频时间画面不变；拖动后与连续播放的位置一致', () => {
  const items = [];
  for (let i = 0; i < 40; i++) {
    items.push({ t: 2000 + i * 900, text: '弹幕' + i, mode: 1, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 1 });
  }
  const a = engine();
  a.setItems(items);
  a.seek(0);
  for (let t = 0; t <= 20_000; t += 16) a.advance(t);
  a.advance(20_000);
  const before = JSON.stringify(a.visibleAt(20_000));
  a.advance(20_000);
  a.advance(20_000);
  assert.equal(JSON.stringify(a.visibleAt(20_000)), before, '暂停时位置应不变');

  const b = engine();
  b.setItems(items);
  b.seek(20_000); // 直接拖到 20s
  const strip = (v) => v.map(({ text, x, y }) => ({ text, x: Math.round(x), y })).sort((p, q) => p.text.localeCompare(q.text));
  assert.deepEqual(strip(b.visibleAt(20_000)), strip(a.visibleAt(20_000)));

  // 往回拖：advance 自己也会识别并重排
  b.advance(5_000);
  assert.ok(b.visibleAt(5_000).every((v) => v.text !== '弹幕30'));
  assert.ok(b.visibleAt(5_000).some((v) => v.text === '弹幕2'));
});

test('倍速：位置只取决于视频时间', () => {
  const items = [{ t: 1000, text: '测试', mode: 1, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 1 }];
  const e = engine();
  e.setItems(items);
  e.seek(0);
  e.advance(1000);
  const x0 = e.visibleAt(1000)[0].x;
  e.advance(4500);
  const x1 = e.visibleAt(4500)[0].x;
  assert.equal(x0, 1280);
  assert.ok(Math.abs(x0 - x1 - (1280 + L.approxMeasure('测试', 25)) / 2) < 1);
});

test('顶部弹幕配额满了转成滚动，底部弹幕从显示区下沿往上排', () => {
  const items = [];
  for (let i = 0; i < 8; i++) {
    items.push({ t: 1000 + i * 10, text: '顶部弹幕' + i, mode: 5, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 1 });
  }
  for (let i = 0; i < 2; i++) {
    items.push({ t: 1000 + i * 10, text: ['这句台词好戳我', '下面也来一条吧'][i], mode: 4, color: 0xffffff, fontsize: 25, weight: 1, merged_count: 1 });
  }
  const e = engine({ areaFrac: 1 });
  e.setItems(items);
  e.seek(1500);
  const vis = e.visibleAt(1500);
  const tops = vis.filter((v) => v.mode === 5);
  assert.ok(tops.length <= 4 && tops.length >= 1);
  assert.ok(vis.some((v) => v.mode === 1 && v.text.startsWith('顶部弹幕')), '多出来的顶部弹幕转滚动');
  const bottoms = vis.filter((v) => v.mode === 4);
  assert.equal(bottoms.length, 2);
  assert.ok(bottoms.every((v) => v.y > 720 * 0.5));
  assert.equal(L.findOverlaps(vis).length, 0);
});

test('真实弹幕轨（设 DMC_SAMPLE_JSON 指向服务返回的 JSON 时）：整段播放零相交', { skip: !process.env.DMC_SAMPLE_JSON }, () => {
  const body = JSON.parse(readFileSync(process.env.DMC_SAMPLE_JSON, 'utf8'));
  const items = T.prepareItems(body.danmaku, []);
  const e = engine();
  e.setItems(items);
  e.seek(items[0].t);
  assertNoOverlapOver(e, items[0].t, items[items.length - 1].t + 10_000, 50);
});

test('油猴脚本与扩展源文件同步', async () => {
  const { buildUserscript, OUT, lf } = await import('../tools/build-userscript.mjs');
  assert.equal(lf(readFileSync(OUT, 'utf8')), buildUserscript(), '请运行 node browser-ext/tools/build-userscript.mjs');
  const manifest = JSON.parse(readFileSync(join(here, '..', 'manifest.json'), 'utf8'));
  const js = manifest.content_scripts[0].js;
  assert.deepEqual(js.slice(0, 4), ['core/normalize.js', 'core/layout.js', 'core/timeline.js', 'content/overlay.js']);
});
