#!/usr/bin/env python3
"""留出视频自检：将未参与归纳的视频 OCR 时间线喂给真实 Rust `dmc replay --dry-run`，
统计规则触发时刻与真实弹幕峰值的吻合度（峰值命中率、触发精准率/误报率、时间偏差）。
"""
from __future__ import annotations

import argparse
import json
import math
import re
import statistics
import subprocess
import sys
from collections import Counter
from pathlib import Path

from tools.formulaic.peaks import is_meta_noise, load_danmaku_jsonl

EVENT_LINE_RE = re.compile(r"^\[\s*t=\s*([0-9.]+)s\]\s+EVENT\s+(\S+)\s+->\s+(\d+)\s+action")
ACTION_LINE_RE = re.compile(r"^\s+\+@\s*([0-9.]+)s\s+\[([^\]]+)\]\s+DANMAKU\(([^)]+)\)\s+\"(.*)\"$")


def run_dmc_dry_run(dmc_bin: Path, script_path: Path, pack_dir: Path) -> list[dict]:
    """调用真实 dmc.exe replay --dry-run，解析每次规则触发（同一事件同一规则的多条池弹幕合并为 1 次触发）。"""
    proc = subprocess.run(
        [str(dmc_bin), "replay", str(script_path), "--pack", str(pack_dir), "--dry-run"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise RuntimeError(f"dmc replay --dry-run failed ({proc.returncode}):\n{proc.stderr}\n{proc.stdout}")

    triggers: list[dict] = []
    cur_event_t: float | None = None
    cur_event_tag: str = ""
    seen_in_event: set[str] = set()

    for line in proc.stdout.splitlines():
        m_ev = EVENT_LINE_RE.match(line)
        if m_ev:
            cur_event_t = float(m_ev.group(1))
            cur_event_tag = m_ev.group(2)
            seen_in_event = set()
            continue
        m_act = ACTION_LINE_RE.match(line)
        if m_act and cur_event_t is not None:
            fire_at = float(m_act.group(1))
            rule_id = m_act.group(2)
            text = m_act.group(4)
            if rule_id in seen_in_event:
                continue
            seen_in_event.add(rule_id)
            triggers.append({
                "t_trigger": round(cur_event_t, 3),
                "fire_at": round(fire_at, 3),
                "event": cur_event_tag,
                "rule_id": rule_id,
                "sample_text": text,
            })
    return triggers


def compute_density_per_sec(danmaku_path: Path | None, duration_s: int, window_s: int = 6, owner: str | None = None) -> tuple[list[int], float]:
    if not danmaku_path or not danmaku_path.exists():
        return [], 0.0
    items = load_danmaku_jsonl(danmaku_path)
    per_sec = [0] * (duration_s + 1)
    for it in items:
        txt = str(it.get("content") or "").strip()
        if not txt or is_meta_noise(txt, owner_name=owner):
            continue
        sec = min(duration_s, max(0, int(float(it.get("progress_ms") or 0) / 1000.0)))
        per_sec[sec] += 1

    half_w = max(1, window_s // 2)
    win = [0] * (duration_s + 1)
    for s in range(duration_s + 1):
        lo = max(0, s - half_w)
        hi = min(duration_s, s + (window_s - half_w - 1))
        win[s] = sum(per_sec[lo : hi + 1])
    sorted_w = sorted(win)
    median = float(sorted_w[len(sorted_w) // 2]) if sorted_w else 0.0
    return win, median


def score_triggers_against_peaks(
    triggers: list[dict],
    peaks_data: dict,
    *,
    tol_before_s: float = 10.0,
    tol_after_s: float = 5.0,
    density_win: list[int] | None = None,
    density_median: float = 0.0,
) -> dict:
    """将规则触发时刻与真实弹幕爆点做对齐评分。

    说明：观众看到画面事件后需要约 1~8 秒反应与打字发送，因此定义合法命中窗口：
    `t_trigger in [t_peak - tol_before_s, t_peak + tol_after_s]`
    （即触发可领先爆点最多 tol_before_s 秒，或滞后最多 tol_after_s 秒）。
    """
    peaks = peaks_data.get("peaks") or []
    matched_peaks: list[dict] = []
    missed_peaks: list[dict] = []

    trigger_matched_flags = [False] * len(triggers)
    matched_offsets: list[float] = []  # t_peak - t_trigger (正值表示规则领先弹幕峰值，符合观众反应延迟)

    for p in peaks:
        tp = float(p["t_peak_s"])
        lo = tp - tol_before_s
        hi = tp + tol_after_s
        hitting = []
        for idx, tr in enumerate(triggers):
            tt = float(tr["t_trigger"])
            if lo <= tt <= hi:
                trigger_matched_flags[idx] = True
                hitting.append((abs(tp - tt), tp - tt, tr))
        if hitting:
            hitting.sort(key=lambda x: x[0])
            best_abs, best_signed, best_tr = hitting[0]
            matched_offsets.append(best_signed)
            matched_peaks.append({
                "peak_id": p["peak_id"],
                "t_peak_s": tp,
                "danmaku_count": p["danmaku_count"],
                "top_cluster": p["clusters"][0]["label"] if p.get("clusters") else "",
                "matched_rule": best_tr["rule_id"],
                "t_trigger": best_tr["t_trigger"],
                "dt_peak_minus_trigger": round(best_signed, 2),
                "sample_text": best_tr["sample_text"],
            })
        else:
            missed_peaks.append({
                "peak_id": p["peak_id"],
                "t_peak_s": tp,
                "danmaku_count": p["danmaku_count"],
                "top_cluster": p["clusters"][0]["label"] if p.get("clusters") else "",
                "top_samples": (p["clusters"][0]["samples"][:4] if p.get("clusters") else []),
            })

    # 计算每个未命中严格爆点的触发是否仍落在「高于基线的活跃弹幕段」
    active_triggers = 0
    unmatched_triggers = []
    for idx, tr in enumerate(triggers):
        is_hit = trigger_matched_flags[idx]
        t_int = int(round(float(tr["t_trigger"])))
        local_dens = 0
        if density_win:
            lo_s = max(0, t_int - 2)
            hi_s = min(len(density_win) - 1, t_int + 6)
            local_dens = max(density_win[lo_s : hi_s + 1]) if lo_s <= hi_s else 0
        is_active = is_hit or (density_win is not None and len(density_win) > 0 and local_dens >= max(density_median * 1.25, density_median + 2))
        if is_active:
            active_triggers += 1
        if not is_hit:
            unmatched_triggers.append({
                **tr,
                "local_peak_density": local_dens,
                "above_baseline": is_active,
            })

    n_peaks = len(peaks)
    n_trig = len(triggers)
    n_peak_hit = len(matched_peaks)
    n_trig_hit = sum(1 for f in trigger_matched_flags if f)

    peak_recall = (n_peak_hit / n_peaks) if n_peaks > 0 else 0.0
    trig_precision = (n_trig_hit / n_trig) if n_trig > 0 else 0.0
    false_positive_rate = 1.0 - trig_precision if n_trig > 0 else 0.0
    active_rate = (active_triggers / n_trig) if n_trig > 0 else 0.0

    abs_offsets = [abs(x) for x in matched_offsets]
    rule_counts = Counter(tr["rule_id"] for tr in triggers)

    return {
        "bvid": peaks_data.get("bvid"),
        "title": peaks_data.get("title"),
        "tolerance_window_s": [-tol_before_s, tol_after_s],
        "total_peaks": n_peaks,
        "matched_peaks_count": n_peak_hit,
        "peak_recall": round(peak_recall, 4),
        "total_triggers": n_trig,
        "matched_triggers_count": n_trig_hit,
        "trigger_precision": round(trig_precision, 4),
        "false_positive_rate": round(false_positive_rate, 4),
        "active_density_alignment_rate": round(active_rate, 4),
        "timing_offset_s": {
            "count": len(matched_offsets),
            "mean_signed": round(statistics.mean(matched_offsets), 2) if matched_offsets else None,
            "median_signed": round(statistics.median(matched_offsets), 2) if matched_offsets else None,
            "mean_abs": round(statistics.mean(abs_offsets), 2) if abs_offsets else None,
            "median_abs": round(statistics.median(abs_offsets), 2) if abs_offsets else None,
        },
        "rule_fire_counts": dict(rule_counts.most_common()),
        "matched_peaks": matched_peaks,
        "missed_peaks": missed_peaks,
        "unmatched_triggers": unmatched_triggers,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="用留出视频的 OCR 时间线自检公式化规则包")
    ap.add_argument("--dmc", type=Path, required=True, help="dmc.exe 路径")
    ap.add_argument("--pack", type=Path, required=True, help="规则包目录（含 manifest.json）")
    ap.add_argument("--events", type=Path, required=True, help="留出视频的 OCR 事件 JSONL")
    ap.add_argument("--peaks", type=Path, required=True, help="留出视频的真实弹幕峰值 JSON")
    ap.add_argument("--danmaku", type=Path, help="可选：留出视频原始弹幕 JSONL（用于基线密度对照）")
    ap.add_argument("--tol-before", type=float, default=10.0, help="允许规则早于峰值多少秒命中（含打字反应延迟）")
    ap.add_argument("--tol-after", type=float, default=5.0, help="允许规则晚于峰值多少秒命中")
    ap.add_argument("-o", "--output", type=Path, required=True)
    args = ap.parse_args(argv)

    peaks_data = json.loads(args.peaks.read_text(encoding="utf-8"))
    triggers = run_dmc_dry_run(args.dmc, args.events, args.pack)
    dens_win, dens_med = compute_density_per_sec(
        args.danmaku,
        duration_s=int(peaks_data.get("duration_s") or 600),
        window_s=int(peaks_data.get("window_s") or 6),
        owner=peaks_data.get("owner"),
    )
    report = score_triggers_against_peaks(
        triggers,
        peaks_data,
        tol_before_s=args.tol_before,
        tol_after_s=args.tol_after,
        density_win=dens_win if dens_win else None,
        density_median=dens_med,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(
        f"[{report['bvid']}] peaks={report['matched_peaks_count']}/{report['total_peaks']} "
        f"(recall={report['peak_recall']*100:.1f}%) | "
        f"triggers={report['matched_triggers_count']}/{report['total_triggers']} "
        f"(prec={report['trigger_precision']*100:.1f}%, fpr={report['false_positive_rate']*100:.1f}%, "
        f"active={report['active_density_alignment_rate']*100:.1f}%) | "
        f"median_dt={report['timing_offset_s']['median_signed']}s"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
