#!/usr/bin/env python3
"""W7a 盲测片段构建器：
1. 将 W4/W5b 合并固定弹幕轨按第三 UP 主视频的 OCR 台词锚点重新投影（剧情组 B 版）。
2. 解析真实 Rust `dmc replay --dry-run` 输出获取 W5a 公式化规则触发弹幕（公式化组 B 版）。
3. 生成「随机时刻撒同样弹幕」的下限对照（C 版）。
4. 用同一套 ASS 渲染器（同字体/同字号/同速度/同泳道防重叠）烧录成 720p H.264 MP4。
5. 打乱片段顺序、随机交换左右位置、混淆输出文件名，并把匿名清单与答案表严格分文件保存。
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
import random
import re
import subprocess
import sys
from pathlib import Path

from tools.blindtest.ass_renderer import DanmakuItem, RenderConfig, normalize_mode, write_ass_file
from tools.filter_danmaku import select_danmaku_by_heat_and_independence

ACTION_RE = re.compile(r'^\s+\+@\s*([0-9.]+)s\s+\[([^\]]+)\]\s+DANMAKU\(([^)]+)\)\s+"(.*)"$')
EVENT_RE = re.compile(r"^\[\s*t=\s*([0-9.]+)s\]\s+EVENT\s+(\S+)\s+->\s+(\d+)\s+action")


def load_jsonl(path: Path) -> list[dict]:
    out = []
    with path.open("r", encoding="utf-8") as fh:
        for line in fh:
            s = line.strip()
            if s:
                out.append(json.loads(s))
    return out


def load_real_danmaku_window(
    danmaku_jsonl: Path,
    start_s: float,
    end_s: float,
) -> list[DanmakuItem]:
    """从原始/合并 B 站弹幕 JSONL 提取 [start_s, end_s] 内的真实观众弹幕（转换为片段内相对秒数）。"""
    items: list[DanmakuItem] = []
    for row in load_jsonl(danmaku_jsonl):
        t_s = float(row.get("progress_ms", 0)) / 1000.0
        if start_s <= t_s <= end_s:
            txt = str(row.get("content") or row.get("text") or "").strip()
            if not txt:
                continue
            items.append(
                DanmakuItem(
                    t_sec=t_s - start_s,
                    text=txt,
                    mode=normalize_mode(row.get("mode", 1)),
                    color_rgb=int(row.get("color", 0xFFFFFF) or 0xFFFFFF),
                    source_tag="real_A",
                    weight=int(row.get("weight", 5) or 5),
                    merged_count=max(1, int(row.get("merged_count", 1) or 1)),
                )
            )
    return items


def project_fixed_danmaku_window(
    anchors_jsonl: Path,
    fixed_track_jsonl: Path,
    start_s: float,
    end_s: float,
) -> tuple[list[DanmakuItem], dict]:
    """将 W4/W5b 合并固定弹幕轨按目标视频的 OCR 台词锚点重新投影到 [start_s, end_s]。

    投影语义严格对齐 `crates/dmc-app/src/video_mode.rs`：
    `fire_at_s = anchor.t_start_ms / 1000.0 + dm.offset_ms / 1000.0`。
    """
    anchors = load_jsonl(anchors_jsonl)
    anchor_map: dict[tuple[str, int], list[dict]] = {}
    for a in anchors:
        key = (str(a["story_id"]), int(a["line_index"]))
        anchor_map.setdefault(key, []).append(a)

    # 统计窗口内命中的台词锚点
    window_anchors = [
        a for a in anchors
        if float(a["t_end_ms"]) / 1000.0 >= start_s and float(a["t_start_ms"]) / 1000.0 <= end_s
    ]

    projected: list[DanmakuItem] = []
    fixed_rows = load_jsonl(fixed_track_jsonl)
    for row in fixed_rows:
        key = (str(row["story_id"]), int(row["line_index"]))
        matched = anchor_map.get(key)
        if not matched:
            continue
        # 若同一句台词因回看出现多次，取首次出现锚点
        a = matched[0]
        fire_at_s = (float(a["t_start_ms"]) + float(row.get("offset_ms", 0))) / 1000.0
        if start_s <= fire_at_s <= end_s:
            txt = str(row.get("text") or "").strip()
            if not txt:
                continue
            projected.append(
                DanmakuItem(
                    t_sec=fire_at_s - start_s,
                    text=txt,
                    mode=normalize_mode(row.get("mode", 1)),
                    color_rgb=int(row.get("color", 0xFFFFFF) or 0xFFFFFF),
                    source_tag=f"fixed_B:{row.get('story_id')}#{row.get('line_index')}",
                    weight=int(row.get("weight", 5) or 5),
                    merged_count=max(1, int(row.get("merged_count", 1) or 1)),
                )
            )
    meta = {
        "anchors_in_window": len(window_anchors),
        "line_range": (
            [window_anchors[0]["line_index"], window_anchors[-1]["line_index"]]
            if window_anchors
            else []
        ),
    }
    return projected, meta


def select_danmaku_items_by_heat(
    items: list[DanmakuItem],
    target_count: int,
    *,
    cluster_window_secs: float = 12.0,
    drop_pronunciation: bool = True,
) -> list[DanmakuItem]:
    """按 W9 一致的热度与独立性挑选 `target_count` 条弹幕（替代均匀下采样）。"""
    if target_count <= 0 or not items:
        return []
    recs = [
        {
            "t_sec": it.t_sec,
            "text": it.text,
            "weight": it.weight,
            "merged_count": it.merged_count,
            "_item": it,
        }
        for it in items
    ]
    chosen = select_danmaku_by_heat_and_independence(
        recs,
        target_count,
        time_key="t_sec",
        text_key="text",
        cluster_window_secs=cluster_window_secs,
        drop_pronunciation=drop_pronunciation,
    )
    return [r["_item"] for r in chosen]


def extract_formulaic_actions_from_dmc(
    dmc_bin: Path,
    events_jsonl: Path,
    pack_dir: Path,
    *,
    pools_paths: list[Path] | None = None,
) -> list[dict]:
    """调用真实 Rust `dmc replay --dry-run` 提取完整公式化弹幕动作列表（保留池内所有条）。"""
    cmd = [str(dmc_bin), "replay", str(events_jsonl), "--pack", str(pack_dir)]
    for pp in pools_paths or []:
        cmd += ["--pools", str(pp)]
    cmd.append("--dry-run")
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise RuntimeError(f"dmc replay --dry-run failed ({proc.returncode}):\n{proc.stderr}\n{proc.stdout}")
    return parse_dmc_dry_run_stdout(proc.stdout)


def parse_dmc_dry_run_stdout(stdout_text: str) -> list[dict]:
    actions: list[dict] = []
    cur_event_t = 0.0
    for line in stdout_text.splitlines():
        me = EVENT_RE.match(line)
        if me:
            cur_event_t = float(me.group(1))
            continue
        ma = ACTION_RE.match(line)
        if ma:
            actions.append({
                "event_t": cur_event_t,
                "fire_at": float(ma.group(1)),
                "rule_id": ma.group(2),
                "mode": normalize_mode(ma.group(3)),
                "text": ma.group(4),
            })
    return actions


def slice_formulaic_window(
    actions: list[dict],
    start_s: float,
    end_s: float,
) -> tuple[list[DanmakuItem], list[str]]:
    items: list[DanmakuItem] = []
    rules: list[str] = []
    for act in actions:
        t = float(act["fire_at"])
        if start_s <= t <= end_s:
            items.append(
                DanmakuItem(
                    t_sec=t - start_s,
                    text=act["text"],
                    mode=normalize_mode(act.get("mode", "scroll")),
                    color_rgb=0xFFFFFF,
                    source_tag=f"formulaic_B:{act['rule_id']}",
                )
            )
            if act["rule_id"] not in rules:
                rules.append(act["rule_id"])
    return items, rules


def make_random_control_items(
    source_items: list[DanmakuItem],
    clip_duration_s: float,
    *,
    seed: int,
    margin_start_s: float = 1.5,
    margin_end_s: float = 4.0,
) -> list[DanmakuItem]:
    """生成 C 版下限对照：保持完全相同的弹幕文案、模式与条数，但将时刻均匀打散至片段随机位置。"""
    rng = random.Random(seed)
    lo = min(margin_start_s, max(0.2, clip_duration_s * 0.05))
    hi = max(lo + 1.0, clip_duration_s - margin_end_s)
    out: list[DanmakuItem] = []
    for it in source_items:
        rand_t = round(rng.uniform(lo, hi), 2)
        out.append(
            DanmakuItem(
                t_sec=rand_t,
                text=it.text,
                mode=it.mode,
                color_rgb=it.color_rgb,
                source_tag=f"random_C_from_{it.source_tag}",
            )
        )
    out.sort(key=lambda x: x.t_sec)
    return out


def make_opaque_clip_id(salt: str, tag: str) -> str:
    h = hashlib.sha256(f"{salt}|{tag}".encode("utf-8")).hexdigest()[:8]
    return f"clip_{h}"


def build_pair_assignments(
    segments: list[dict],
    *,
    seed: int = 2026120407,
) -> tuple[list[dict], list[dict]]:
    """打乱片段整体顺序并均衡随机分配左右（A 在左/右严格对半），返回 (blind_pairs, key_pairs)。"""
    rng = random.Random(seed)
    order = list(segments)
    rng.shuffle(order)

    # 严格均衡：一半 A 在左、一半 A 在右
    n = len(order)
    a_on_left_flags = [True] * (n // 2) + [False] * (n - n // 2)
    rng.shuffle(a_on_left_flags)

    blind_pairs: list[dict] = []
    key_pairs: list[dict] = []

    for idx, (seg, a_left) in enumerate(zip(order, a_on_left_flags), start=1):
        pair_id = f"P{idx:02d}"
        alt_ver = seg["alt_version"]  # "B" or "C"
        left_ver = "A" if a_left else alt_ver
        right_ver = alt_ver if a_left else "A"

        left_cid = make_opaque_clip_id(f"{seed}:{pair_id}:L", f"{seg['seg_id']}:{left_ver}")
        right_cid = make_opaque_clip_id(f"{seed}:{pair_id}:R", f"{seg['seg_id']}:{right_ver}")

        blind_pairs.append({
            "pair_id": pair_id,
            "duration_s": round(float(seg["end_s"]) - float(seg["start_s"]), 2),
            "left_clip_id": left_cid,
            "left_file": f"{left_cid}.mp4",
            "right_clip_id": right_cid,
            "right_file": f"{right_cid}.mp4",
        })
        key_pairs.append({
            "pair_id": pair_id,
            "seg_id": seg["seg_id"],
            "group": seg["group"],
            "label": seg["label"],
            "source_bvid": seg["source_bvid"],
            "clip_range_s": [seg["start_s"], seg["end_s"]],
            "duration_s": round(float(seg["end_s"]) - float(seg["start_s"]), 2),
            "left_clip_id": left_cid,
            "left_file": f"{left_cid}.mp4",
            "left_version": left_ver,
            "left_dm_count": seg["counts"][left_ver],
            "right_clip_id": right_cid,
            "right_file": f"{right_cid}.mp4",
            "right_version": right_ver,
            "right_dm_count": seg["counts"][right_ver],
            "extra": seg.get("extra", {}),
        })

    return blind_pairs, key_pairs


def burn_clip_with_ass(
    *,
    ffmpeg: str,
    video_path: Path,
    audio_path: Path | None,
    ass_path: Path,
    out_mp4: Path,
    start_s: float,
    duration_s: float,
    width: int = 1280,
    height: int = 720,
    fps: int = 24,
    crf: int = 23,
    mute_audio: bool = False,
) -> None:
    """用 ffmpeg 将指定区间的原视频＋音频与统一 ASS 弹幕烧录为 720p H.264 MP4。

    通过在 ass_path.parent 目录下以纯文件名调用 `ass=<name>`，完全规避 Windows 盘符冒号转义问题。
    """
    out_mp4.parent.mkdir(parents=True, exist_ok=True)
    vf = (
        f"scale={width}:{height}:force_original_aspect_ratio=decrease,"
        f"pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black,"
        f"ass={ass_path.name}"
    )
    cmd = [
        ffmpeg,
        "-hide_banner",
        "-loglevel",
        "warning",
        "-y",
        "-ss",
        f"{start_s:.3f}",
        "-t",
        f"{duration_s:.3f}",
        "-i",
        str(video_path.resolve()),
    ]
    has_audio = (not mute_audio) and audio_path is not None and audio_path.exists()
    if has_audio:
        cmd += [
            "-ss",
            f"{start_s:.3f}",
            "-t",
            f"{duration_s:.3f}",
            "-i",
            str(audio_path.resolve()),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
        ]
    else:
        cmd += ["-map", "0:v:0", "-an"]

    cmd += [
        "-vf",
        vf,
        "-r",
        str(fps),
        "-c:v",
        "libx264",
        "-preset",
        "fast",
        "-crf",
        str(crf),
        "-pix_fmt",
        "yuv420p",
    ]
    if has_audio:
        cmd += ["-c:a", "aac", "-b:a", "128k", "-shortest"]
    cmd += ["-movflags", "+faststart", str(out_mp4.resolve())]

    proc = subprocess.run(
        cmd,
        cwd=str(ass_path.parent.resolve()),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise RuntimeError(f"ffmpeg burn failed for {out_mp4.name}:\n{proc.stderr}")


def build_from_plan(plan_path: Path, out_dir: Path, *, ffmpeg: str, skip_burn: bool = False, workers: int = 1) -> dict:
    """按 JSON 规划文件执行全量 ASS 渲染、匿名打乱、答案表落盘与 MP4 烧录。"""
    plan = json.loads(plan_path.read_text(encoding="utf-8"))
    seed = int(plan.get("seed", 2026120407))
    cfg = RenderConfig(**(plan.get("render_config") or {}))

    dmc_bin = Path(plan["dmc_bin"]) if plan.get("dmc_bin") else None
    formulaic_pack = Path(plan["formulaic_pack"]) if plan.get("formulaic_pack") else None

    # 缓存每个战斗视频的 dmc replay --dry-run 动作
    formulaic_cache: dict[str, list[dict]] = {}

    prepared_segments: list[dict] = []
    segment_tracks: dict[str, dict[str, list[DanmakuItem]]] = {}

    for idx, seg in enumerate(plan["segments"]):
        seg_id = seg["seg_id"]
        group = seg["group"]
        start_s = float(seg["start_s"])
        end_s = float(seg["end_s"])
        dur_s = end_s - start_s

        a_items = load_real_danmaku_window(Path(seg["danmaku_jsonl"]), start_s, end_s)
        extra: dict = {}

        if group == "story_fixed":
            b_items, proj_meta = project_fixed_danmaku_window(
                Path(seg["anchors_jsonl"]),
                Path(seg["fixed_track_jsonl"]),
                start_s,
                end_s,
            )
            alt_ver = "B"
            tracks = {"A": a_items, "B": b_items}
            extra["projection"] = proj_meta
        elif group in ("formulaic_battle", "formulaic_control_c"):
            if seg.get("actions_json"):
                act_path = Path(seg["actions_json"])
                act_key = str(act_path)
                if act_key not in formulaic_cache:
                    formulaic_cache[act_key] = json.loads(act_path.read_text(encoding="utf-8"))
                b_items, rules_fired = slice_formulaic_window(formulaic_cache[act_key], start_s, end_s)
            else:
                ev_path = Path(seg["events_jsonl"])
                ev_key = str(ev_path)
                if ev_key not in formulaic_cache:
                    assert dmc_bin is not None and formulaic_pack is not None
                    formulaic_cache[ev_key] = extract_formulaic_actions_from_dmc(dmc_bin, ev_path, formulaic_pack)
                b_items, rules_fired = slice_formulaic_window(formulaic_cache[ev_key], start_s, end_s)
            extra["rules_fired"] = rules_fired
            if group == "formulaic_battle":
                alt_ver = "B"
                tracks = {"A": a_items, "B": b_items}
            else:
                alt_ver = "C"
                c_items = make_random_control_items(b_items, dur_s, seed=seed + 1000 + idx)
                tracks = {"A": a_items, "C": c_items}
                extra["c_original_b_times"] = [round(x.t_sec, 2) for x in b_items]
                extra["c_randomized_times"] = [round(x.t_sec, 2) for x in c_items]
        else:
            raise ValueError(f"unknown group: {group}")

        extra["sample_texts"] = {
            ver: [{"t": round(x.t_sec, 1), "text": x.text} for x in lst[:12]]
            for ver, lst in tracks.items()
        }

        prepared_segments.append({
            **seg,
            "alt_version": alt_ver,
            "counts": {ver: len(lst) for ver, lst in tracks.items()},
            "extra": extra,
        })
        segment_tracks[seg_id] = tracks

    blind_pairs, key_pairs = build_pair_assignments(prepared_segments, seed=seed)

    ass_dir = out_dir / "ass"
    vid_dir = out_dir / "videos"
    ass_dir.mkdir(parents=True, exist_ok=True)
    vid_dir.mkdir(parents=True, exist_ok=True)

    seg_by_id = {s["seg_id"]: s for s in prepared_segments}

    burn_jobs: list[dict] = []
    for kp in key_pairs:
        seg = seg_by_id[kp["seg_id"]]
        start_s = float(seg["start_s"])
        dur_s = float(seg["end_s"]) - start_s
        video_path = Path(seg["video_path"])
        audio_path = Path(seg["audio_path"]) if seg.get("audio_path") else None
        mute_audio = bool(seg.get("mute_audio", False))

        render_stats = {}
        for side in ("left", "right"):
            ver = kp[f"{side}_version"]
            cid = kp[f"{side}_clip_id"]
            items = segment_tracks[seg["seg_id"]][ver]
            ass_path = ass_dir / f"{cid}.ass"
            st = write_ass_file(ass_path, items, dur_s, cfg)
            render_stats[ver] = st
            kp[f"{side}_placed_count"] = st["placed_count"]

            if not skip_burn:
                out_mp4 = vid_dir / f"{cid}.mp4"
                burn_jobs.append({
                    "pair_id": kp["pair_id"],
                    "side": side,
                    "out_mp4": out_mp4,
                    "st": st,
                    "video_path": video_path,
                    "audio_path": audio_path,
                    "ass_path": ass_path,
                    "start_s": start_s,
                    "dur_s": dur_s,
                    "mute_audio": mute_audio,
                })
        kp["render_stats"] = render_stats

    if burn_jobs:
        def _do_burn(job: dict) -> str:
            st = job["st"]
            print(
                f"[burn] {job['pair_id']} {job['side']} -> {job['out_mp4'].name} "
                f"(dm_in={st['input_count']}, placed={st['placed_count']}, dur={job['dur_s']:.1f}s)",
                flush=True,
            )
            burn_clip_with_ass(
                ffmpeg=ffmpeg,
                video_path=job["video_path"],
                audio_path=job["audio_path"],
                ass_path=job["ass_path"],
                out_mp4=job["out_mp4"],
                start_s=job["start_s"],
                duration_s=job["dur_s"],
                width=cfg.width,
                height=cfg.height,
                mute_audio=job["mute_audio"],
            )
            return job["out_mp4"].name

        if workers > 1:
            with ThreadPoolExecutor(max_workers=workers) as pool:
                futs = [pool.submit(_do_burn, j) for j in burn_jobs]
                for fut in as_completed(futs):
                    fut.result()
        else:
            for j in burn_jobs:
                _do_burn(j)

    blind_manifest = {
        "version": "w7a-blindtest-v1",
        "render_config": {
            "width": cfg.width,
            "height": cfg.height,
            "font_name": cfg.font_name,
            "font_size": cfg.font_size,
            "scroll_speed_px_s": cfg.scroll_speed_px_s,
            "preserve_color": cfg.preserve_color,
        },
        "pairs": blind_pairs,
    }
    answer_key = {
        "version": "w7a-blindtest-v1",
        "seed": seed,
        "pairs": key_pairs,
    }

    (out_dir / "blind_manifest.json").write_text(json.dumps(blind_manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    (out_dir / "answer_key.json").write_text(json.dumps(answer_key, ensure_ascii=False, indent=2), encoding="utf-8")
    return {"pairs": len(blind_pairs), "out_dir": str(out_dir)}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="按盲测规划文件生成 ASS、匿名清单、答案表与烧录 MP4")
    ap.add_argument("--plan", type=Path, required=True)
    ap.add_argument("--out-dir", type=Path, required=True)
    ap.add_argument("--ffmpeg", default="ffmpeg")
    ap.add_argument("--skip-burn", action="store_true", help="只生成 ASS、清单与答案表（用于快速干跑/单测）")
    ap.add_argument("--workers", type=int, default=1, help="并行 ffmpeg 烧录线程数")
    args = ap.parse_args(argv)

    res = build_from_plan(args.plan, args.out_dir, ffmpeg=args.ffmpeg, skip_burn=args.skip_burn, workers=args.workers)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
