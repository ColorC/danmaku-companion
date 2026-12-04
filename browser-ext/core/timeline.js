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
