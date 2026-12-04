#!/usr/bin/env python3
"""针对弹幕爆点截取多时刻关键帧拼图并关联同源 OCR 上下文。

对每个爆点 t_peak，抽取 [t_peak - 3s, t_peak - 1s, t_peak + 1s] 三帧并拼成一张带时间戳标注的横图，
同时汇集 [t_peak - 6s, t_peak + 3s] 内的 `ocr_hit` / `ocr_hud` / `roi_change` 事件，
供 Gemini 多模态归因分析使用。
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw

from tools.formulaic.battle_ocr import find_ffmpeg


def extract_single_frame(
    ffmpeg: str,
    video: Path,
    t_s: float,
    out_jpg: Path,
    width: int = 640,
) -> bool:
    t_clamped = max(0.0, t_s)
    cmd = [
        ffmpeg,
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        f"{t_clamped:.3f}",
        "-i",
        str(video),
        "-frames:v",
        "1",
        "-vf",
        f"scale={width}:-2",
        "-q:v",
        "4",
        "-y",
        str(out_jpg),
    ]
    res = subprocess.run(cmd, capture_output=True)
    return res.returncode == 0 and out_jpg.exists() and out_jpg.stat().st_size > 0


def stitch_contact_sheet(
    frame_paths: list[tuple[float, Path]],
    out_path: Path,
    header_text: str,
) -> bool:
    imgs: list[tuple[float, Image.Image]] = []
    for ts, p in frame_paths:
        if p.exists():
            imgs.append((ts, Image.open(p).convert("RGB")))
    if not imgs:
        return False

    w = imgs[0][1].width
    h = imgs[0][1].height
    banner_h = 28
    pad = 4
    total_w = len(imgs) * w + (len(imgs) - 1) * pad
    total_h = banner_h + h
    canvas = Image.new("RGB", (total_w, total_h), (20, 22, 26))
    draw = ImageDraw.Draw(canvas)
    draw.text((8, 6), header_text[:120], fill=(240, 240, 240))

    for i, (ts, im) in enumerate(imgs):
        x = i * (w + pad)
        if im.size != (w, h):
            im = im.resize((w, h))
        canvas.paste(im, (x, banner_h))
        mm, ss = divmod(int(ts), 60)
        label = f"t={mm:02d}:{ss:02d} ({ts:.1f}s)"
        draw.rectangle([x + 6, banner_h + 6, x + 150, banner_h + 26], fill=(0, 0, 0))
        draw.text((x + 10, banner_h + 9), label, fill=(255, 225, 80))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_path, format="JPEG", quality=82)
    for _, im in imgs:
        im.close()
    return True


def load_events_jsonl(path: Path) -> list[dict]:
    if not path or not path.exists():
        return []
    events = []
    with path.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line or line.startswith("#") or line.startswith("//"):
                continue
            events.append(json.loads(line))
    return events


def summarize_ocr_context(events: list[dict], t_lo: float, t_hi: float) -> dict:
    ocr_hits = []
    hud_snapshots = []
    roi_changes = []
    for ev in events:
        t = float(ev.get("t") or 0.0)
        if t < t_lo or t > t_hi:
            continue
        kind = ev.get("kind")
        fields = ev.get("fields") or {}
        if kind == "ocr_hit":
            ocr_hits.append({
                "t": round(t, 2),
                "roi": fields.get("roi_name"),
                "text": fields.get("text", "")[:140],
            })
        elif kind == "ocr_hud":
            hud_snapshots.append({"t": round(t, 2), **fields})
        elif kind == "roi_change":
            roi_changes.append({
                "t": round(t, 2),
                "roi": fields.get("roi_name"),
                "diff_ratio": fields.get("diff_ratio"),
                "diff_mad": fields.get("diff_mad"),
            })
    return {
        "window": [round(t_lo, 2), round(t_hi, 2)],
        "ocr_hits": ocr_hits[:30],
        "hud_snapshots": hud_snapshots[:20],
        "roi_changes": roi_changes[:20],
        "max_diff_ratio": max((c.get("diff_ratio") or 0.0 for c in roi_changes), default=0.0),
    }


def build_peak_bundles(
    *,
    video: Path,
    peaks_path: Path,
    events_path: Path | None,
    out_dir: Path,
    ffmpeg: str | None = None,
    top_n: int = 12,
    frame_width: int = 512,
) -> dict:
    ffmpeg_bin = find_ffmpeg(ffmpeg)
    peaks_data = json.loads(peaks_path.read_text(encoding="utf-8"))
    events = load_events_jsonl(events_path) if events_path else []
    bvid = peaks_data.get("bvid") or video.parent.name

    all_peaks = peaks_data.get("peaks") or []
    # 按弹幕数降序选 Top N，再按时间排回顺序
    chosen = sorted(all_peaks, key=lambda p: p.get("danmaku_count", 0), reverse=True)[:top_n]
    chosen.sort(key=lambda p: p.get("t_peak_s", 0.0))

    sheets_dir = out_dir / "sheets"
    tmp_dir = out_dir / "_tmp_frames"
    sheets_dir.mkdir(parents=True, exist_ok=True)
    tmp_dir.mkdir(parents=True, exist_ok=True)

    bundles = []
    for p in chosen:
        pid = p["peak_id"]
        tp = float(p["t_peak_s"])
        offsets = [-3.0, -1.0, 1.0]
        frames: list[tuple[float, Path]] = []
        for idx, off in enumerate(offsets):
            ts = max(0.0, tp + off)
            fp = tmp_dir / f"{bvid}_{pid}_f{idx}.jpg"
            if extract_single_frame(ffmpeg_bin, video, ts, fp, width=frame_width):
                frames.append((ts, fp))

        top_label = p["clusters"][0]["label"] if p.get("clusters") else "unknown"
        sheet_path = sheets_dir / f"{bvid}_{pid}.jpg"
        ok = stitch_contact_sheet(
            frames,
            sheet_path,
            header_text=f"{bvid} {pid} @ {tp:.0f}s | dm={p['danmaku_count']} z={p['z_score']}",
        )
        # 清理单帧临时文件
        for _, fp in frames:
            try:
                fp.unlink()
            except OSError:
                pass

        ocr_ctx = summarize_ocr_context(events, max(0.0, tp - 6.0), tp + 3.0)
        bundles.append({
            "bvid": bvid,
            "title": peaks_data.get("title", ""),
            "peak_id": pid,
            "t_peak_s": tp,
            "t_start_s": p["t_start_s"],
            "t_end_s": p["t_end_s"],
            "danmaku_count": p["danmaku_count"],
            "z_score": p["z_score"],
            "top_cluster": top_label,
            "clusters": p.get("clusters", []),
            "sheet_path": str(sheet_path) if ok else None,
            "ocr_context": ocr_ctx,
        })

    try:
        tmp_dir.rmdir()
    except OSError:
        pass

    result = {
        "bvid": bvid,
        "title": peaks_data.get("title", ""),
        "owner": peaks_data.get("owner"),
        "bundle_count": len(bundles),
        "bundles": bundles,
    }
    out_json = out_dir / f"{bvid}_bundles.json"
    out_json.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    return result


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="为弹幕爆点生成三帧拼图与同源 OCR 上下文包")
    ap.add_argument("--video", type=Path, required=True)
    ap.add_argument("--peaks", type=Path, required=True)
    ap.add_argument("--events", type=Path)
    ap.add_argument("-o", "--out-dir", type=Path, required=True)
    ap.add_argument("--ffmpeg")
    ap.add_argument("--top-n", type=int, default=12)
    ap.add_argument("--frame-width", type=int, default=512)
    args = ap.parse_args(argv)

    res = build_peak_bundles(
        video=args.video,
        peaks_path=args.peaks,
        events_path=args.events,
        out_dir=args.out_dir,
        ffmpeg=args.ffmpeg,
        top_n=args.top_n,
        frame_width=args.frame_width,
    )
    print(f"[{res['bvid']}] built {res['bundle_count']} peak bundles in {args.out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
