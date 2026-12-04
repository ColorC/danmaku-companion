// ==UserScript==
// @name         弹幕伴玩 · 剧情弹幕叠加
// @namespace    danmaku-companion
// @version      0.1.0
// @description  在 B 站剧情视频上叠加同一段剧情在其他视频里的弹幕（按台词对齐，数据来自本机 dmc web-sync 服务）。与 browser-ext 扩展等价。
// @match        https://www.bilibili.com/video/*
// @connect      127.0.0.1
// @connect      localhost
// @grant        GM_xmlhttpRequest
// @grant        GM_getValue
// @grant        GM_setValue
// @run-at       document-idle
// @noframes
// ==/UserScript==
// 本文件由 browser-ext/tools/build-userscript.mjs 生成，请改源文件后重新生成。

// ---- core/normalize.js ----
// 弹幕文本归一与相似判断（与 crates/dmc-overlay/src/dedup.rs 同一套规则），以及热度分。
(function () {
  'use strict';
  const DMC = (globalThis.DMC = globalThis.DMC || {});

  const TRAD = {
    '戰': '战', '爭': '争', '獸': '兽', '說': '说', '這': '这', '個': '个', '們': '们', '嗎': '吗',
    '麼': '么', '來': '来', '為': '为', '發': '发', '擊': '击', '無': '无', '時': '时', '點': '点',
    '會': '会', '對': '对', '開': '开', '關': '关', '裡': '里', '裏': '里', '學': '学', '國': '国',
    '機': '机', '氣': '气', '進': '进', '過': '过', '還': '还', '沒': '没', '動': '动', '實': '实',
    '體': '体', '見': '见', '聽': '听', '寫': '写', '讀': '读', '問': '问', '題': '题', '聲': '声',
    '應': '应', '該': '该', '樣': '样', '頭': '头', '難': '难', '龍': '龙', '劍': '剑', '彈': '弹',
    '號': '号', '總': '总', '終': '终', '與': '与', '車': '车', '砲': '炮', '飛': '飞', '艦': '舰',
    '裝': '装', '傳': '传', '萬': '万', '歲': '岁', '經': '经', '網': '网', '腦': '脑',
  };

  // 同 dedup.rs is_ignorable_punct（全角 ASCII 已先转半角）。
  const PUNCT = new Set(Array.from('!?.,:;~-_/\\"\'`()[]<>{}。，、：；～…·—“”‘’（）【】《》「」『』'));

  function stripCountSuffix(raw) {
    const t = String(raw).trimEnd();
    const m = t.match(/^(.*?)\s×(\d+)$/);
    return m ? m[1].trimEnd() : t;
  }

  function formatMerged(text, count) {
    const base = stripCountSuffix(text);
    return count > 1 ? `${base} ×${count}` : base;
  }

  function normalizeChar(ch) {
    const code = ch.codePointAt(0);
    let c = ch;
    if (code >= 0xff01 && code <= 0xff5e) c = String.fromCodePoint(code - 0xfee0);
    c = c.toLowerCase();
    return TRAD[c] || c;
  }

  // 末尾短括号玩梗标签：（bushi）、[doge]、（无端联想）、孤立的「（」（同 dedup.rs strip_trailing_bracket_tags）
  function stripTrailingBracketTags(chars) {
    const openers = { ')': '(', ']': '[', '】': '【', '）': '（' };
    for (;;) {
      const last = chars[chars.length - 1];
      if (last === undefined) return;
      if ((last === '(' || last === '[' || last === '【' || last === '（') && chars.length > 4) {
        chars.pop();
        continue;
      }
      const open = openers[last];
      if (!open) return;
      const openPos = chars.lastIndexOf(open);
      if (openPos < 0) return;
      const innerLen = Math.max(0, chars.length - (openPos + 2));
      if (openPos >= 4 && innerLen <= 8) {
        chars.length = openPos;
        continue;
      }
      return;
    }
  }

  function normalizeForDedup(raw) {
    const base = stripCountSuffix(raw).trim();
    if (!base) return '';
    const cleaned = [];
    for (const ch of base) {
      if (/\s/.test(ch) || ch === '　' || ch === '​') continue;
      cleaned.push(normalizeChar(ch));
    }
    stripTrailingBracketTags(cleaned);
    let out = '';
    let prev = null;
    let run = 0;
    for (const ch of cleaned) {
      if (PUNCT.has(ch)) continue;
      if (ch === prev) {
        run++;
        if (run <= 2) out += ch;
      } else {
        prev = ch;
        run = 1;
        out += ch;
      }
    }
    if (!out) {
      let p = null;
      for (const ch of cleaned) {
        if (ch !== p) { out += ch; p = ch; }
      }
    }
    return out;
  }

  function levenshtein(a, b) {
    const m = a.length, n = b.length;
    let prev = new Array(n + 1);
    let cur = new Array(n + 1);
    for (let j = 0; j <= n; j++) prev[j] = j;
    for (let i = 1; i <= m; i++) {
      cur[0] = i;
      for (let j = 1; j <= n; j++) {
        cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
      }
      [prev, cur] = [cur, prev];
    }
    return prev[n];
  }

  function areSimilar(na, nb) {
    if (!na || !nb) return false;
    if (na === nb) return true;
    const a = Array.from(na), b = Array.from(nb);
    const minLen = Math.min(a.length, b.length), maxLen = Math.max(a.length, b.length);
    if (minLen < 4) return false;
    const digits = (arr) => arr.filter((c) => c >= '0' && c <= '9').join('');
    if (digits(a) !== digits(b)) return false;
    const ratio = minLen / maxLen;
    if (ratio < 0.65) return false;
    if (minLen >= 5 && ratio >= 0.68 && (na.includes(nb) || nb.includes(na))) return true;
    const dist = levenshtein(a, b);
    const sim = 1 - dist / maxLen;
    if (maxLen >= 6) return sim >= 0.75;
    return minLen >= 5 && dist <= 1;
  }

  // 与 dmc-overlay scheduler::compute_heat_score 同式（网页没有规则优先级，priority 取 0）。
  function heatScore(mergedCount, repeatCount, weight) {
    const total = Math.max(repeatCount || 1, mergedCount || 1, 1);
    const repeatScore = ((total - 1) * 18) / (1 + 0.15 * (total - 1)) + Math.max(0, (mergedCount || 1) - 1) * 6;
    const w = Math.min(15, Math.max(1, weight || 0));
    return repeatScore + w * 1.5;
  }

  DMC.normalize = { stripCountSuffix, formatMerged, normalizeForDedup, areSimilar, heatScore, levenshtein };
  if (typeof module === 'object' && module.exports) module.exports = DMC.normalize;
})();

// ---- core/layout.js ----
// 网页弹幕排布：与 crates/dmc-overlay/src/layout.rs + scheduler.rs（W9）同一原理。
// - 纵向按 4 像素量化行，任意两条可见弹幕的包围盒在任何时刻都不相交（时空精确碰撞，端点判定）；
// - 同一小段时间里相同/近似的弹幕合并成「文本 ×N」；
// - 放不下时按热度挑选，热度低的最多延后 maxDeferMs，再放不下就丢弃；
// - 同屏条数上限随播放器尺寸自适应，乘以密度。
// 所有位置都是「视频时间」的纯函数：暂停时画面不动，倍速时同步加快，拖动进度后从拖动点前回放重排。
(function () {
  'use strict';
  const DMC = (globalThis.DMC = globalThis.DMC || {});
  const N = DMC.normalize || (typeof require === 'function' ? require('./normalize.js') : null);

  const ROW_QUANTUM_PX = 4;
  const TOP_QUOTA_FRAC = 0.45;
  const TOP_QUOTA_MAX = 4;

  const DEFAULTS = {
    width: 1280,
    height: 720,
    areaFrac: 0.5, // 显示区域：从顶部起占播放器高度的比例
    density: 1.0, // 0.1..1，同屏上限倍率
    maxVisible: null, // 手动上限；null = 随尺寸自适应
    scrollMs: 7000, // 滚动弹幕横穿时长（B 站做法：时长固定，长句更快）
    fixedMs: 4000, // 顶部/底部弹幕停留时长
    maxDeferMs: 2500,
    bucketMs: 250,
    hGap: 24,
    vGap: 6,
    topMargin: 4,
    fontPx: 25, // fontsize=25 对应的像素
    lineHeight: 1.125, // 与 B 站 .bili-danmaku-x-dm 的 line-height 一致
    merge: true,
    mergeWindowMs: 2500,
    measure: approxMeasure,
  };

  function approxMeasure(text, px) {
    let w = 0;
    for (const ch of String(text)) w += ch.charCodeAt(0) < 0x2e80 ? px * 0.56 : px;
    return w;
  }

  const qUp = (v) => Math.ceil(v / ROW_QUANTUM_PX - 1e-6) * ROW_QUANTUM_PX;
  const qDown = (v) => Math.floor(v / ROW_QUANTUM_PX + 1e-6) * ROW_QUANTUM_PX;

  function xAt(a, t) {
    const dt = Math.min(Math.max(t - a.t0, 0), a.dur);
    return a.x0 - a.v * dt;
  }
  const endOf = (a) => a.t0 + a.dur;

  // 两个线性运动的矩形在重叠时段内是否相交（带水平/竖直间隙）。相对位移是线性的，只需看两端。
  function collide(a, b, hGap, vGap) {
    if (a.y + a.h + vGap <= b.y || b.y + b.h + vGap <= a.y) return false;
    const ts = Math.max(a.t0, b.t0);
    const te = Math.min(endOf(a), endOf(b));
    if (ts >= te - 1e-6) return false;
    const dS = xAt(a, ts) - xAt(b, ts);
    const dE = xAt(a, te) - xAt(b, te);
    return Math.min(dS, dE) < b.w + hGap && Math.max(dS, dE) > -(a.w + hGap);
  }

  class LayoutEngine {
    constructor(opts) {
      this.o = Object.assign({}, DEFAULTS, opts || {});
      this.items = [];
      this.nextId = 1;
      this.stats = { placed: 0, merged: 0, dropped: 0, deferred: 0, seeks: 0 };
      this.reset(0);
    }

    configure(opts) {
      Object.assign(this.o, opts || {});
    }

    /** items: [{t, text, mode, color, fontsize, source, weight, merged_count}]，按 t 排序后保存。 */
    setItems(items) {
      this.items = items
        .map((x, i) => Object.assign({}, x, { _i: i, norm: x.norm || N.normalizeForDedup(x.text) }))
        .sort((a, b) => a.t - b.t || a._i - b._i);
    }

    lookbackMs() {
      return this.o.scrollMs * 1.6 + this.o.fixedMs + this.o.maxDeferMs + 1000;
    }

    reset(t) {
      this.active = [];
      this.pending = [];
      const start = Math.max(0, t - this.lookbackMs());
      this.cursor = lowerBound(this.items, start);
      this.nextBucket = Math.floor(start / this.o.bucketMs) * this.o.bucketMs;
      this.lastT = t;
    }

    /** 拖动进度/切 P/改尺寸后调用：清空并从 t 之前回放重排，使 t 时刻画面与连续播放一致。 */
    seek(t) {
      this.stats.seeks++;
      this.reset(t);
      this.advance(t);
    }

    advance(t) {
      if (t < this.lastT - 300 || t - this.nextBucket > this.lookbackMs() + this.o.bucketMs) {
        this.stats.seeks++;
        this.reset(t);
      }
      while (this.nextBucket <= t) {
        this._processBucket(this.nextBucket, this.nextBucket + this.o.bucketMs);
        this.nextBucket += this.o.bucketMs;
      }
      const horizon = Math.min(t, this.nextBucket);
      if (this.active.length > 64) this.active = this.active.filter((a) => endOf(a) > horizon);
      this.lastT = t;
    }

    visibleAt(t) {
      const out = [];
      for (const a of this.active) {
        if (a.t0 <= t && t < endOf(a)) {
          out.push({
            id: a.id,
            text: N.formatMerged(a.text, a.count),
            x: xAt(a, t),
            y: a.y,
            w: a.w,
            h: a.h,
            fontPx: a.fontPx,
            color: a.color,
            mode: a.mode,
            source: a.source,
          });
        }
      }
      return out;
    }

    usableHeight() {
      return Math.max(32, this.o.height * Math.min(1, Math.max(0.1, this.o.areaFrac)));
    }

    lineHeightFor(px) {
      return Math.ceil(px * this.o.lineHeight);
    }

    maxVisible() {
      if (this.o.maxVisible) return Math.max(1, Math.min(200, this.o.maxVisible));
      const laneH = this.lineHeightFor(this.o.fontPx) + this.o.vGap;
      const lanes = Math.max(1, Math.floor((this.usableHeight() - this.o.topMargin) / laneH));
      const perLane = Math.min(2.8, Math.max(1.0, this.o.width / 620));
      const density = Math.min(1, Math.max(0.1, this.o.density));
      return Math.min(120, Math.max(2, Math.round(lanes * perLane * density) + Math.round(2 * density)));
    }

    // 与 [t, t + bucketMs) 有重叠的已排弹幕数。同一小段里按热度而不是按时间先后放置，
    // 用区间计数才能保证任何时刻同屏条数都不超过上限。
    _visibleCountAt(t) {
      const t1 = t + this.o.bucketMs;
      let n = 0;
      for (const a of this.active) if (a.t0 < t1 && t < endOf(a)) n++;
      return n;
    }

    _fontPx(it) {
      return Math.max(10, Math.round(this.o.fontPx * ((it.fontsize || 25) / 25)));
    }

    _box(it, count, start) {
      const fontPx = this._fontPx(it);
      const w = Math.max(8, this.o.measure(N.formatMerged(it.text, count), fontPx));
      const h = this.lineHeightFor(fontPx);
      const W = this.o.width;
      const scroll = !(it.mode === 4 || it.mode === 5);
      return {
        id: 0,
        text: it.text,
        norm: it.norm,
        count,
        mode: scroll ? 1 : it.mode,
        color: it.color,
        source: it.source,
        fontPx,
        w,
        h,
        y: 0,
        t0: start,
        x0: scroll ? W : (W - w) / 2,
        v: scroll ? (W + w) / this.o.scrollMs : 0,
        dur: scroll ? this.o.scrollMs : this.o.fixedMs,
      };
    }

    _blockers(cand, skip) {
      const out = [];
      for (const a of this.active) {
        if (a !== skip && collide(cand, a, this.o.hGap, this.o.vGap)) out.push(a);
      }
      return out;
    }

    // 自上而下扫描 4px 量化行，遇到阻挡就跳到阻挡物下沿。
    _scanDown(cand, yMin, yMax) {
      let y = qUp(yMin);
      while (y <= yMax + 0.01) {
        cand.y = y;
        const bl = this._blockers(cand);
        if (bl.length === 0) return true;
        const next = qUp(Math.max(...bl.map((b) => b.y + b.h + this.o.vGap)));
        y = next > y ? next : y + ROW_QUANTUM_PX;
      }
      return false;
    }

    _scanUp(cand, yMin, yMax) {
      let y = qDown(yMax);
      while (y >= yMin - 0.01) {
        cand.y = y;
        const bl = this._blockers(cand);
        if (bl.length === 0) return true;
        const next = qDown(Math.min(...bl.map((b) => b.y - this.o.vGap - cand.h)));
        y = next < y ? next : y - ROW_QUANTUM_PX;
      }
      return false;
    }

    _place(it, count, start) {
      const usable = this.usableHeight();
      let cand = this._box(it, count, start);
      const yMin = this.o.topMargin;
      const yMax = Math.max(yMin, usable - cand.h);
      if (cand.mode === 5) {
        let topCount = 0;
        for (const a of this.active) if (a.mode === 5 && a.t0 <= start && start < endOf(a)) topCount++;
        const topLimit = Math.max(yMin, yMin + usable * TOP_QUOTA_FRAC - cand.h);
        if (topCount < TOP_QUOTA_MAX && this._scanDown(cand, yMin, topLimit)) return cand;
        // 顶部配额满了：转成滚动弹幕，仍然不重叠。
        cand = this._box(Object.assign({}, it, { mode: 1 }), count, start);
        return this._scanDown(cand, yMin, yMax) ? cand : null;
      }
      if (cand.mode === 4) {
        const low = Math.max(yMin, usable - usable * TOP_QUOTA_FRAC);
        return this._scanUp(cand, low, yMax) ? cand : null;
      }
      return this._scanDown(cand, yMin, yMax) ? cand : null;
    }

    // 已上屏的同句弹幕计数 +N：滚动弹幕保持速度不变、只延长尾巴，扩宽后仍不能碰到别人。
    _tryGrow(a, add) {
      const count = a.count + add;
      const w = Math.max(8, this.o.measure(N.formatMerged(a.text, count), a.fontPx));
      const grown = Object.assign({}, a, { w, count });
      if (a.v > 0) grown.dur = (this.o.width + w) / a.v;
      else grown.x0 = (this.o.width - w) / 2;
      if (this._blockers(grown, a).length > 0) return false;
      Object.assign(a, { w, count, dur: grown.dur, x0: grown.x0 });
      return true;
    }

    _processBucket(b, e) {
      const o = this.o;
      let batch = [];
      for (const p of this.pending) {
        if (p.t + o.maxDeferMs >= b) batch.push(p);
        else this.stats.dropped++;
      }
      this.pending = [];
      while (this.cursor < this.items.length && this.items[this.cursor].t < e) {
        const it = this.items[this.cursor++];
        batch.push(Object.assign({}, it, { count: Math.max(1, it.merged_count || 1), repeat: 1 }));
      }
      if (batch.length === 0) return;

      if (o.merge) {
        const groups = [];
        for (const it of batch.sort((x, y) => x.t - y.t)) {
          const live = this.active.find(
            (a) => a.t0 <= Math.max(it.t, b) && a.t0 >= it.t - o.mergeWindowMs && N.areSimilar(a.norm, it.norm)
          );
          if (live && this._tryGrow(live, it.count)) {
            this.stats.merged++;
            continue;
          }
          const g = groups.find((x) => N.areSimilar(x.norm, it.norm));
          if (g) {
            g.count += it.count;
            g.repeat += 1;
            g.weight = Math.max(g.weight || 0, it.weight || 0);
            this.stats.merged++;
            continue;
          }
          groups.push(it);
        }
        batch = groups;
      }

      for (const it of batch) it.heat = N.heatScore(it.merged_count || 1, it.repeat || 1, it.weight || 0) + (it.count - 1) * 4;
      batch.sort((x, y) => y.heat - x.heat || x.t - y.t);

      const cap = this.maxVisible();
      for (const it of batch) {
        const start = Math.max(it.t, b);
        let placed = null;
        if (this._visibleCountAt(start) < cap) placed = this._place(it, it.count, start);
        if (placed) {
          placed.id = this.nextId++;
          this.active.push(placed);
          this.stats.placed++;
        } else if (e - it.t <= o.maxDeferMs) {
          this.pending.push(it);
          this.stats.deferred++;
        } else {
          this.stats.dropped++;
        }
      }
    }
  }

  function lowerBound(items, t) {
    let lo = 0, hi = items.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (items[mid].t < t) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }

  /** 校验：给定时刻所有可见弹幕两两不相交（测试与调试用）。 */
  function findOverlaps(visible) {
    const bad = [];
    for (let i = 0; i < visible.length; i++) {
      for (let j = i + 1; j < visible.length; j++) {
        const a = visible[i], b = visible[j];
        if (a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h) bad.push([a, b]);
      }
    }
    return bad;
  }

  DMC.layout = { LayoutEngine, collide, findOverlaps, approxMeasure, ROW_QUANTUM_PX, DEFAULTS };
  if (typeof module === 'object' && module.exports) module.exports = DMC.layout;
})();

// ---- core/timeline.js ----
// 播放器时间跟随：识别 BV 号/分 P、把服务端返回的弹幕变成排布输入、判断拖动进度。
(function () {
  'use strict';
  const DMC = (globalThis.DMC = globalThis.DMC || {});

  /** https://www.bilibili.com/video/BV1Km421H7J3/?p=2&t=60 → { bvid, p: 2 }；不是视频页返回 null。 */
  function parseBiliUrl(href) {
    let u;
    try {
      u = new URL(href);
    } catch (_) {
      return null;
    }
    if (!/(^|\.)bilibili\.com$/.test(u.hostname)) return null;
    const m = u.pathname.match(/^\/video\/(BV[0-9A-Za-z]{10})(?:\/|$)/);
    if (!m) return null;
    const p = parseInt(u.searchParams.get('p') || '1', 10);
    return { bvid: m[1], p: Number.isFinite(p) && p > 0 ? p : 1 };
  }

  /** 服务端 danmaku 数组 → 排布输入；按来源开关过滤。 */
  function prepareItems(list, disabledSources) {
    const off = new Set(disabledSources || []);
    const out = [];
    for (const d of list || []) {
      if (off.has(d.source)) continue;
      if (typeof d.t_ms !== 'number' || !d.text) continue;
      out.push({
        t: d.t_ms,
        text: String(d.text),
        mode: d.mode === 4 || d.mode === 5 ? d.mode : 1,
        color: typeof d.color === 'number' ? d.color : 0xffffff,
        fontsize: d.fontsize || 25,
        source: d.source || '',
        weight: d.weight || 0,
        merged_count: d.merged_count || 1,
      });
    }
    out.sort((a, b) => a.t - b.t);
    return out;
  }

  /**
   * 判断播放进度是否发生了跳变（拖动、跳转、切 P）。
   * 连续播放时，视频时间增量 ≈ 墙钟增量 × 倍速；偏离超过阈值视为跳转。
   */
  class SeekDetector {
    constructor(toleranceMs) {
      this.tol = toleranceMs || 1200;
      this.lastVideoMs = null;
      this.lastWallMs = null;
    }

    reset() {
      this.lastVideoMs = null;
      this.lastWallMs = null;
    }

    /** 返回 true 表示需要重排。 */
    update(videoMs, wallMs, rate, paused) {
      const prevV = this.lastVideoMs, prevW = this.lastWallMs;
      this.lastVideoMs = videoMs;
      this.lastWallMs = wallMs;
      if (prevV === null) return true;
      const expected = paused ? 0 : (wallMs - prevW) * (rate || 1);
      const drift = videoMs - prevV - expected;
      if (videoMs < prevV - 250) return true;
      return Math.abs(drift) > this.tol + (paused ? 0 : (wallMs - prevW) * 0.5);
    }
  }

  function colorCss(c) {
    return '#' + (c & 0xffffff).toString(16).padStart(6, '0');
  }

  // 深色字用浅色描边，其余用黑色描边（B 站同样做法）。
  function strokeFor(c) {
    const r = (c >> 16) & 255, g = (c >> 8) & 255, b = c & 255;
    const lum = 0.299 * r + 0.587 * g + 0.114 * b;
    return lum < 48 ? 'rgba(255,255,255,0.85)' : 'rgba(0,0,0,0.85)';
  }

  DMC.timeline = { parseBiliUrl, prepareItems, SeekDetector, colorCss, strokeFor };
  if (typeof module === 'object' && module.exports) module.exports = DMC.timeline;
})();

// ---- content/overlay.js ----
// B 站视频页上的叠加层：canvas 挂进播放器视频区（全屏/网页全屏都跟着走），pointer-events: none 不挡点击。
// 扩展与油猴脚本共用这份代码，差别只在 env（取数据、存设置的方式）。
(function () {
  'use strict';
  const DMC = (globalThis.DMC = globalThis.DMC || {});

  const DEFAULT_SETTINGS = {
    enabled: true,
    server: 'http://127.0.0.1:19350',
    density: 1.0,
    areaFrac: 0.5,
    opacity: 0.9,
    fontScale: 1.0,
    scrollMs: 7000,
    disabledSources: [],
  };
  const FONT_FAMILY = 'SimHei, "Microsoft JhengHei", Arial, Helvetica, sans-serif';
  const BASE_FONT_PX = 25;
  const STOP_EVENTS = ['click', 'dblclick', 'mousedown', 'mouseup', 'pointerdown', 'pointerup', 'keydown', 'keyup', 'wheel', 'contextmenu'];

  const STYLE = `
.dmc-canvas{position:absolute;left:0;top:0;width:100%;height:100%;pointer-events:none;}
.dmc-ui{position:absolute;top:38%;right:8px;z-index:120;font:12px/1.5 "PingFang SC","Microsoft YaHei",sans-serif;color:#eee;}
.dmc-btn{all:unset;box-sizing:border-box;display:block;width:26px;height:26px;border-radius:13px;text-align:center;line-height:26px;font-size:13px;font-weight:bold;cursor:pointer;background:rgba(0,0,0,.45);color:#fff;opacity:.45;transition:opacity .2s;}
.dmc-ui:hover .dmc-btn,.dmc-ui.open .dmc-btn{opacity:1;}
.dmc-btn.on{background:rgba(0,161,214,.85);}
.dmc-panel{display:none;position:absolute;right:32px;top:-60px;width:250px;padding:10px 12px;border-radius:6px;background:rgba(21,21,21,.92);box-shadow:0 2px 10px rgba(0,0,0,.4);}
.dmc-ui.open .dmc-panel{display:block;}
.dmc-panel .row{display:flex;align-items:center;justify-content:space-between;gap:8px;margin:4px 0;}
.dmc-panel input[type=range]{width:120px;}
.dmc-panel input[type=text]{width:150px;background:#333;color:#eee;border:1px solid #555;border-radius:3px;padding:1px 4px;font-size:12px;}
.dmc-panel select{background:#333;color:#eee;border:1px solid #555;border-radius:3px;font-size:12px;}
.dmc-title{font-weight:bold;margin-bottom:4px;}
.dmc-src{display:flex;align-items:center;gap:6px;margin:2px 0;}
.dmc-src span{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.dmc-status{margin-top:6px;color:#aaa;white-space:pre-wrap;word-break:break-all;max-height:120px;overflow:auto;}
.dmc-status.err{color:#f6a;}
`;

  function startOverlay(env) {
    const T = DMC.timeline;
    const measureCtx = document.createElement('canvas').getContext('2d');
    const widthCache = new Map();
    function measure(text, px) {
      const k = px + '|' + text;
      let w = widthCache.get(k);
      if (w === undefined) {
        measureCtx.font = `bold ${px}px ${FONT_FAMILY}`;
        w = Math.ceil(measureCtx.measureText(text).width) + 2;
        if (widthCache.size > 20000) widthCache.clear();
        widthCache.set(k, w);
      }
      return w;
    }

    const st = {
      settings: Object.assign({}, DEFAULT_SETTINGS),
      key: null,
      data: null,
      items: [],
      status: 'idle',
      statusText: '',
      video: null,
      area: null,
      canvas: null,
      ctx: null,
      ui: null,
      cssW: 0,
      cssH: 0,
      dpr: 1,
      needRelayout: true,
      lastDrawT: -1,
      cleared: true,
      retryAt: 0,
      loading: false,
    };
    const engine = new DMC.layout.LayoutEngine({ measure });
    const seekDet = new T.SeekDetector(1200);

    function applySettingsToEngine() {
      const s = st.settings;
      const fontPx = Math.round(BASE_FONT_PX * s.fontScale);
      engine.configure({
        width: st.cssW || 1280,
        height: st.cssH || 720,
        areaFrac: s.areaFrac,
        density: s.density,
        scrollMs: s.scrollMs,
        fontPx,
      });
      st.needRelayout = true;
    }

    function setStatus(status, text) {
      st.status = status;
      st.statusText = text || '';
      if (st.ui) {
        const el = st.ui.querySelector('.dmc-status');
        el.textContent = st.statusText;
        el.classList.toggle('err', status === 'offline' || status === 'unaligned' || status === 'error');
        st.ui.querySelector('.dmc-btn').classList.toggle('on', status === 'ok' && st.settings.enabled);
      }
      if (st.canvas) st.canvas.dataset.dmcStatus = status;
    }

    function rebuildItems() {
      st.items = st.data ? T.prepareItems(st.data.danmaku, st.settings.disabledSources) : [];
      engine.setItems(st.items);
      st.needRelayout = true;
      if (st.canvas) st.canvas.dataset.dmcCount = String(st.items.length);
    }

    async function load(key) {
      st.key = key;
      st.data = null;
      rebuildItems();
      renderSources();
      seekDet.reset();
      if (!key) {
        setStatus('idle', '');
        return;
      }
      st.loading = true;
      setStatus('loading', `加载 ${key.bvid} P${key.p} …`);
      const url = `${st.settings.server.replace(/\/+$/, '')}/v1/bili/${key.bvid}/${key.p}/danmaku`;
      let r;
      try {
        r = await env.request(url);
      } catch (e) {
        r = { ok: false, error: String(e) };
      }
      st.loading = false;
      if (!st.key || st.key.bvid !== key.bvid || st.key.p !== key.p) return; // 期间切了 P
      if (!r || !r.ok) {
        st.retryAt = Date.now() + 15000;
        setStatus('offline', `连不上本地服务 ${st.settings.server}\n先运行：dmc-console web-sync --data <数据目录>`);
        return;
      }
      const body = r.body || {};
      if (r.status === 200 && body.status === 'ok') {
        st.data = body;
        rebuildItems();
        renderSources();
        setStatus('ok', `${body.message}（锚点 ${body.anchors} 条）`);
      } else if (body.status === 'unaligned') {
        setStatus('unaligned', `${body.message}：${key.bvid} P${key.p}\n${body.hint || ''}`);
      } else {
        setStatus('error', `服务返回 ${r.status}：${body.message || ''}`);
      }
    }

    function renderSources() {
      if (!st.ui) return;
      const box = st.ui.querySelector('.dmc-sources');
      box.textContent = '';
      const sources = (st.data && st.data.sources) || [];
      for (const s of sources) {
        const row = document.createElement('label');
        row.className = 'dmc-src';
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        cb.checked = !st.settings.disabledSources.includes(s.id);
        cb.addEventListener('change', () => {
          const off = new Set(st.settings.disabledSources);
          if (cb.checked) off.delete(s.id);
          else off.add(s.id);
          st.settings.disabledSources = Array.from(off);
          save();
          rebuildItems();
        });
        const name = document.createElement('span');
        name.textContent = s.label || s.id;
        name.title = s.id;
        const n = document.createElement('em');
        n.textContent = String(s.count);
        row.append(cb, name, n);
        box.append(row);
      }
    }

    function save() {
      try {
        env.saveSettings(Object.assign({}, st.settings));
      } catch (_) {
        /* 存不了就算了 */
      }
    }

    function buildUi() {
      const ui = document.createElement('div');
      ui.className = 'dmc-ui';
      ui.innerHTML = `
        <button class="dmc-btn" type="button" title="剧情弹幕叠加（弹幕伴玩）">伴</button>
        <div class="dmc-panel">
          <div class="dmc-title">剧情弹幕叠加</div>
          <label class="row"><span>叠加其他视频的弹幕</span><input type="checkbox" data-k="enabled"></label>
          <label class="row"><span>密度</span><input type="range" min="0.1" max="1" step="0.1" data-k="density"></label>
          <label class="row"><span>显示区域</span><select data-k="areaFrac">
            <option value="0.25">上方 1/4</option><option value="0.5">上方 1/2</option>
            <option value="0.75">上方 3/4</option><option value="1">全屏</option></select></label>
          <label class="row"><span>不透明度</span><input type="range" min="0.2" max="1" step="0.05" data-k="opacity"></label>
          <label class="row"><span>字号</span><input type="range" min="0.6" max="1.6" step="0.05" data-k="fontScale"></label>
          <label class="row"><span>速度</span><select data-k="scrollMs">
            <option value="10000">慢</option><option value="7000">适中</option><option value="5000">快</option></select></label>
          <div class="dmc-title" style="margin-top:6px">来源</div>
          <div class="dmc-sources"></div>
          <label class="row"><span>服务</span><input type="text" data-k="server"></label>
          <div class="dmc-status"></div>
        </div>`;
      for (const ev of STOP_EVENTS) ui.addEventListener(ev, (e) => e.stopPropagation());
      ui.querySelector('.dmc-btn').addEventListener('click', () => ui.classList.toggle('open'));
      for (const el of ui.querySelectorAll('[data-k]')) {
        const k = el.dataset.k;
        const v = st.settings[k];
        if (el.type === 'checkbox') el.checked = !!v;
        else el.value = String(v);
        el.addEventListener('change', () => {
          let nv;
          if (el.type === 'checkbox') nv = el.checked;
          else if (k === 'server') nv = el.value.trim() || DEFAULT_SETTINGS.server;
          else nv = parseFloat(el.value);
          st.settings[k] = nv;
          save();
          if (k === 'server') {
            const key = st.key;
            st.key = null;
            load(key);
          } else if (k === 'enabled') {
            st.needRelayout = true;
            setStatus(st.status, st.statusText);
          } else {
            applySettingsToEngine();
          }
        });
      }
      return ui;
    }

    function findPlayer() {
      const video =
        document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video') ||
        document.querySelector('#bilibili-player video');
      if (!video) return null;
      const area = video.closest('.bpx-player-video-area') || document.querySelector('.bpx-player-video-area') || video.parentElement;
      return { video, area };
    }

    function ensureMounted() {
      const found = findPlayer();
      if (!found) return false;
      if (st.video !== found.video) {
        st.video = found.video;
        seekDet.reset();
        st.needRelayout = true;
        for (const ev of ['seeked', 'loadedmetadata', 'emptied']) st.video.addEventListener(ev, () => (st.needRelayout = true));
      }
      if (st.canvas && st.canvas.isConnected && st.area === found.area) return true;
      st.area = found.area;
      if (!document.getElementById('dmc-style')) {
        const style = document.createElement('style');
        style.id = 'dmc-style';
        style.textContent = STYLE;
        (document.head || document.documentElement).append(style);
      }
      if (!st.canvas) {
        st.canvas = document.createElement('canvas');
        st.canvas.className = 'dmc-canvas';
        st.ctx = st.canvas.getContext('2d');
        new ResizeObserver(onResize).observe(st.canvas);
      }
      if (!st.ui) {
        st.ui = buildUi();
        setStatus(st.status, st.statusText);
        renderSources();
      }
      // 画布紧跟在 B 站自己的弹幕层后面（层级与 B 站弹幕一致，控制栏仍在上面）。
      const dmLayer = st.area.querySelector('.bpx-player-row-dm-wrap');
      if (dmLayer && dmLayer.parentElement === st.area) dmLayer.after(st.canvas);
      else st.area.append(st.canvas);
      st.area.append(st.ui);
      st.canvas.dataset.dmcStatus = st.status;
      st.canvas.dataset.dmcCount = String(st.items.length);
      onResize();
      return true;
    }

    function onResize() {
      if (!st.canvas) return;
      const w = st.canvas.clientWidth, h = st.canvas.clientHeight;
      const dpr = window.devicePixelRatio || 1;
      if (w === st.cssW && h === st.cssH && dpr === st.dpr) return;
      st.cssW = w;
      st.cssH = h;
      st.dpr = dpr;
      st.canvas.width = Math.max(1, Math.round(w * dpr));
      st.canvas.height = Math.max(1, Math.round(h * dpr));
      applySettingsToEngine();
    }

    function clear() {
      if (st.ctx && !st.cleared) {
        st.ctx.setTransform(1, 0, 0, 1, 0, 0);
        st.ctx.clearRect(0, 0, st.canvas.width, st.canvas.height);
        st.cleared = true;
        st.canvas.dataset.dmcVisible = '0';
      }
    }

    function draw(t) {
      const ctx = st.ctx;
      const s = st.settings;
      ctx.setTransform(st.dpr, 0, 0, st.dpr, 0, 0);
      ctx.clearRect(0, 0, st.cssW, st.cssH);
      const vis = engine.visibleAt(t);
      ctx.globalAlpha = s.opacity;
      ctx.textBaseline = 'middle';
      ctx.lineJoin = 'round';
      for (const d of vis) {
        ctx.font = `bold ${d.fontPx}px ${FONT_FAMILY}`;
        ctx.lineWidth = Math.max(2, d.fontPx / 9);
        ctx.strokeStyle = T.strokeFor(d.color);
        const y = d.y + d.h / 2;
        ctx.strokeText(d.text, d.x + 1, y);
        ctx.fillStyle = T.colorCss(d.color);
        ctx.fillText(d.text, d.x + 1, y);
      }
      st.cleared = vis.length === 0;
      const c = st.canvas.dataset;
      c.dmcVisible = String(vis.length);
      c.dmcT = String(Math.round(t));
      c.dmcOverlaps = String(DMC.layout.findOverlaps(vis).length);
      c.dmcSample = vis.slice(0, 3).map((d) => d.text).join(' | ');
      c.dmcRows = vis.filter((d) => d.y % DMC.layout.ROW_QUANTUM_PX !== 0).length === 0 ? 'quantized' : 'unaligned';
    }

    function frame(now) {
      requestAnimationFrame(frame);
      const v = st.video;
      if (!st.canvas || !v || !st.cssW) return;
      if (!st.settings.enabled || st.items.length === 0) {
        clear();
        return;
      }
      const t = v.currentTime * 1000;
      const jumped = seekDet.update(t, now, v.playbackRate, v.paused);
      if (jumped || st.needRelayout) {
        engine.seek(t);
        st.needRelayout = false;
      } else if (t === st.lastDrawT) {
        return; // 暂停：画面不变，不重画
      } else {
        engine.advance(t);
      }
      st.lastDrawT = t;
      draw(t);
    }

    function tick() {
      const key = T.parseBiliUrl(location.href);
      const same = key && st.key && key.bvid === st.key.bvid && key.p === st.key.p;
      if (!same && !(key === null && st.key === null)) load(key);
      else if (st.status === 'offline' && !st.loading && Date.now() > st.retryAt) load(key);
      ensureMounted();
    }

    Promise.resolve()
      .then(() => env.loadSettings())
      .catch(() => ({}))
      .then((saved) => {
        Object.assign(st.settings, saved || {});
        if (!Array.isArray(st.settings.disabledSources)) st.settings.disabledSources = [];
        applySettingsToEngine();
        tick();
        setInterval(tick, 1000);
        requestAnimationFrame(frame);
      });
  }

  DMC.startOverlay = startOverlay;
})();

// ---- userscript/entry.js ----
// 油猴版入口：请求走 GM_xmlhttpRequest（不受页面跨域限制），设置存 GM_setValue。
(function () {
  'use strict';
  globalThis.DMC.startOverlay({
    request(url) {
      return new Promise((resolve) => {
        GM_xmlhttpRequest({
          method: 'GET',
          url,
          timeout: 10000,
          onload(r) {
            let body = null;
            try {
              body = JSON.parse(r.responseText);
            } catch (_) {
              body = null;
            }
            resolve({ ok: true, status: r.status, body });
          },
          onerror() {
            resolve({ ok: false, error: 'network' });
          },
          ontimeout() {
            resolve({ ok: false, error: 'timeout' });
          },
        });
      });
    },
    loadSettings() {
      try {
        return Promise.resolve(JSON.parse(GM_getValue('dmcSettings', '{}')));
      } catch (_) {
        return Promise.resolve({});
      }
    },
    saveSettings(s) {
      GM_setValue('dmcSettings', JSON.stringify(s));
    },
  });
})();
