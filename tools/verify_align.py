#!/usr/bin/env python3
"""W4 抽样核验与弹幕时机对比工具。

提供两个子命令：
1. `sample-anchors`：从多个视频的对齐锚点中分层随机抽 N 个（默认 30 个），
   用 ffmpeg 抽取对应时刻的视频帧截图并拼出便于人工目视核对的缩略总览图 + manifest。
2. `compare-danmaku`：从合并后的固定弹幕轨中选取若干高能剧情片段，
   与各原视频对应时刻的原始弹幕并排对照，计算跨视频时机对齐指标并输出 Markdown/JSON 报告。
"""
from __future__ import annotations

import argparse
import json
import math
import random
import shutil
import subprocess
import sys
from collections import defaultdict
from pathlib import Path


def find_ffmpeg(explicit: str | None = None) -> str:
    if explicit:
        return explicit
    w = shutil.which("ffmpeg")
    if w:
        return w
    for c in [
        r"C:\ffmpeg\bin\ffmpeg.exe",
    ]:
        if Path(c).exists():
            return c
    raise FileNotFoundError("ffmpeg not found")


def read_jsonl(path: Path) -> list[dict]:
    items = []
    with path.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                items.append(json.loads(line))
    return items


def fmt_ms(ms: int) -> str:
    s = ms / 1000.0
    m = int(s // 60)
    rem = s - m * 60
    return f"{m:02d}:{rem:05.2f}"


def cmd_sample_anchors(args: argparse.Namespace) -> int:
    ffmpeg = find_ffmpeg(args.ffmpeg)
    rng = random.Random(args.seed)

    # 解析 --source label=anchors.jsonl=video.m4s
    sources: list[tuple[str, Path, Path, list[dict]]] = []
    for raw in args.source:
        parts = raw.split("=", 2)
        if len(parts) != 3:
            raise ValueError(f"expected --source LABEL=ANCHORS_JSONL=VIDEO_PATH, got {raw!r}")
        label, apath, vpath = parts[0], Path(parts[1]), Path(parts[2])
        anchors = read_jsonl(apath)
        sources.append((label, apath, vpath, anchors))

    out_dir: Path = args.output_dir
    frames_dir = out_dir / "frames"
    crops_dir = out_dir / "crops"
    frames_dir.mkdir(parents=True, exist_ok=True)
    crops_dir.mkdir(parents=True, exist_ok=True)

    # 按来源均匀分层抽取共 args.count 个锚点
    per_src = args.count // len(sources)
    remainder = args.count % len(sources)
    sampled: list[dict] = []

    for idx, (label, _apath, vpath, anchors) in enumerate(sources):
        quota = per_src + (1 if idx < remainder else 0)
        pool = list(anchors)
        if len(pool) > quota:
            picked = rng.sample(pool, quota)
            picked.sort(key=lambda a: a["t_start_ms"])
        else:
            picked = pool
        for a in picked:
            dur = max(0, int(a["t_end_ms"]) - int(a["t_start_ms"]))
            t_sample_ms = int(a["t_start_ms"]) + min(900, dur // 2)
            sampled.append({
                "source_label": label,
                "video_path": str(vpath),
                "anchor_idx": a["anchor_idx"],
                "story_id": a["story_id"],
                "line_index": a["line_index"],
                "visit_index": a.get("visit_index", 0),
                "t_start_ms": a["t_start_ms"],
                "t_end_ms": a["t_end_ms"],
                "t_sample_ms": t_sample_ms,
                "t_sample_fmt": fmt_ms(t_sample_ms),
                "similarity": a["similarity"],
                "speaker": a.get("speaker", ""),
                "ref_text": a["ref_text"],
                "ocr_text": a["ocr_text"],
                "transition": a.get("transition", ""),
            })

    # 抽全帧（缩放到 960x540 便于快速查看）和原始分辨率底部对白框裁剪（清晰辨认每个字）
    for i, item in enumerate(sampled, start=1):
        item["sample_no"] = i
        tag = f"s{i:02d}_{item['source_label']}_{item['story_id']}_L{item['line_index']}"
        full_jpg = frames_dir / f"{tag}.jpg"
        crop_jpg = crops_dir / f"{tag}_box.jpg"
        ss = f"{item['t_sample_ms'] / 1000.0:.3f}"

        subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
                "-ss", ss, "-i", item["video_path"],
                "-frames:v", "1", "-vf", "scale=960:-1", "-q:v", "3",
                str(full_jpg),
            ],
            check=True,
        )
        # 支持自定义裁剪区域（默认 0.04,0.74,0.92,0.25 覆盖 5 款游戏底部对白框）
        cx, cy, cw, ch = (0.04, 0.74, 0.92, 0.25)
        if getattr(args, "crop", None):
            parts = [float(v.strip()) for v in args.crop.split(",")]
            if len(parts) == 4:
                cx, cy, cw, ch = parts
        crop_filter = f"crop=iw*{cw}:ih*{ch}:iw*{cx}:ih*{cy}"
        subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
                "-ss", ss, "-i", item["video_path"],
                "-frames:v", "1", "-vf", crop_filter, "-q:v", "2",
                str(crop_jpg),
            ],
            check=True,
        )
        item["frame_file"] = str(full_jpg)
        item["crop_file"] = str(crop_jpg)

    # 拼出高清晰度对白框拼图页（每页 6 张纵向排布 + 序号/参考台词文字，便于人工逐帧对照）
    try:
        from PIL import Image, ImageDraw, ImageFont

        font = None
        for fp in [
            r"C:\Windows\Fonts\msyh.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
            r"C:\Windows\Fonts\simsun.ttc",
        ]:
            if Path(fp).exists():
                font = ImageFont.truetype(fp, 24)
                break
        if font is None:
            font = ImageFont.load_default()

        sheets_dir = out_dir / "sheets"
        sheets_dir.mkdir(parents=True, exist_ok=True)
        per_sheet = 6
        sheet_paths = []
        for s_idx in range(0, len(sampled), per_sheet):
            chunk = sampled[s_idx : s_idx + per_sheet]
            tile_w, crop_h, hdr_h = 1280, 188, 72
            canvas = Image.new("RGB", (tile_w, len(chunk) * (crop_h + hdr_h + 6)), (24, 24, 28))
            draw = ImageDraw.Draw(canvas)
            y_cur = 0
            for it in chunk:
                hdr = (
                    f"#{it['sample_no']:02d} [{it['source_label']}] @{it['t_sample_fmt']} "
                    f"({it['story_id']}#{it['line_index']}, sim={it['similarity']:.3f}, {it['transition']})"
                )
                ref = f"REF [{it['speaker']}]: {it['ref_text']}"
                draw.rectangle([0, y_cur, tile_w, y_cur + hdr_h], fill=(38, 42, 52))
                draw.text((12, y_cur + 6), hdr[:115], fill=(150, 220, 255), font=font)
                draw.text((12, y_cur + 38), ref[:72], fill=(255, 245, 190), font=font)
                im = Image.open(it["crop_file"]).convert("RGB")
                im = im.resize((tile_w, crop_h), Image.Resampling.LANCZOS)
                canvas.paste(im, (0, y_cur + hdr_h))
                y_cur += hdr_h + crop_h + 6
            sp = sheets_dir / f"sheet_{s_idx // per_sheet + 1:02d}.jpg"
            canvas.save(sp, quality=90)
            sheet_paths.append(str(sp))
    except Exception as exc:
        sheet_paths = []
        print(f"warn: contact sheets skipped: {exc}", file=sys.stderr)

    manifest = {
        "seed": args.seed,
        "total_sampled": len(sampled),
        "sheets": sheet_paths,
        "samples": sampled,
    }
    manifest_path = out_dir / "samples_manifest.json"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"manifest": str(manifest_path), "total_sampled": len(sampled), "sheets": sheet_paths}, ensure_ascii=False, indent=2))
    return 0


def cmd_compare_danmaku(args: argparse.Namespace) -> int:
    story_lines = read_jsonl(args.story)
    story_map: dict[tuple[str, int], dict] = {
        (r["story_id"], int(r["line_index"])): r for r in story_lines
    }
    merged = read_jsonl(args.merged)

    # --video source_id=anchors.jsonl=raw_danmaku.jsonl
    videos: dict[str, dict] = {}
    for raw in args.video:
        parts = raw.split("=", 2)
        if len(parts) != 3:
            raise ValueError(f"expected --video SOURCE_ID=ANCHORS=RAW_DM, got {raw!r}")
        sid, apath, dpath = parts[0], Path(parts[1]), Path(parts[2])
        anchors = read_jsonl(apath)
        raw_dm = read_jsonl(dpath)
        anchor_by_key: dict[tuple[str, int], dict] = {}
        for a in anchors:
            k = (a["story_id"], int(a["line_index"]))
            if k not in anchor_by_key:
                anchor_by_key[k] = a
        videos[sid] = {"anchors": anchors, "anchor_by_key": anchor_by_key, "raw_dm": raw_dm}

    # 按 (story_id, line_index) 聚合合并后弹幕
    by_anchor: dict[tuple[str, int], list[dict]] = defaultdict(list)
    for rec in merged:
        by_anchor[(rec["story_id"], int(rec["line_index"]))].append(rec)

    # 寻找同时在所有视频都有锚点、且合并后弹幕最丰富的连续台词窗口（每段 6 句）
    src_ids = list(videos.keys())
    shared_keys = [
        (r["story_id"], int(r["line_index"]))
        for r in story_lines
        if all((r["story_id"], int(r["line_index"])) in videos[s]["anchor_by_key"] for s in src_ids)
    ]

    # 计算跨视频同台词弹幕量与偏移统计
    shared_with_both_dm = 0
    offset_diffs_ms: list[float] = []
    for k in shared_keys:
        recs = by_anchor.get(k, [])
        per_s: dict[str, list[int]] = defaultdict(list)
        for r in recs:
            per_s[r["source_id"]].append(int(r["offset_ms"]))
        if len(src_ids) >= 2 and all(per_s.get(s) for s in src_ids[:2]):
            shared_with_both_dm += 1
            med0 = sorted(per_s[src_ids[0]])[len(per_s[src_ids[0]]) // 2]
            med1 = sorted(per_s[src_ids[1]])[len(per_s[src_ids[1]]) // 2]
            offset_diffs_ms.append(abs(med0 - med1))

    # 挑选分布在不同剧情位置（前/中/后）的 4 个高弹幕 5 句窗口进行详细并排对比
    win_size = 5
    candidates = []
    for i in range(0, max(0, len(shared_keys) - win_size + 1)):
        wk = shared_keys[i : i + win_size]
        if len({x[0] for x in wk}) != 1:
            continue
        # 至少涵盖两个视频的弹幕
        per_src_cnt = {s: 0 for s in src_ids}
        total = 0
        for k in wk:
            for r in by_anchor.get(k, []):
                total += 1
                if r["source_id"] in per_src_cnt:
                    per_src_cnt[r["source_id"]] += 1
        if all(c >= 3 for c in per_src_cnt.values()):
            candidates.append((total, i, wk, per_src_cnt))

    # 在前、中前、中后、后四个区间各取弹幕最多的 1 个窗口（避免扎堆）
    chosen = []
    if candidates:
        n_shared = len(shared_keys)
        buckets = 4
        for b in range(buckets):
            lo = (n_shared * b) // buckets
            hi = (n_shared * (b + 1)) // buckets
            in_b = [c for c in candidates if lo <= c[1] < hi]
            if in_b:
                in_b.sort(key=lambda x: x[0], reverse=True)
                chosen.append(in_b[0])

    segments_report = []
    md_lines = [
        "# 合并固定弹幕轨 vs 原视频同期弹幕时机对照报告",
        "",
        f"- 对比视频源：`{', '.join(src_ids)}`",
        f"- 共享对齐台词锚点数：{len(shared_keys)}",
        f"- 双源均有弹幕的共享锚点数：{shared_with_both_dm}",
    ]
    if offset_diffs_ms:
        offset_diffs_ms.sort()
        med_diff = offset_diffs_ms[len(offset_diffs_ms) // 2]
        mean_diff = sum(offset_diffs_ms) / len(offset_diffs_ms)
        md_lines.append(
            f"- 同台词双源弹幕中位偏移差（|median_offset_A - median_offset_B|）：中位数 `{med_diff:.0f} ms`，均值 `{mean_diff:.0f} ms`"
        )
    md_lines.append("")

    for seg_no, (total, _pos, wk, per_src_cnt) in enumerate(chosen, start=1):
        sid0, l_start = wk[0]
        _, l_end = wk[-1]
        md_lines.append(f"## 片段 {seg_no}：`{sid0}` 台词 #{l_start}–#{l_end}（合并弹幕 {total} 条，各源分布 {per_src_cnt}）")
        md_lines.append("")

        seg_obj = {
            "segment_no": seg_no,
            "story_id": sid0,
            "line_start": l_start,
            "line_end": l_end,
            "per_source_counts": per_src_cnt,
            "lines": [],
        }

        for k in wk:
            st = story_map.get(k, {})
            spk = st.get("speaker", "")
            txt = st.get("text", "")
            md_lines.append(f"### 台词 `{k[0]}#{k[1]}` 【{spk or '旁白'}】{txt}")
            line_rec = {"story_id": k[0], "line_index": k[1], "speaker": spk, "text": txt, "video_times": {}, "merged": [], "orig_window": {}}

            # 每个原视频该台词出现的真实时刻区间与原视频该区间前后原始弹幕
            for s in src_ids:
                anc = videos[s]["anchor_by_key"][k]
                t0, t1 = int(anc["t_start_ms"]), int(anc["t_end_ms"])
                dur_s = (t1 - t0) / 1000.0
                line_rec["video_times"][s] = {"t_start_ms": t0, "t_end_ms": t1}
                md_lines.append(f"- 原视频 `{s}` 出现时间：`{fmt_ms(t0)} ~ {fmt_ms(t1)}`（停留 {dur_s:.1f}s）")
                orig_hits = [
                    d for d in videos[s]["raw_dm"]
                    if t0 <= int(d.get("progress_ms", 0)) <= min(t1 + 4000, t0 + 15000)
                ]
                line_rec["orig_window"][s] = [
                    {"progress_ms": int(d.get("progress_ms", 0)), "rel_ms": int(d.get("progress_ms", 0)) - t0, "content": d["content"]}
                    for d in orig_hits[:8]
                ]

            recs = by_anchor.get(k, [])
            md_lines.append("")
            md_lines.append("| 合并偏移 | 来源 | 原视频时刻 | 合并计数 | 弹幕正文 |")
            md_lines.append("|---:|---|---|---:|---|")
            for r in recs[:12]:
                md_lines.append(
                    f"| +{r['offset_ms']}ms | `{r['source_id']}` | {fmt_ms(r['source_progress_ms'])} | {r.get('merged_count', 1)} | {r['text']} |"
                )
                line_rec["merged"].append({
                    "offset_ms": r["offset_ms"],
                    "source_id": r["source_id"],
                    "source_progress_ms": r["source_progress_ms"],
                    "merged_count": r.get("merged_count", 1),
                    "text": r["text"],
                })
            if len(recs) > 12:
                md_lines.append(f"| ... | | | | （本句共 {len(recs)} 条，略去其余 {len(recs) - 12} 条） |")
            md_lines.append("")
            seg_obj["lines"].append(line_rec)

        segments_report.append(seg_obj)

    args.output_md.parent.mkdir(parents=True, exist_ok=True)
    args.output_md.write_text("\n".join(md_lines), encoding="utf-8")
    if args.output_json:
        args.output_json.parent.mkdir(parents=True, exist_ok=True)
        summary = {
            "sources": src_ids,
            "shared_anchors": len(shared_keys),
            "shared_anchors_with_both_dm": shared_with_both_dm,
            "median_offset_diff_ms": round(offset_diffs_ms[len(offset_diffs_ms) // 2], 1) if offset_diffs_ms else None,
            "mean_offset_diff_ms": round(sum(offset_diffs_ms) / len(offset_diffs_ms), 1) if offset_diffs_ms else None,
            "segments": segments_report,
        }
        args.output_json.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({
        "output_md": str(args.output_md),
        "shared_anchors": len(shared_keys),
        "shared_anchors_with_both_dm": shared_with_both_dm,
        "segments_selected": len(chosen),
    }, ensure_ascii=False, indent=2))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="W4 锚点截图抽检与弹幕时机对比工具")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p1 = sub.add_parser("sample-anchors", help="随机抽取 N 个锚点并生成视频帧核验截图")
    p1.add_argument("--source", action="append", required=True, help="LABEL=ANCHORS_JSONL=VIDEO_PATH")
    p1.add_argument("--count", type=int, default=30)
    p1.add_argument("--seed", type=int, default=20261203)
    p1.add_argument("--crop", help="归一化裁剪区域 x,y,w,h（默认 0.04,0.74,0.92,0.25）")
    p1.add_argument("--ffmpeg")
    p1.add_argument("-o", "--output-dir", type=Path, required=True)

    p2 = sub.add_parser("compare-danmaku", help="对比合并弹幕轨与各原视频同期弹幕时机")
    p2.add_argument("--story", type=Path, required=True)
    p2.add_argument("--merged", type=Path, required=True)
    p2.add_argument("--video", action="append", required=True, help="SOURCE_ID=ANCHORS_JSONL=RAW_DM_JSONL")
    p2.add_argument("--output-md", type=Path, required=True)
    p2.add_argument("--output-json", type=Path)

    args = ap.parse_args(argv)
    if args.cmd == "sample-anchors":
        return cmd_sample_anchors(args)
    if args.cmd == "compare-danmaku":
        return cmd_compare_danmaku(args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
