#!/usr/bin/env python3
"""W4 端到端离线流水线入口：剧情台词索引 → B 站素材采集 → ROI OCR → Rust 对齐 → 多视频固定弹幕轨聚合。

示例（在测试机上跑第十四章 14-1 双 UP 主聚合）：
  python tools/w4_pipeline.py \
      --game arknights --chapter main_14 \
      --video BV1eT421X7Nc:1 --video BV1Zp421S739:1 \
      --data-dir .\\data \
      --align-bin .\\bin\\dmc-align.exe \
      --out-name main_14_14-1_fixed
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent


def run_cmd(cmd: list[str], label: str) -> None:
    print(f"[w4] {label}: {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, check=True)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="W4 剧情视频→台词锚点→多视频固定弹幕轨流水线")
    ap.add_argument("--game", default="arknights")
    ap.add_argument("--chapter", required=True, help="章节 ID（如 main_14、100001、e1、Chapter050、S0）")
    ap.add_argument("--local-repo", type=Path, help="本地剧情数据仓路径（如边狱巴士 LLC_zh-CN 目录）")
    ap.add_argument("--video", action="append", required=True, help="BVID:PAGE（可重复指定多个 UP 主视频）")
    ap.add_argument("--data-dir", type=Path, required=True, help="离线数据根目录")
    ap.add_argument("--align-bin", type=Path, required=True, help="dmc-align 可执行文件路径")
    ap.add_argument("--bridge", default="http://127.0.0.1:19340")
    ap.add_argument("--fps", type=float, default=1.2)
    ap.add_argument("--preset", default="arknights")
    ap.add_argument("--out-name", required=True, help="输出固定弹幕轨前缀名")
    ap.add_argument("--skip-fetch", action="store_true", help="已下载弹幕和视频时跳过采集")
    ap.add_argument("--skip-ocr", action="store_true", help="已有 OCR JSONL 时跳过 OCR")
    ap.add_argument("--verify-samples", type=int, default=30)
    args = ap.parse_args(argv)

    py = sys.executable
    data_dir: Path = args.data_dir
    story_path = data_dir / "story" / f"{args.chapter}_story.jsonl"
    ocr_dir = data_dir / "ocr"
    align_dir = data_dir / "aligned" / args.out_name
    verify_dir = data_dir / "verify" / args.out_name
    align_dir.mkdir(parents=True, exist_ok=True)

    # 1. 构建章节剧情台词库
    if not story_path.exists():
        story_cmd = [
            py, str(TOOLS_DIR / "story_index.py"),
            "--game", args.game,
            "--chapter", args.chapter,
            "--cache-dir", str(data_dir / "story_cache"),
            "-o", str(story_path),
        ]
        if args.local_repo:
            story_cmd += ["--local-repo", str(args.local_repo)]
        run_cmd(story_cmd, "story_index")

    mapped_files: list[Path] = []
    verify_anchor_args: list[str] = []
    verify_dm_args: list[str] = []

    for spec in args.video:
        if ":" in spec:
            bvid, page_s = spec.split(":", 1)
            page = int(page_s)
        else:
            bvid, page = spec, 1
        src_id = f"{bvid}#p{page}"
        tag = f"{bvid}_p{page}"
        bili_dir = data_dir / "bili" / bvid

        # 2. 采集弹幕与视频
        if not args.skip_fetch and (TOOLS_DIR / "bili_fetch.py").exists():
            run_cmd(
                [
                    py, str(TOOLS_DIR / "bili_fetch.py"),
                    "--bridge", args.bridge,
                    "--data-dir", str(data_dir),
                    "fetch", bvid, "-p", str(page), "--what", "video", "--qn", "80",
                ],
                f"bili_fetch {src_id}",
            )

        vids = sorted(
            [p for p in bili_dir.glob(f"p{page}.video.*") if p.suffix.lower() in (".m4s", ".mp4", ".mkv", ".flv")],
            key=lambda p: (0 if p.suffix.lower() == ".m4s" else 1, -p.stat().st_size),
        )
        if not vids:
            raise FileNotFoundError(f"no video file found in {bili_dir} for p{page}")
        video_path = vids[0]
        dm_path = bili_dir / f"p{page}.danmaku.jsonl"

        # 3. ROI OCR
        ocr_path = ocr_dir / f"{tag}.ocr.jsonl"
        if not args.skip_ocr or not ocr_path.exists():
            run_cmd(
                [
                    py, str(TOOLS_DIR / "video_ocr.py"),
                    "--video", str(video_path),
                    "-o", str(ocr_path),
                    "--stats", str(ocr_dir / f"{tag}.ocr_stats.json"),
                    "--preset", args.preset,
                    "--fps", str(args.fps),
                ],
                f"video_ocr {src_id}",
            )

        # 4. Rust dmc-align：视频时间 -> 台词锚点
        anchors_path = align_dir / f"{tag}.anchors.jsonl"
        run_cmd(
            [
                str(args.align_bin), "align",
                "--story", str(story_path),
                "--ocr", str(ocr_path),
                "-o", str(anchors_path),
                "--span-debug", str(align_dir / f"{tag}.spans.jsonl"),
                "--stats", str(align_dir / f"{tag}.align_stats.json"),
            ],
            f"dmc-align align {src_id}",
        )

        # 5a. 单视频弹幕换算
        mapped_path = align_dir / f"{tag}.mapped_danmaku.jsonl"
        run_cmd(
            [
                str(args.align_bin), "map",
                "--anchors", str(anchors_path),
                "--danmaku", str(dm_path),
                "--source-id", src_id,
                "-o", str(mapped_path),
                "--stats", str(align_dir / f"{tag}.map_stats.json"),
            ],
            f"dmc-align map {src_id}",
        )

        mapped_files.append(mapped_path)
        verify_anchor_args += ["--source", f"{bvid}={anchors_path}={video_path}"]
        verify_dm_args += ["--video", f"{src_id}={anchors_path}={dm_path}"]

    # 5b. 多视频固定弹幕轨合并去重
    merged_path = align_dir / f"{args.out_name}.fixed_danmaku.jsonl"
    merge_cmd = [
        str(args.align_bin), "merge",
        "--story", str(story_path),
        "--inputs", *[str(p) for p in mapped_files],
        "-o", str(merged_path),
        "--stats", str(align_dir / f"{args.out_name}.merge_stats.json"),
    ]
    run_cmd(merge_cmd, "dmc-align merge")

    # 6. 自动生成 30 锚点抽检截图与弹幕时机对比报告
    if args.verify_samples > 0:
        run_cmd(
            [
                py, str(TOOLS_DIR / "verify_align.py"), "sample-anchors",
                *verify_anchor_args,
                "--count", str(args.verify_samples),
                "-o", str(verify_dir / "anchors_30"),
            ],
            "verify sample-anchors",
        )
        run_cmd(
            [
                py, str(TOOLS_DIR / "verify_align.py"), "compare-danmaku",
                "--story", str(story_path),
                "--merged", str(merged_path),
                *verify_dm_args,
                "--output-md", str(verify_dir / "danmaku_timing_compare.md"),
                "--output-json", str(verify_dir / "danmaku_timing_compare.json"),
            ],
            "verify compare-danmaku",
        )

    print(json.dumps({"merged_track": str(merged_path), "verify_dir": str(verify_dir)}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
