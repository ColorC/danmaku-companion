#!/usr/bin/env python3
"""统一 ASS 弹幕渲染器（盲测 A/B/C 三版共用，确保同字体、同字号、同速度、同防重叠排布）。

默认关闭颜色差异（统一白字黑边），避免公式化规则包自带彩色标签成为泄露真相的视觉线索。
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable


@dataclass(frozen=True)
class DanmakuItem:
    """单条待渲染弹幕（时间戳相对于当前片段起点，单位秒）。"""

    t_sec: float
    text: str
    mode: str = "scroll"  # "scroll" | "top" | "bottom"
    color_rgb: int = 0xFFFFFF  # 24-bit RGB
    source_tag: str = ""  # 仅内部调试/溯源用，绝不写入 ASS 可见文本
    weight: int = 5  # B 站弹幕权重（1..=11，供降密度热度挑选）
    merged_count: int = 1  # W4 跨源合并计数（供降密度热度挑选）


@dataclass(frozen=True)
class RenderConfig:
    width: int = 1280
    height: int = 720
    font_name: str = "Microsoft YaHei"
    font_size: int = 28
    scroll_speed_px_s: float = 215.0  # 恒定速度，数学上杜绝同泳道追尾碰撞
    fixed_duration_s: float = 3.8
    top_margin_px: int = 24
    line_height_px: int = 36
    scroll_lanes: int = 12  # 覆盖顶部 ~62% 画面，绝不遮挡方舟剧情底部对话框
    top_fixed_lanes: int = 4
    bottom_fixed_lanes: int = 3
    bottom_fixed_base_y: int = 504  # 位于方舟底部对话框（y>=540）之上
    gap_px: float = 28.0
    max_defer_s: float = 0.6
    alpha_hex: str = "1A"  # ~90% 不透明，与 B 站默认接近
    preserve_color: bool = False  # 盲测默认统一白色，杜绝色彩样式泄露


def normalize_mode(raw: object) -> str:
    if isinstance(raw, int):
        if raw == 4:
            return "bottom"
        if raw == 5:
            return "top"
        return "scroll"
    s = str(raw or "scroll").strip().lower()
    if s in ("4", "bottom", "bot"):
        return "bottom"
    if s in ("5", "top"):
        return "top"
    return "scroll"


def escape_ass_text(text: str) -> str:
    s = " ".join(str(text or "").replace("\r", " ").replace("\n", " ").split())
    s = s.replace("\\", "＼").replace("{", "｛").replace("}", "｝")
    return s


def estimate_text_width(text: str, font_size: int) -> float:
    w = 0.0
    for ch in text:
        code = ord(ch)
        if code < 128:
            w += 0.56 * font_size
        else:
            w += 1.02 * font_size
    return max(float(font_size), w + 10.0)


def format_ass_time(sec: float) -> str:
    cs_total = max(0, int(round(sec * 100.0)))
    h = cs_total // 360000
    rem = cs_total % 360000
    m = rem // 6000
    rem %= 6000
    s = rem // 100
    cs = rem % 100
    return f"{h}:{m:02d}:{s:02d}.{cs:02d}"


def rgb_to_ass_bgr(rgb: int) -> str:
    r = (rgb >> 16) & 0xFF
    g = (rgb >> 8) & 0xFF
    b = rgb & 0xFF
    return f"{b:02X}{g:02X}{r:02X}"


def render_danmaku_to_ass(
    items: Iterable[DanmakuItem],
    clip_duration_s: float,
    cfg: RenderConfig | None = None,
) -> tuple[str, dict]:
    """将片段内弹幕排布并生成标准 ASS 字符串，返回 (ass_text, stats)。"""
    cfg = cfg or RenderConfig()
    ordered = sorted(
        (it for it in items if it.text and escape_ass_text(it.text)),
        key=lambda x: (x.t_sec, x.text),
    )

    # 每条滚动泳道记录上一条弹幕尾端完全离开右边界（+gap）的时刻
    scroll_free_at = [-1e9] * cfg.scroll_lanes
    top_free_at = [-1e9] * cfg.top_fixed_lanes
    bottom_free_at = [-1e9] * cfg.bottom_fixed_lanes

    header = (
        "[Script Info]\n"
        "ScriptType: v4.00+\n"
        f"PlayResX: {cfg.width}\n"
        f"PlayResY: {cfg.height}\n"
        "WrapStyle: 2\n"
        "ScaledBorderAndShadow: yes\n"
        "Collisions: Normal\n"
        "\n"
        "[V4+ Styles]\n"
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, "
        "Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, "
        "Alignment, MarginL, MarginR, MarginV, Encoding\n"
        f"Style: Danmaku,{cfg.font_name},{cfg.font_size},&H{cfg.alpha_hex}FFFFFF,&H{cfg.alpha_hex}FFFFFF,"
        "&H30000000,&H64000000,-1,0,0,0,100,100,0,0,1,1.8,0.6,7,0,0,0,1\n"
        "\n"
        "[Events]\n"
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    )

    events: list[str] = []
    placed = 0
    dropped = 0
    deferred = 0

    for it in ordered:
        t0 = float(it.t_sec)
        if t0 < -0.5 or t0 >= clip_duration_s - 0.15:
            dropped += 1
            continue
        t0 = max(0.0, t0)
        clean = escape_ass_text(it.text)
        if not clean:
            dropped += 1
            continue
        # 过长刷屏文本截断，避免整条弹幕单屏不可读
        if len(clean) > 48:
            clean = clean[:47] + "…"

        mode = normalize_mode(it.mode)
        color_tag = ""
        if cfg.preserve_color and (it.color_rgb & 0xFFFFFF) != 0xFFFFFF:
            color_tag = f"\\c&H{rgb_to_ass_bgr(it.color_rgb)}&"

        did_place = False
        if mode == "top":
            best_lane = -1
            best_t = math.inf
            for idx, free_t in enumerate(top_free_at):
                cand = max(t0, free_t)
                if cand <= t0 + cfg.max_defer_s and cand < best_t:
                    best_t = cand
                    best_lane = idx
                    if cand <= t0 + 1e-6:
                        break
            if best_lane >= 0:
                t_start = best_t
                t_end = min(clip_duration_s, t_start + cfg.fixed_duration_s)
                if t_end - t_start >= 0.6:
                    top_free_at[best_lane] = t_end + 0.05
                    y = cfg.top_margin_px + best_lane * cfg.line_height_px
                    ov = f"{{\\an8\\pos({cfg.width // 2},{y}){color_tag}}}"
                    events.append(
                        f"Dialogue: 2,{format_ass_time(t_start)},{format_ass_time(t_end)},Danmaku,,0,0,0,,{ov}{clean}"
                    )
                    placed += 1
                    if t_start > t0 + 1e-4:
                        deferred += 1
                    did_place = True

        elif mode == "bottom":
            best_lane = -1
            best_t = math.inf
            for idx, free_t in enumerate(bottom_free_at):
                cand = max(t0, free_t)
                if cand <= t0 + cfg.max_defer_s and cand < best_t:
                    best_t = cand
                    best_lane = idx
                    if cand <= t0 + 1e-6:
                        break
            if best_lane >= 0:
                t_start = best_t
                t_end = min(clip_duration_s, t_start + cfg.fixed_duration_s)
                if t_end - t_start >= 0.6:
                    bottom_free_at[best_lane] = t_end + 0.05
                    y = cfg.bottom_fixed_base_y - best_lane * cfg.line_height_px
                    ov = f"{{\\an2\\pos({cfg.width // 2},{y}){color_tag}}}"
                    events.append(
                        f"Dialogue: 2,{format_ass_time(t_start)},{format_ass_time(t_end)},Danmaku,,0,0,0,,{ov}{clean}"
                    )
                    placed += 1
                    if t_start > t0 + 1e-4:
                        deferred += 1
                    did_place = True

        if not did_place:
            # 滚动泳道（含顶部/底部泳道满载时的自然降级）
            w = estimate_text_width(clean, cfg.font_size)
            travel_px = float(cfg.width) + w
            dur_s = travel_px / cfg.scroll_speed_px_s
            enter_time_s = (w + cfg.gap_px) / cfg.scroll_speed_px_s

            best_lane = -1
            best_t = math.inf
            for idx, free_t in enumerate(scroll_free_at):
                cand = max(t0, free_t)
                if cand <= t0 + cfg.max_defer_s and cand < best_t:
                    best_t = cand
                    best_lane = idx
                    if cand <= t0 + 1e-6:
                        break
            if best_lane >= 0:
                t_start = best_t
                t_end = t_start + dur_s
                scroll_free_at[best_lane] = t_start + enter_time_s
                y = cfg.top_margin_px + best_lane * cfg.line_height_px
                x1 = cfg.width + 8
                x2 = -int(math.ceil(w)) - 12
                ov = f"{{\\an7\\move({x1},{y},{x2},{y}){color_tag}}}"
                events.append(
                    f"Dialogue: 1,{format_ass_time(t_start)},{format_ass_time(t_end)},Danmaku,,0,0,0,,{ov}{clean}"
                )
                placed += 1
                if t_start > t0 + 1e-4:
                    deferred += 1
                did_place = True

        if not did_place:
            dropped += 1

    stats = {
        "input_count": len(ordered),
        "placed_count": placed,
        "dropped_count": dropped,
        "deferred_count": deferred,
    }
    return header + "\n".join(events) + "\n", stats


def write_ass_file(
    path: Path,
    items: Iterable[DanmakuItem],
    clip_duration_s: float,
    cfg: RenderConfig | None = None,
) -> dict:
    ass_text, stats = render_danmaku_to_ass(items, clip_duration_s, cfg)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(ass_text, encoding="utf-8-sig")
    return stats
