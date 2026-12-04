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
