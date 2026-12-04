#!/usr/bin/env python3
"""视频对白框 ROI 抽帧 + 帧差去重 + RapidOCR (PP-OCR ONNX) 离线识别工具。

特性：
- 使用 ffmpeg 直接按目标帧率抽帧并裁剪对白框 ROI，通过管道流式送入 Python，不落盘海量临时图片。
- 对高亮度文字区域做帧差检测：静态停留画面（如 UP 主暂停解说）直接跳过 ONNX 推理，
  仅在离开静止段或定期心跳时延续上一帧识别文本，大幅节省算力同时保留精确的 [t_start_ms, t_end_ms]。
- 基于几何位置自动拆分说话人与对白正文（如明日方舟左栏右对齐人名 + 右栏对白）。
- 输出标准 `ocr_events.jsonl`，可直接喂给 Rust `dmc-align`。
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

import numpy as np


@dataclass(frozen=True)
class GameRoiPreset:
    # 相对整帧宽高的裁剪区域 (x, y, w, h)
    roi: tuple[float, float, float, float]
    # 整帧归一化 X 坐标阈值：左栏模式或顶行左侧人名模式的右边界上限（0.0 表示不限 X，如居中人名）
    speaker_max_x: float
    # 说话人检测框中心 Y 相对 ROI 高度的上限（避免误判正文/旁白）
    speaker_max_rel_y: float
    # 说话人排版模式：left_column（方舟左栏右对齐）| top_line（人名在正文上方）| none
    speaker_layout: str = "left_column"


PRESETS: dict[str, GameRoiPreset] = {
    # 明日方舟 16:9 标准 AVG 对话框：y=0.80..0.995，人名右对齐在 x<=0.285，正文自 x~0.295 起
    "arknights": GameRoiPreset(
        roi=(0.05, 0.80, 0.90, 0.195),
        speaker_max_x=0.285,
        speaker_max_rel_y=0.62,
        speaker_layout="left_column",
    ),
    # 崩坏：星穹铁道 16:9 底部居中对白区（实测覆盖过场对白 y=0.74..0.86 与跑图语音字幕 y=0.71..0.83，避开底栏 UID/按键提示）
    "starrail": GameRoiPreset(
        roi=(0.15, 0.70, 0.70, 0.23),
        speaker_max_x=0.0,
        speaker_max_rel_y=0.45,
        speaker_layout="top_line",
    ),
    # 绝区零 16:9 底部剧情对白框（实测居中人名胶囊 y=0.72..0.76，圆角黑框正文 x=0.20..0.80, y=0.76..0.94，避开右下 UID）
    "zzz": GameRoiPreset(
        roi=(0.18, 0.71, 0.64, 0.24),
        speaker_max_x=0.0,
        speaker_max_rel_y=0.35,
        speaker_layout="top_line",
    ),
    # 明日方舟：终末地 16:9 底部居中对白区（实测覆盖剧情特写 y=0.80..0.93 与探索语音 y=0.71..0.82，避开左下 UID 水印）
    "endfield": GameRoiPreset(
        roi=(0.14, 0.70, 0.72, 0.24),
        speaker_max_x=0.0,
        speaker_max_rel_y=0.52,
        speaker_layout="top_line",
    ),
    # 边狱巴士 16:9 底部暗色对话框（实测左侧斜置名牌 x=0.03..0.17，正文自 x~0.19 起，旁白居中 y=0.84..0.93）
    "limbus": GameRoiPreset(
        roi=(0.02, 0.76, 0.92, 0.21),
        speaker_max_x=0.185,
        speaker_max_rel_y=0.72,
        speaker_layout="left_column",
    ),
    # 通用底部字幕/对话框
    "generic_bottom": GameRoiPreset(
        roi=(0.05, 0.78, 0.90, 0.21),
        speaker_max_x=0.0,
        speaker_max_rel_y=0.0,
        speaker_layout="none",
    ),
}


def find_ffmpeg(explicit: str | None = None) -> str:
    if explicit:
        return explicit
    w = shutil.which("ffmpeg")
    if w:
        return w
    candidates = [
        r"C:\ffmpeg\bin\ffmpeg.exe",
    ]
    for c in candidates:
        if Path(c).exists():
            return c
    raise FileNotFoundError("ffmpeg not found; pass --ffmpeg explicitly")


def probe_video_dimensions(ffmpeg: str, video: Path) -> tuple[int, int, float]:
    """用 ffmpeg -i 解析视频宽高和时长（不强依赖 ffprobe）。"""
    import re

    proc = subprocess.run(
        [ffmpeg, "-hide_banner", "-i", str(video)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    stderr = proc.stderr
    m_dim = re.search(r"Stream #0:\d+.*Video:.*?,\s*(\d{3,5})x(\d{3,5})\b", stderr)
    if not m_dim:
        raise RuntimeError(f"cannot parse video dimensions from ffmpeg output:\n{stderr[:600]}")
    width, height = int(m_dim.group(1)), int(m_dim.group(2))
    dur = 0.0
    m_dur = re.search(r"Duration:\s*(\d+):(\d+):(\d+(?:\.\d+)?)", stderr)
    if m_dur:
        dur = int(m_dur.group(1)) * 3600 + int(m_dur.group(2)) * 60 + float(m_dur.group(3))
    return width, height, dur


def parse_roi(raw: str) -> tuple[float, float, float, float]:
    parts = [float(x.strip()) for x in raw.split(",")]
    if len(parts) != 4:
        raise ValueError(f"invalid --roi {raw!r}, expected x,y,w,h in [0,1]")
    return parts[0], parts[1], parts[2], parts[3]


def bright_signature(rgb: np.ndarray, floor: int = 105) -> np.ndarray:
    """提取高亮文字特征图（忽略暗色半透明背景粒子抖动，保留白字与灰字人名）。"""
    # 快速近似灰度（降采样 2x 降噪并提速；必须用 int32 防止 255*256 溢出 int16）
    small = rgb[::2, ::2]
    gray = (
        small[:, :, 0].astype(np.int32) * 77
        + small[:, :, 1].astype(np.int32) * 150
        + small[:, :, 2].astype(np.int32) * 29
    ) >> 8
    sig = np.clip(gray - floor, 0, 255 - floor).astype(np.int16)
    return sig


_SENTENCE_END_CHARS = ("。", "！", "？", "…", ".", "!", "?", "”", "」", "）", ")")


def split_speaker_and_text(
    ocr_result: list | None,
    *,
    full_w: int,
    crop_x: int,
    crop_h: int,
    speaker_max_x: float,
    speaker_max_rel_y: float,
    min_conf: float,
    speaker_layout: str = "left_column",
) -> tuple[str, str, float]:
    if not ocr_result:
        return "", "", 0.0

    # 收集有效框：(y_center, x_left, abs_right_norm, rel_y, txt, score)
    valid: list[tuple[float, float, float, float, str, float]] = []
    for entry in ocr_result:
        box, txt, score = entry[0], str(entry[1]).strip(), float(entry[2])
        if not txt or score < min_conf:
            continue
        xs = [p[0] for p in box]
        ys = [p[1] for p in box]
        x_left = min(xs)
        x_right = max(xs)
        y_center = (min(ys) + max(ys)) * 0.5
        abs_right_norm = (crop_x + x_right) / float(full_w)
        rel_y = y_center / float(crop_h)
        valid.append((y_center, x_left, abs_right_norm, rel_y, txt, score))

    if not valid:
        return "", "", 0.0

    speaker_items: list[tuple[float, float, str, float]] = []
    text_items: list[tuple[float, float, str, float]] = []

    if speaker_layout == "left_column":
        for y_center, x_left, abs_right_norm, rel_y, txt, score in valid:
            if speaker_max_x > 0.0 and abs_right_norm <= speaker_max_x and rel_y <= speaker_max_rel_y:
                speaker_items.append((y_center, x_left, txt, score))
            else:
                text_items.append((y_center, x_left, txt, score))
    elif speaker_layout == "top_line":
        min_y = min(it[0] for it in valid)
        max_y = max(it[0] for it in valid)
        has_multi_row = (max_y - min_y) >= max(14.0, crop_h * 0.11)
        for y_center, x_left, abs_right_norm, rel_y, txt, score in valid:
            is_top_cand = (
                has_multi_row
                and rel_y <= speaker_max_rel_y
                and (speaker_max_x <= 0.0 or abs_right_norm <= speaker_max_x)
                and len(txt) <= 14
                and not txt.endswith(_SENTENCE_END_CHARS)
            )
            if is_top_cand:
                speaker_items.append((y_center, x_left, txt, score))
            else:
                text_items.append((y_center, x_left, txt, score))
        if not text_items and speaker_items:
            text_items, speaker_items = speaker_items, []
    else:
        for y_center, x_left, _abs_r, _rel_y, txt, score in valid:
            text_items.append((y_center, x_left, txt, score))

    # 同一行按 x 从左到右排，不同行按 y 从上到下排
    line_bucket = max(14.0, crop_h * 0.12)

    def sort_reading(items: list[tuple[float, float, str, float]]) -> list[tuple[float, float, str, float]]:
        items.sort(key=lambda it: (round(it[0] / line_bucket), it[1]))
        return items

    speaker_items = sort_reading(speaker_items)
    text_items = sort_reading(text_items)

    speaker = "".join(it[2] for it in speaker_items).strip()
    text = "".join(it[2] for it in text_items).strip()
    all_scores = [it[3] for it in speaker_items] + [it[3] for it in text_items]
    avg_conf = sum(all_scores) / len(all_scores) if all_scores else 0.0
    return speaker, text, round(avg_conf, 4)


def run_video_ocr(
    video: Path,
    output: Path,
    *,
    stats_path: Path | None = None,
    ffmpeg: str | None = None,
    preset_name: str = "arknights",
    roi_override: tuple[float, float, float, float] | None = None,
    fps: float = 1.5,
    diff_threshold: float = 0.45,
    diff_pixel_delta: int = 28,
    diff_pixel_count: int = 120,
    blank_energy_threshold: float = 0.08,
    heartbeat_ms: int = 2500,
    min_box_conf: float = 0.40,
    start_sec: float | None = None,
    max_duration_sec: float | None = None,
    upscale: float = 0.0,
    threads: int = 4,
) -> dict:
    from rapidocr_onnxruntime import RapidOCR

    t0 = time.time()
    ffmpeg_bin = find_ffmpeg(ffmpeg)
    full_w, full_h, duration_s = probe_video_dimensions(ffmpeg_bin, video)

    preset = PRESETS[preset_name]
    rx, ry, rw, rh = roi_override if roi_override else preset.roi
    crop_x = int(round(full_w * rx))
    crop_y = int(round(full_h * ry))
    crop_w = int(round(full_w * rw)) & ~1
    crop_h = int(round(full_h * rh)) & ~1

    # 低清降级视频（如 360p/480p）默认 1.5x 放大 ROI，兼顾 PP-OCR 小字召回与吞吐
    if upscale > 0:
        scale_factor = float(upscale)
    elif full_w < 1000:
        scale_factor = 1.5
    else:
        scale_factor = 1.0
    out_w = max(2, int(round(crop_w * scale_factor)) & ~1)
    out_h = max(2, int(round(crop_h * scale_factor)) & ~1)
    effective_pixel_count = max(1, int(round(diff_pixel_count * (scale_factor * scale_factor))))

    try:
        engine = RapidOCR(
            use_cls=False,
            intra_op_num_threads=max(1, threads),
            inter_op_num_threads=1,
        )
    except TypeError:
        engine = RapidOCR(use_cls=False)

    vf = f"fps={fps},crop={crop_w}:{crop_h}:{crop_x}:{crop_y}"
    if abs(scale_factor - 1.0) > 1e-3:
        vf += f",scale={out_w}:{out_h}:flags=lanczos"
    cmd = [ffmpeg_bin, "-hide_banner", "-loglevel", "error", "-threads", str(max(1, threads))]
    if start_sec is not None and start_sec > 0:
        cmd += ["-ss", str(start_sec)]
    cmd += ["-i", str(video)]
    if max_duration_sec is not None:
        cmd += ["-t", str(max_duration_sec)]
    cmd += ["-vf", vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]

    output.parent.mkdir(parents=True, exist_ok=True)
    frame_bytes = out_w * out_h * 3

    frames_decoded = 0
    frames_blank_skipped = 0
    frames_diff_skipped = 0
    frames_ocr_ran = 0
    records_written = 0

    prev_sig: np.ndarray | None = None
    last_ocr: tuple[str, str, float] | None = None  # (speaker, text, conf)
    last_emit_ms: int = -10_000
    last_static_ms: int | None = None

    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert proc.stdout is not None

    with output.open("w", encoding="utf-8") as fh:
        def emit(t_ms: int, spk: str, txt: str, conf: float, fidx: int, cached: bool):
            nonlocal records_written, last_emit_ms
            rec = {
                "t_ms": t_ms,
                "speaker": spk,
                "text": txt,
                "conf": conf,
                "frame_idx": fidx,
            }
            if cached:
                rec["cached"] = True
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
            records_written += 1
            if records_written % 20 == 0:
                fh.flush()
            last_emit_ms = t_ms

        start_offset_ms = int(round((start_sec or 0.0) * 1000.0))
        while True:
            buf = proc.stdout.read(frame_bytes)
            if len(buf) < frame_bytes:
                break
            fidx = frames_decoded
            frames_decoded += 1
            t_ms = start_offset_ms + int(round((fidx / fps) * 1000.0))

            rgb = np.frombuffer(buf, dtype=np.uint8).reshape((out_h, out_w, 3))
            sig = bright_signature(rgb)

            # 1. 几乎全黑/无亮字的画面（黑屏转场、无对话框 CG），直接跳过 OCR
            energy = float(sig.mean())
            if energy < blank_energy_threshold:
                if last_ocr is not None and last_static_ms is not None and last_static_ms > last_emit_ms:
                    emit(last_static_ms, last_ocr[0], last_ocr[1], last_ocr[2], fidx - 1, True)
                frames_blank_skipped += 1
                prev_sig = sig
                last_ocr = None
                last_static_ms = None
                continue

            # 2. 帧差去重：综合平均亮字差与发生明显跳变的亮像素数，既跳过静止停顿又不漏短台词切换
            if prev_sig is not None:
                abs_diff = np.abs(sig - prev_sig)
                diff = float(abs_diff.mean())
                changed_px = int((abs_diff >= diff_pixel_delta).sum())
                if diff < diff_threshold and changed_px < effective_pixel_count:
                    frames_diff_skipped += 1
                    last_static_ms = t_ms
                    if last_ocr is not None and (t_ms - last_emit_ms) >= heartbeat_ms:
                        emit(t_ms, last_ocr[0], last_ocr[1], last_ocr[2], fidx, True)
                    continue

            # 离开静止段前先补记一次静止尾时间戳，确保 [t_start_ms, t_end_ms] 完整覆盖 UP 暂停时长
            if last_ocr is not None and last_static_ms is not None and last_static_ms > last_emit_ms:
                emit(last_static_ms, last_ocr[0], last_ocr[1], last_ocr[2], fidx - 1, True)
            last_static_ms = None

            # 3. 仅在发生实质文字变化时调用 PP-OCR ONNX（RapidOCR 接受 BGR ndarray）
            bgr = rgb[:, :, ::-1]
            res, _ = engine(bgr, use_det=True, use_cls=False, use_rec=True)
            frames_ocr_ran += 1
            prev_sig = sig

            spk, txt, conf = split_speaker_and_text(
                res,
                full_w=int(round(full_w * scale_factor)),
                crop_x=int(round(crop_x * scale_factor)),
                crop_h=out_h,
                speaker_max_x=preset.speaker_max_x,
                speaker_max_rel_y=preset.speaker_max_rel_y,
                min_conf=min_box_conf,
                speaker_layout=preset.speaker_layout,
            )
            if txt:
                last_ocr = (spk, txt, conf)
                emit(t_ms, spk, txt, conf, fidx, False)
            else:
                last_ocr = None

        # 视频结束时收尾最后一个静止段
        if last_ocr is not None and last_static_ms is not None and last_static_ms > last_emit_ms:
            emit(last_static_ms, last_ocr[0], last_ocr[1], last_ocr[2], frames_decoded - 1, True)

    stderr_txt = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    rc = proc.wait()
    if rc != 0:
        raise RuntimeError(f"ffmpeg exited with {rc}: {stderr_txt[:500]}")

    elapsed = round(time.time() - t0, 2)
    stats = {
        "video": str(video),
        "output": str(output),
        "preset": preset_name,
        "resolution": [full_w, full_h],
        "duration_s": round(duration_s, 2),
        "fps": fps,
        "crop_px": [crop_x, crop_y, crop_w, crop_h],
        "upscale": scale_factor,
        "frames_decoded": frames_decoded,
        "frames_blank_skipped": frames_blank_skipped,
        "frames_diff_skipped": frames_diff_skipped,
        "frames_ocr_ran": frames_ocr_ran,
        "ocr_skip_ratio": round(1.0 - (frames_ocr_ran / max(1, frames_decoded)), 4),
        "records_written": records_written,
        "elapsed_s": elapsed,
    }
    if stats_path is not None:
        stats_path.parent.mkdir(parents=True, exist_ok=True)
        stats_path.write_text(json.dumps(stats, ensure_ascii=False, indent=2), encoding="utf-8")
    return stats


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="对视频对白框 ROI 做抽帧、帧差去重与 RapidOCR 识别")
    ap.add_argument("--video", type=Path, required=True)
    ap.add_argument("-o", "--output", type=Path, required=True)
    ap.add_argument("--stats", type=Path)
    ap.add_argument("--ffmpeg", help="ffmpeg 可执行文件路径")
    ap.add_argument("--preset", default="arknights", choices=sorted(PRESETS.keys()))
    ap.add_argument("--roi", help="手动覆盖归一化裁剪区域 x,y,w,h")
    ap.add_argument("--fps", type=float, default=1.5)
    ap.add_argument("--diff-threshold", type=float, default=0.45)
    ap.add_argument("--diff-pixel-count", type=int, default=120)
    ap.add_argument("--blank-threshold", type=float, default=0.08)
    ap.add_argument("--heartbeat-ms", type=int, default=2500)
    ap.add_argument("--min-conf", type=float, default=0.40)
    ap.add_argument("--start-sec", type=float, help="从第 N 秒开始抽帧（断点续跑/切片用）")
    ap.add_argument("--max-duration", type=float, help="仅处理前 N 秒（调试用）")
    ap.add_argument("--upscale", type=float, default=0.0, help="ROI 放大倍数（0=宽度<1000自动1.5x）")
    ap.add_argument("--threads", type=int, default=4, help="RapidOCR 与 ffmpeg 线程数")
    args = ap.parse_args(argv)

    roi_override = parse_roi(args.roi) if args.roi else None
    stats = run_video_ocr(
        args.video,
        args.output,
        stats_path=args.stats,
        ffmpeg=args.ffmpeg,
        preset_name=args.preset,
        roi_override=roi_override,
        fps=args.fps,
        diff_threshold=args.diff_threshold,
        diff_pixel_count=args.diff_pixel_count,
        blank_energy_threshold=args.blank_threshold,
        heartbeat_ms=args.heartbeat_ms,
        min_box_conf=args.min_conf,
        start_sec=args.start_sec,
        max_duration_sec=args.max_duration,
        upscale=args.upscale,
        threads=args.threads,
    )
    print(json.dumps(stats, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
