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
