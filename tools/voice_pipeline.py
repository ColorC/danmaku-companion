#!/usr/bin/env python3
"""W5b 台词配音离线流水线：BS-RoFormer 人声分离 + FunASR VAD/ASR (+ 可选 CTC 强制对齐) + 逐句切分与波形质量核验。

遵循 docs/decisions.md 第 6 条选型：
- 人声分离：python-audio-separator (BS-RoFormer: model_bs_roformer_ep_317_sdr_12.9755.ckpt)
- 语音端点检测与文本核验：FunASR (fsmn-vad + SenseVoiceSmall / paraformer-zh)
- 可选强制对齐：ctc-forced-aligner（当视觉锚点跨 VAD 边界时用于字符级精切，未装时自动回落 VAD + 能量谷值精切）

子命令：
  separate  从源视频/音频提取 WAV 并用 BS-RoFormer 分离纯人声与伴奏轨
  slice     结合 W4 视觉台词锚点 (.anchors.jsonl) + FunASR VAD 逐句切分纯人声为 .ogg，产出 voice.jsonl
  audit     抽样 N 句（默认 20）跑 FunASR ASR 核对 + 边缘削波/BGM 抑制度计算 + 波形图拼版
"""
from __future__ import annotations

import argparse
import difflib
import json
import math
import os
import random
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import numpy as np


def find_ffmpeg(explicit: str | None = None) -> str:
    if explicit:
        return explicit
    w = shutil.which("ffmpeg")
    if w:
        return w
    for c in (
        r"C:\ffmpeg\bin\ffmpeg.exe",
    ):
        if Path(c).exists():
            return c
    raise FileNotFoundError("ffmpeg not found; pass --ffmpeg")


def normalize_zh(text: str) -> str:
    """仅保留中文/英文字母/数字以便计算 ASR 与剧本台词字符相似度。"""
    s = re.sub(r"<\|[^|]+\|>", "", text or "")
    s = re.sub(r"[^\u4e00-\u9fffA-Za-z0-9]+", "", s)
    return s.lower()


def char_similarity(a: str, b: str) -> float:
    na, nb = normalize_zh(a), normalize_zh(b)
    if not na and not nb:
        return 1.0
    if not na or not nb:
        return 0.0
    return round(difflib.SequenceMatcher(None, na, nb).ratio(), 4)


def rms_db(samples: np.ndarray, eps: float = 1e-7) -> float:
    if samples.size == 0:
        return -120.0
    r = float(np.sqrt(np.mean(np.square(samples, dtype=np.float64))))
    return round(20.0 * math.log10(max(r, eps)), 2)


def peak_db(samples: np.ndarray, eps: float = 1e-7) -> float:
    if samples.size == 0:
        return -120.0
    p = float(np.max(np.abs(samples)))
    return round(20.0 * math.log10(max(p, eps)), 2)


def frame_rms_envelope(mono: np.ndarray, sr: int, hop_ms: int = 10, win_ms: int = 25) -> tuple[np.ndarray, int]:
    hop = max(1, int(sr * hop_ms / 1000))
    win = max(hop, int(sr * win_ms / 1000))
    n = mono.shape[0]
    if n < win:
        return np.array([float(np.sqrt(np.mean(mono.astype(np.float64) ** 2)))], dtype=np.float32), hop
    cs = np.concatenate([[0.0], np.cumsum(mono.astype(np.float64) ** 2)])
    starts = np.arange(0, n - win + 1, hop)
    means = (cs[starts + win] - cs[starts]) / float(win)
    return np.sqrt(np.maximum(means, 0.0)).astype(np.float32), hop


def find_min_energy_cut_ms(
    mono: np.ndarray,
    sr: int,
    center_ms: int,
    search_half_ms: int = 350,
) -> int:
    """在 center_ms ± search_half_ms 范围内寻找短时能量谷值，避免在字音正中下刀。"""
    n_ms = int(len(mono) * 1000 / sr)
    lo_ms = max(0, center_ms - search_half_ms)
    hi_ms = min(n_ms, center_ms + search_half_ms)
    if hi_ms - lo_ms < 40:
        return max(0, min(n_ms, center_ms))
    seg = mono[int(lo_ms * sr / 1000) : int(hi_ms * sr / 1000)]
    env, hop = frame_rms_envelope(seg, sr, hop_ms=10, win_ms=30)
    if env.size == 0:
        return center_ms
    # 轻微偏向靠近 center_ms 的静音谷，避免漂移到远处
    rel_idx = np.arange(env.size, dtype=np.float32)
    center_idx = (center_ms - lo_ms) / 10.0
    penalty = 0.002 * np.abs(rel_idx - center_idx) / max(1.0, search_half_ms / 10.0)
    best_i = int(np.argmin(env + penalty))
    return lo_ms + int(round(best_i * hop * 1000.0 / sr))


def tighten_speech_bounds(
    mono: np.ndarray,
    sr: int,
    win_start_ms: int,
    win_end_ms: int,
    vad_segments: list[tuple[int, int]],
    *,
    lead_pad_ms: int = 55,
    tail_pad_ms: int = 95,
    min_active_ms: int = 160,
    silence_rms_thresh: float = 0.012,
    min_peak_db: float = -34.0,
) -> tuple[int, int, str] | None:
    """在视觉窗口 [win_start_ms, win_end_ms] 内结合 FunASR VAD + RMS 包络精确定位台词语音区间。"""
    total_ms = int(len(mono) * 1000 / sr)
    ws = max(0, min(total_ms, win_start_ms))
    we = max(ws, min(total_ms, win_end_ms))
    if we - ws < min_active_ms:
        return None

    # 1. 收集与该视觉窗重叠的 VAD 语音岛（并裁剪到安全窗口内）
    overlaps: list[tuple[int, int]] = []
    for vs, ve in vad_segments:
        if ve <= ws or vs >= we:
            continue
        cs = max(ws, vs)
        ce = min(we, ve)
        # 忽略边界残留极短碎片（< 110ms 且紧贴窗首尾）
        if ce - cs < 110 and (cs <= ws + 40 or ce >= we - 40):
            continue
        overlaps.append((cs, ce))

    method = "vad+rms"
    if overlaps:
        cand_s = overlaps[0][0]
        cand_e = overlaps[-1][1]
    else:
        # VAD 未命中时，在窗口内做短时 RMS 阈值兜底（适配极短叹词如「嗯」「好」）
        method = "rms_fallback"
        seg = mono[int(ws * sr / 1000) : int(we * sr / 1000)]
        env, hop = frame_rms_envelope(seg, sr, hop_ms=10, win_ms=25)
        active = np.where(env >= silence_rms_thresh)[0]
        if active.size == 0:
            return None
        cand_s = ws + int(round(int(active[0]) * hop * 1000.0 / sr))
        cand_e = ws + int(round((int(active[-1]) + 2) * hop * 1000.0 / sr))

    # 2. 用精细 RMS 包络收紧首尾静音，再加保护缓冲
    seg_s = max(ws, cand_s - 60)
    seg_e = min(we, cand_e + 60)
    seg = mono[int(seg_s * sr / 1000) : int(seg_e * sr / 1000)]
    if seg.size == 0 or peak_db(seg) < min_peak_db:
        return None

    env, hop = frame_rms_envelope(seg, sr, hop_ms=10, win_ms=25)
    local_peak = float(np.max(env)) if env.size else 0.0
    dyn_thresh = max(silence_rms_thresh, local_peak * 0.06)
    active = np.where(env >= dyn_thresh)[0]
    if active.size == 0:
        return None

    tight_s = seg_s + int(round(int(active[0]) * hop * 1000.0 / sr))
    tight_e = seg_s + int(round((int(active[-1]) + 2) * hop * 1000.0 / sr))
    if tight_e - tight_s < min_active_ms:
        return None

    final_s = max(ws, tight_s - lead_pad_ms)
    final_e = min(we, tight_e + tail_pad_ms)
    clip = mono[int(final_s * sr / 1000) : int(final_e * sr / 1000)]
    if clip.size == 0 or rms_db(clip) < -44.0 or peak_db(clip) < min_peak_db:
        return None
    return final_s, final_e, method


def normalize_and_fade(
    samples: np.ndarray,
    sr: int,
    *,
    target_rms_db: float = -18.0,
    peak_limit_db: float = -1.0,
    fade_in_ms: float = 15.0,
    fade_out_ms: float = 25.0,
) -> np.ndarray:
    """温和响度归一化 + 峰值限幅 + 首尾余弦淡入淡出，消除切点爆音。"""
    x = samples.astype(np.float32, copy=True)
    if x.size == 0:
        return x
    cur_rms = float(np.sqrt(np.mean(x.astype(np.float64) ** 2)))
    if cur_rms > 1e-6:
        target_rms = 10.0 ** (target_rms_db / 20.0)
        gain = min(target_rms / cur_rms, 10.0 ** (12.0 / 20.0))  # 最多增益 +12dB，防止放大底噪
        x *= gain
    peak = float(np.max(np.abs(x)))
    peak_limit = 10.0 ** (peak_limit_db / 20.0)
    if peak > peak_limit:
        x *= peak_limit / peak

    fi = min(int(sr * fade_in_ms / 1000.0), x.size // 3)
    fo = min(int(sr * fade_out_ms / 1000.0), x.size // 3)
    if fi > 1:
        ramp = 0.5 * (1.0 - np.cos(np.linspace(0.0, math.pi, fi, dtype=np.float32)))
        x[:fi] *= ramp
    if fo > 1:
        ramp = 0.5 * (1.0 + np.cos(np.linspace(0.0, math.pi, fo, dtype=np.float32)))
        x[-fo:] *= ramp
    return np.clip(x, -1.0, 1.0)


def cmd_separate(args: argparse.Namespace) -> int:
    import soundfile as sf
    from audio_separator.separator import Separator

    t0 = time.time()
    ffmpeg = find_ffmpeg(args.ffmpeg)
    out_dir: Path = args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    model_dir = args.model_dir or (out_dir / "_models")
    model_dir.mkdir(parents=True, exist_ok=True)

    raw_wav = out_dir / "raw_audio.wav"
    if not raw_wav.exists() or args.force:
        print(f"[voice] extracting 44.1kHz stereo WAV -> {raw_wav}", flush=True)
        subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
                "-i", str(args.input),
                "-vn", "-ac", "2", "-ar", "44100", "-c:a", "pcm_s16le",
                str(raw_wav),
            ],
            check=True,
        )

    vocals_dst = out_dir / "vocals.wav"
    inst_dst = out_dir / "instrumental.wav"
    if vocals_dst.exists() and inst_dst.exists() and not args.force:
        print(f"[voice] reusing existing {vocals_dst}", flush=True)
    else:
        print(f"[voice] running audio-separator ({args.model}) -> {out_dir}", flush=True)
        sep = Separator(
            output_dir=str(out_dir),
            output_format="WAV",
            model_file_dir=str(model_dir),
            normalization_threshold=0.95,
            mdxc_params={"segment_size": 256, "override_model_segment_size": False, "batch_size": args.batch_size, "overlap": args.overlap, "pitch_shift": 0},
        )
        sep.load_model(model_filename=args.model)
        out_files = sep.separate(str(raw_wav))
        print(f"[voice] separator outputs: {out_files}", flush=True)
        for f in out_files:
            p = Path(f) if Path(f).is_absolute() else (out_dir / f)
            low = p.name.lower()
            if "vocal" in low:
                shutil.move(str(p), str(vocals_dst))
            elif "instrument" in low or "no_vocal" in low:
                shutil.move(str(p), str(inst_dst))

    # Compute overall stem RMS statistics
    raw_data, sr = sf.read(str(raw_wav), dtype="float32")
    voc_data, _ = sf.read(str(vocals_dst), dtype="float32")
    inst_data, _ = sf.read(str(inst_dst), dtype="float32") if inst_dst.exists() else (np.zeros_like(voc_data), sr)

    raw_m = raw_data.mean(axis=1) if raw_data.ndim > 1 else raw_data
    voc_m = voc_data.mean(axis=1) if voc_data.ndim > 1 else voc_data
    inst_m = inst_data.mean(axis=1) if inst_data.ndim > 1 else inst_data

    # Non-speech floor suppression: frames where vocal env < -42dBFS (0.008)
    v_env, _ = frame_rms_envelope(voc_m, sr, hop_ms=50, win_ms=100)
    r_env, _ = frame_rms_envelope(raw_m, sr, hop_ms=50, win_ms=100)
    n_min = min(v_env.size, r_env.size)
    v_env, r_env = v_env[:n_min], r_env[:n_min]
    quiet_mask = (v_env < 0.008) & (r_env > 0.015)
    speech_mask = v_env >= 0.03
    bgm_suppression_db = 0.0
    if np.any(quiet_mask):
        raw_bgm_db = 20.0 * math.log10(max(float(np.median(r_env[quiet_mask])), 1e-7))
        voc_floor_db = 20.0 * math.log10(max(float(np.median(v_env[quiet_mask])), 1e-7))
        bgm_suppression_db = round(raw_bgm_db - voc_floor_db, 2)

    stats = {
        "input": str(args.input),
        "model": args.model,
        "sample_rate": sr,
        "duration_s": round(len(voc_m) / float(sr), 2),
        "vocals_path": str(vocals_dst),
        "instrumental_path": str(inst_dst) if inst_dst.exists() else None,
        "raw_rms_db": rms_db(raw_m),
        "vocals_rms_db": rms_db(voc_m),
        "instrumental_rms_db": rms_db(inst_m),
        "quiet_bgm_frames": int(np.sum(quiet_mask)),
        "speech_frames": int(np.sum(speech_mask)),
        "bgm_floor_suppression_db": bgm_suppression_db,
        "elapsed_s": round(time.time() - t0, 2),
    }
    (out_dir / "separation_stats.json").write_text(
        json.dumps(stats, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(stats, ensure_ascii=False, indent=2))
    return 0


def run_funasr_vad(vocals_wav: Path) -> list[tuple[int, int]]:
    from funasr import AutoModel

    print("[voice] loading FunASR fsmn-vad...", flush=True)
    vad = AutoModel(
        model="fsmn-vad",
        model_revision="v2.0.4",
        disable_update=True,
    )
    res = vad.generate(input=str(vocals_wav), max_single_segment_time=30000)
    segs: list[tuple[int, int]] = []
    if res and isinstance(res, list) and "value" in res[0]:
        for pair in res[0]["value"]:
            if len(pair) >= 2:
                segs.append((int(pair[0]), int(pair[1])))
    segs.sort()
    print(f"[voice] FunASR VAD detected {len(segs)} speech segments", flush=True)
    return segs


def encode_ogg_from_pcm(
    ffmpeg: str,
    samples: np.ndarray,
    sr: int,
    out_ogg: Path,
    quality: float = 4.0,
) -> None:
    out_ogg.parent.mkdir(parents=True, exist_ok=True)
    pcm16 = (np.clip(samples, -1.0, 1.0) * 32767.0).astype("<i2").tobytes()
    cmd = [
        ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
        "-f", "s16le", "-ar", str(sr), "-ac", "1", "-i", "pipe:0",
        "-c:a", "libvorbis", "-q:a", str(quality),
        str(out_ogg),
    ]
    subprocess.run(cmd, input=pcm16, check=True)


def cmd_slice(args: argparse.Namespace) -> int:
    import soundfile as sf

    t0 = time.time()
    ffmpeg = find_ffmpeg(args.ffmpeg)
    voc_data, sr = sf.read(str(args.vocals), dtype="float32")
    mono = voc_data.mean(axis=1) if voc_data.ndim > 1 else voc_data
    total_ms = int(len(mono) * 1000 / sr)

    anchors: list[dict[str, Any]] = []
    with args.anchors.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            anchors.append(json.loads(line))
    anchors.sort(key=lambda a: (int(a["t_start_ms"]), int(a["line_index"])))

    vad_cache = args.out_dir / "vad_segments.json"
    if args.vad_json and args.vad_json.exists():
        vad_segments = [tuple(x) for x in json.loads(args.vad_json.read_text(encoding="utf-8"))]
    elif vad_cache.exists() and not args.force_vad:
        vad_segments = [tuple(x) for x in json.loads(vad_cache.read_text(encoding="utf-8"))]
    else:
        vad_segments = run_funasr_vad(args.vocals)
        args.out_dir.mkdir(parents=True, exist_ok=True)
        vad_cache.write_text(json.dumps(vad_segments), encoding="utf-8")

    # Pre-compute safe split boundaries between consecutive anchors using energy valleys
    # Cap lookahead/lookback around each visual anchor so unanchored black-screen subtitle gaps
    # cannot be absorbed into an adjacent dialogue clip.
    n = len(anchors)
    boundaries: list[int] = [0] * (n + 1)
    boundaries[0] = max(0, int(anchors[0]["t_start_ms"]) - 400) if n else 0
    for i in range(n - 1):
        cur_end = int(anchors[i]["t_end_ms"])
        nxt_start = int(anchors[i + 1]["t_start_ms"])
        if nxt_start >= cur_end:
            gap = nxt_start - cur_end
            mid = cur_end + min(gap // 2, 700)
        else:
            mid = nxt_start
        boundaries[i + 1] = find_min_energy_cut_ms(mono, sr, mid, search_half_ms=260)
    if n:
        boundaries[n] = min(total_ms, int(anchors[-1]["t_end_ms"]) + 800)

    out_dir: Path = args.out_dir
    assets_sub = Path("assets") / "voice"
    (out_dir / assets_sub).mkdir(parents=True, exist_ok=True)

    voice_entries: list[dict[str, Any]] = []
    slice_meta: list[dict[str, Any]] = []
    seen_keys: set[tuple[str, int]] = set()
    skipped_duplicate = 0
    skipped_silent = 0
    prev_clip_end = 0

    for i, anc in enumerate(anchors):
        story_id = str(anc["story_id"])
        line_index = int(anc["line_index"])
        if (story_id, line_index) in seen_keys:
            skipped_duplicate += 1
            continue
        seen_keys.add((story_id, line_index))

        cur_start = int(anc["t_start_ms"])
        cur_end = int(anc["t_end_ms"])
        win_s = max(prev_clip_end, boundaries[i], cur_start - 450)
        win_e = max(win_s, min(boundaries[i + 1], cur_end + 850))

        res = tighten_speech_bounds(
            mono,
            sr,
            win_s,
            win_e,
            vad_segments,
            lead_pad_ms=args.lead_pad_ms,
            tail_pad_ms=args.tail_pad_ms,
        )
        if res is None:
            skipped_silent += 1
            slice_meta.append(
                {
                    "story_id": story_id,
                    "line_index": line_index,
                    "speaker": anc.get("speaker", ""),
                    "ref_text": anc.get("ref_text", ""),
                    "vis_start_ms": int(anc["t_start_ms"]),
                    "vis_end_ms": int(anc["t_end_ms"]),
                    "status": "skipped_silent",
                }
            )
            continue

        clip_s, clip_e, method = res
        prev_clip_end = clip_e
        raw_seg = mono[int(clip_s * sr / 1000) : int(clip_e * sr / 1000)]
        proc_seg = normalize_and_fade(raw_seg, sr)

        safe_story = re.sub(r"[^A-Za-z0-9._-]+", "_", story_id)
        ext = args.format
        rel_asset = f"assets/voice/{safe_story}_{line_index:04d}.{ext}"
        abs_asset = out_dir / rel_asset

        if ext == "ogg":
            encode_ogg_from_pcm(ffmpeg, proc_seg, sr, abs_asset, quality=args.ogg_quality)
        else:
            sf.write(str(abs_asset), proc_seg, sr, subtype="PCM_16")

        # Edge RMS check (first/last 30ms before fade) to spot any mid-word truncation
        edge_n = min(int(sr * 0.03), max(1, raw_seg.size // 4))
        start_edge_db = rms_db(raw_seg[:edge_n])
        end_edge_db = rms_db(raw_seg[-edge_n:])

        entry = {
            "story_id": story_id,
            "line_index": line_index,
            "offset_secs": 0.0,
            "asset": rel_asset,
            "speaker": str(anc.get("speaker") or "") or None,
            "text": str(anc.get("ref_text") or "") or None,
            "volume_db": 0.0,
            "duck_bgm_db": -12.0,
        }
        voice_entries.append(entry)
        slice_meta.append(
            {
                "story_id": story_id,
                "line_index": line_index,
                "speaker": anc.get("speaker", ""),
                "ref_text": anc.get("ref_text", ""),
                "vis_start_ms": int(anc["t_start_ms"]),
                "vis_end_ms": int(anc["t_end_ms"]),
                "clip_start_ms": clip_s,
                "clip_end_ms": clip_e,
                "duration_ms": clip_e - clip_s,
                "method": method,
                "asset": rel_asset,
                "size_bytes": abs_asset.stat().st_size,
                "rms_db": rms_db(proc_seg),
                "peak_db": peak_db(proc_seg),
                "start_edge_rms_db": start_edge_db,
                "end_edge_rms_db": end_edge_db,
                "status": "ok",
            }
        )

    voice_jsonl = out_dir / "voice.jsonl"
    with voice_jsonl.open("w", encoding="utf-8") as fh:
        for e in voice_entries:
            fh.write(json.dumps(e, ensure_ascii=False) + "\n")

    meta_jsonl = out_dir / "voice_slices_meta.jsonl"
    with meta_jsonl.open("w", encoding="utf-8") as fh:
        for m in slice_meta:
            fh.write(json.dumps(m, ensure_ascii=False) + "\n")

    ok_items = [m for m in slice_meta if m["status"] == "ok"]
    durs = [m["duration_ms"] for m in ok_items]
    total_bytes = sum(m["size_bytes"] for m in ok_items)
    stats = {
        "anchors_total": len(anchors),
        "voice_clips_written": len(ok_items),
        "skipped_silent": skipped_silent,
        "skipped_duplicate": skipped_duplicate,
        "coverage_ratio": round(len(ok_items) / max(1, len(anchors) - skipped_duplicate), 4),
        "format": args.format,
        "total_audio_mb": round(total_bytes / (1024 * 1024), 2),
        "total_duration_s": round(sum(durs) / 1000.0, 2),
        "median_clip_ms": int(np.median(durs)) if durs else 0,
        "min_clip_ms": min(durs) if durs else 0,
        "max_clip_ms": max(durs) if durs else 0,
        "clean_edge_ratio": round(
            sum(1 for m in ok_items if m["start_edge_rms_db"] < -28.0 and m["end_edge_rms_db"] < -28.0)
            / max(1, len(ok_items)),
            4,
        ),
        "elapsed_s": round(time.time() - t0, 2),
    }
    (out_dir / "voice_slice_stats.json").write_text(
        json.dumps(stats, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(stats, ensure_ascii=False, indent=2))
    return 0


def cmd_audit(args: argparse.Namespace) -> int:
    """随机分层抽样 N 句（默认 20）执行 FunASR SenseVoice ASR 文本回译核对 + 波形图拼版。"""
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    import soundfile as sf
    from funasr import AutoModel

    # 中文字体配置（Windows SimHei / Microsoft YaHei）
    plt.rcParams["font.sans-serif"] = ["Microsoft YaHei", "SimHei", "DejaVu Sans"]
    plt.rcParams["axes.unicode_minus"] = False

    meta_items = [
        json.loads(line)
        for line in args.meta.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    ok_items = [m for m in meta_items if m.get("status") == "ok"]
    if not ok_items:
        raise RuntimeError("no ok voice clips found in meta JSONL")

    rng = random.Random(args.seed)
    k = min(args.samples, len(ok_items))
    # 分层抽样：按台词序号均分 k 个桶，每桶随机抽 1 句，覆盖前中后全剧
    buckets = np.array_split(np.arange(len(ok_items)), k)
    chosen = [ok_items[int(rng.choice(list(b)))] for b in buckets if len(b) > 0]

    print(f"[audit] loading FunASR SenseVoiceSmall to verify {len(chosen)} voice clips...", flush=True)
    asr_model = AutoModel(
        model="iic/SenseVoiceSmall",
        disable_update=True,
    )

    voc_data, sr = sf.read(str(args.vocals), dtype="float32")
    voc_m = voc_data.mean(axis=1) if voc_data.ndim > 1 else voc_data
    raw_m = None
    if args.raw_audio and args.raw_audio.exists():
        rd, _ = sf.read(str(args.raw_audio), dtype="float32")
        raw_m = rd.mean(axis=1) if rd.ndim > 1 else rd

    out_dir: Path = args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    ffmpeg = find_ffmpeg(args.ffmpeg)

    results: list[dict[str, Any]] = []
    for idx, m in enumerate(chosen, 1):
        clip_path = args.clips_root / m["asset"]
        # Decode ogg -> temp 16k wav for SenseVoiceSmall
        tmp_wav = out_dir / f"_tmp_{idx:02d}.wav"
        subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
                "-i", str(clip_path), "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le",
                str(tmp_wav),
            ],
            check=True,
        )
        res = asr_model.generate(input=str(tmp_wav), language="zh", use_itn=True)
        raw_asr = (res[0].get("text", "") if res else "").strip()
        clean_asr = re.sub(r"<\|[^|]+\|>", "", raw_asr).strip()
        tmp_wav.unlink(missing_ok=True)

        sim = char_similarity(m["ref_text"], clean_asr)
        verdict = "pass" if sim >= 0.65 else ("partial" if sim >= 0.40 else "mismatch")
        rec = dict(m)
        rec["sample_no"] = idx
        rec["asr_raw"] = raw_asr
        rec["asr_text"] = clean_asr
        rec["char_similarity"] = sim
        rec["verdict"] = verdict
        results.append(rec)
        print(
            f"  [#{idx:02d}] line={m['line_index']:3d} dur={m['duration_ms']:4d}ms sim={sim:.2f} ({verdict}) "
            f"| ref={m['ref_text'][:22]} | asr={clean_asr[:22]}",
            flush=True,
        )

    # Render waveform inspection sheets (5 clips per PNG -> 4 sheets for 20 clips)
    per_sheet = 5
    sheet_paths: list[str] = []
    for s_idx in range(0, len(results), per_sheet):
        group = results[s_idx : s_idx + per_sheet]
        fig, axes = plt.subplots(len(group), 1, figsize=(13, 2.5 * len(group)), dpi=120)
        if len(group) == 1:
            axes = [axes]
        for ax, rec in zip(axes, group):
            cs = int(rec["clip_start_ms"])
            ce = int(rec["clip_end_ms"])
            pad = 600
            ws = max(0, cs - pad)
            we = min(int(len(voc_m) * 1000 / sr), ce + pad)
            i0, i1 = int(ws * sr / 1000), int(we * sr / 1000)
            # Downsample for fast clean plotting
            step = max(1, (i1 - i0) // 2000)
            v_seg = voc_m[i0:i1:step]
            ts = np.linspace(ws / 1000.0, we / 1000.0, len(v_seg))
            if raw_m is not None:
                r_seg = raw_m[i0:i1:step]
                ax.plot(ts, r_seg, color="#cccccc", linewidth=0.6, label="原音频(含BGM)")
            ax.plot(ts, v_seg, color="#1f77b4", linewidth=0.8, label="分离人声")
            ax.axvspan(cs / 1000.0, ce / 1000.0, color="#2ca02c", alpha=0.14, label="切分语音段")
            ax.axvline(rec["vis_start_ms"] / 1000.0, color="#ff7f0e", linestyle="--", linewidth=1.0, label="OCR锚点起")
            title = (
                f"#{rec['sample_no']:02d} [{rec['story_id']}#{rec['line_index']}] "
                f"dur={rec['duration_ms']}ms sim={rec['char_similarity']:.2f} ({rec['verdict']}) "
                f"edge=({rec['start_edge_rms_db']},{rec['end_edge_rms_db']})dB\n"
                f"台词({rec['speaker'] or '旁白'}): {rec['ref_text'][:44]}  ||  ASR: {rec['asr_text'][:44]}"
            )
            ax.set_title(title, fontsize=9, loc="left")
            ax.set_ylim(-1.05, 1.05)
            ax.set_ylabel("Amp", fontsize=8)
            ax.grid(True, alpha=0.25)
            if rec is group[0]:
                ax.legend(loc="upper right", fontsize=7, ncol=4)
        axes[-1].set_xlabel("Video Time (s)", fontsize=9)
        plt.tight_layout()
        sheet_file = out_dir / f"voice_audit_sheet_{s_idx // per_sheet + 1:02d}.png"
        fig.savefig(sheet_file)
        plt.close(fig)
        sheet_paths.append(str(sheet_file))

    sims = [r["char_similarity"] for r in results]
    summary = {
        "samples_audited": len(results),
        "pass_count_ge_0_65": sum(1 for r in results if r["verdict"] == "pass"),
        "partial_count_0_40_to_0_65": sum(1 for r in results if r["verdict"] == "partial"),
        "mismatch_count_lt_0_40": sum(1 for r in results if r["verdict"] == "mismatch"),
        "mean_char_similarity": round(float(np.mean(sims)), 4),
        "median_char_similarity": round(float(np.median(sims)), 4),
        "clean_edges_count": sum(
            1 for r in results if r["start_edge_rms_db"] < -28.0 and r["end_edge_rms_db"] < -28.0
        ),
        "sheets": sheet_paths,
        "items": results,
    }
    (out_dir / "voice_audit_report.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps({k: v for k, v in summary.items() if k != "items"}, ensure_ascii=False, indent=2))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="W5b 台词配音人声分离、按锚点切分与波形质量核验")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_sep = sub.add_parser("separate", help="使用 BS-RoFormer 分离人声与游戏 BGM")
    p_sep.add_argument("--input", type=Path, required=True, help="源音频或视频路径")
    p_sep.add_argument("--out-dir", type=Path, required=True)
    p_sep.add_argument("--model", default="model_bs_roformer_ep_317_sdr_12.9755.ckpt")
    p_sep.add_argument("--model-dir", type=Path)
    p_sep.add_argument("--batch-size", type=int, default=4)
    p_sep.add_argument("--overlap", type=int, default=2)
    p_sep.add_argument("--ffmpeg")
    p_sep.add_argument("--force", action="store_true")

    p_sl = sub.add_parser("slice", help="按视觉台词锚点 + FunASR VAD 逐句切分纯人声并产出 voice.jsonl")
    p_sl.add_argument("--vocals", type=Path, required=True)
    p_sl.add_argument("--anchors", type=Path, required=True)
    p_sl.add_argument("--out-dir", type=Path, required=True)
    p_sl.add_argument("--vad-json", type=Path)
    p_sl.add_argument("--force-vad", action="store_true")
    p_sl.add_argument("--format", choices=["ogg", "wav"], default="ogg")
    p_sl.add_argument("--ogg-quality", type=float, default=4.0)
    p_sl.add_argument("--lead-pad-ms", type=int, default=55)
    p_sl.add_argument("--tail-pad-ms", type=int, default=95)
    p_sl.add_argument("--ffmpeg")

    p_au = sub.add_parser("audit", help="抽样 20 句执行 FunASR ASR 核对与波形拼版")
    p_au.add_argument("--meta", type=Path, required=True, help="voice_slices_meta.jsonl")
    p_au.add_argument("--clips-root", type=Path, required=True, help="voice.jsonl 所在目录")
    p_au.add_argument("--vocals", type=Path, required=True)
    p_au.add_argument("--raw-audio", type=Path)
    p_au.add_argument("--out-dir", type=Path, required=True)
    p_au.add_argument("--samples", type=int, default=20)
    p_au.add_argument("--seed", type=int, default=20261204)
    p_au.add_argument("--ffmpeg")

    args = ap.parse_args(argv)
    if args.cmd == "separate":
        return cmd_separate(args)
    if args.cmd == "slice":
        return cmd_slice(args)
    if args.cmd == "audit":
        return cmd_audit(args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
