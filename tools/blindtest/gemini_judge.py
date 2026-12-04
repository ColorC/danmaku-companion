#!/usr/bin/env python3
"""W7a 盲测 Gemini 视频理解评审器。

通过 Gemini Files API 上传匿名化 MP4 片段（每个片段仅上传一次，跨多轮复用以节省带宽），
对每对片段至少执行 3 次（默认 4 次：2×正序 + 2×反序，严格消除顺序偏差）盲测评审：
- 哪版是真人弹幕（video_1 / video_2）
- 时机合理度（1-5）
- 内容相关度（1-5）
- 明显不合时宜/出戏的弹幕举例（时间戳 + 原文 + 原因）

结果先按匿名 clip_id 落盘，最后才对照独立保存的 answer_key.json 汇总：
辨真率（越接近 50% 越分不出）、A/B/C 平均分、位置偏差、以及最不像真人的弹幕清单。
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import statistics
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

DEFAULT_KEY_FILE = Path.home() / ".gemini" / "config" / "gemini_api_key.txt"

JUDGE_SYSTEM_PROMPT = """你是严谨的游戏视频与弹幕体验盲测评审专家。
你将观看两段【同一段游戏录像】（称为 video_1 和 video_2），它们叠加了不同来源的弹幕（使用完全相同的字体、字号和滚动速度烧录）。
其中一版是该视频【真实的 B 站观众弹幕】，另一版是【程序或算法自动投放的弹幕】。

请仔细观看两段视频的完整画面与弹幕（包括游戏对白/立绘、战斗操作/HUD 数值/特效/结算、以及每条弹幕出现的精确时刻和文本），完全基于你看到的视频事实，严格按以下 JSON 格式输出评审结论：
{
  "which_is_real": "video_1" 或 "video_2",
  "confidence": 1到5的整数（1=完全分不出只能盲猜，3=略有倾向，5=非常确定）,
  "video_1_timing_score": 1到5的整数（时机合理度：1=明显错位/驴唇不对马嘴，3=大体对得上偶有偏早偏晚，5=弹幕反应节奏与画面/台词高度自然贴合）,
  "video_1_content_score": 1到5的整数（内容相关度：1=与当前画面/剧情明显无关或像机械模板，3=泛泛相关，5=精准呼应当前角色、台词、梗或操作细节）,
  "video_2_timing_score": 1到5的整数,
  "video_2_content_score": 1到5的整数,
  "video_1_awkward_examples": [
    {"time_s": "约第几秒（如 14s）", "text": "弹幕原文", "reason": "为何不合时宜或不像真人"}
  ],
  "video_2_awkward_examples": [
    {"time_s": "约第几秒", "text": "弹幕原文", "reason": "为何不合时宜或不像真人"}
  ],
  "distinguishing_cues": "1-2句话总结你判断哪版更像真人的核心依据（如时机贴合度、梗的具体性、语气自然度、模板重复感、弹幕密度等）"
}

要求：
1. 必须诚实客观，不要编造视频中未出现的弹幕原文。
2. 如果某版没有明显不合时宜的弹幕，对应 awkward_examples 返回空数组 []；如有则列 1~4 条最典型的。
3. 只输出合法 JSON，不要输出额外 Markdown 包装。"""


def load_api_key(explicit_file: Path | None = None) -> str:
    env_key = os.environ.get("GEMINI_API_KEY", "").strip()
    if env_key:
        return env_key
    key_path = explicit_file or DEFAULT_KEY_FILE
    if key_path.exists():
        k = key_path.read_text(encoding="utf-8").strip()
        if k:
            return k
    raise RuntimeError(f"Gemini API key not found in GEMINI_API_KEY or {key_path}")


class GeminiFilesClient:
    """轻量零依赖 Gemini REST 客户端（支持 Files API 上传 MP4 与视频多模态推理）。"""

    def __init__(self, api_key: str, timeout_s: int = 180):
        self.api_key = api_key
        self.timeout_s = timeout_s

    def upload_video(self, video_path: Path, display_name: str | None = None) -> dict:
        data = video_path.read_bytes()
        num_bytes = len(data)
        name_label = display_name or video_path.name

        # Step 1: start resumable upload
        start_url = f"https://generativelanguage.googleapis.com/upload/v1beta/files?key={self.api_key}"
        meta = json.dumps({"file": {"display_name": name_label}}).encode("utf-8")
        req = urllib.request.Request(
            start_url,
            data=meta,
            method="POST",
            headers={
                "X-Goog-Upload-Protocol": "resumable",
                "X-Goog-Upload-Command": "start",
                "X-Goog-Upload-Header-Content-Length": str(num_bytes),
                "X-Goog-Upload-Header-Content-Type": "video/mp4",
                "Content-Type": "application/json",
            },
        )
        with urllib.request.urlopen(req, timeout=60) as resp:
            upload_url = resp.headers.get("X-Goog-Upload-URL") or resp.headers.get("x-goog-upload-url")
        if not upload_url:
            raise RuntimeError("Gemini Files API did not return X-Goog-Upload-URL")

        # Step 2: upload bytes & finalize
        req2 = urllib.request.Request(
            upload_url,
            data=data,
            method="POST",
            headers={
                "Content-Length": str(num_bytes),
                "X-Goog-Upload-Offset": "0",
                "X-Goog-Upload-Command": "upload, finalize",
            },
        )
        with urllib.request.urlopen(req2, timeout=self.timeout_s) as resp2:
            info = json.loads(resp2.read().decode("utf-8"))

        file_obj = info.get("file") or info
        file_name = file_obj["name"]
        # Step 3: wait until ACTIVE
        deadline = time.time() + 180
        while time.time() < deadline:
            state = file_obj.get("state")
            if state == "ACTIVE":
                return file_obj
            if state == "FAILED":
                raise RuntimeError(f"Gemini file processing failed for {video_path.name}: {file_obj}")
            time.sleep(2.0)
            poll_url = f"https://generativelanguage.googleapis.com/v1beta/{file_name}?key={self.api_key}"
            with urllib.request.urlopen(poll_url, timeout=30) as pr:
                file_obj = json.loads(pr.read().decode("utf-8"))
        raise TimeoutError(f"Gemini file {file_name} did not become ACTIVE in time")

    def delete_file(self, file_name: str) -> None:
        url = f"https://generativelanguage.googleapis.com/v1beta/{file_name}?key={self.api_key}"
        req = urllib.request.Request(url, method="DELETE")
        try:
            with urllib.request.urlopen(req, timeout=20):
                pass
        except Exception:
            pass

    def judge_pair(
        self,
        *,
        model: str,
        uri_1: str,
        uri_2: str,
        temperature: float = 0.4,
        inline_1: bytes | None = None,
        inline_2: bytes | None = None,
    ) -> dict:
        def _vid_part(uri: str, raw: bytes | None) -> dict:
            if raw is not None:
                return {"inline_data": {"mime_type": "video/mp4", "data": base64.b64encode(raw).decode("ascii")}}
            return {"file_data": {"mime_type": "video/mp4", "file_uri": uri}}

        parts = [
            {"text": "下面是同一段游戏视频的两个弹幕版本，请先完整观看【video_1】："},
            _vid_part(uri_1, inline_1),
            {"text": "接下来请完整观看同一段画面的【video_2】："},
            _vid_part(uri_2, inline_2),
            {
                "text": (
                    "请对比 video_1 与 video_2 的弹幕时机、弹幕内容与自然度，"
                    "判断哪一版是真实 B 站观众弹幕，并严格输出要求的 JSON。"
                )
            },
        ]
        payload = {
            "system_instruction": {"parts": [{"text": JUDGE_SYSTEM_PROMPT}]},
            "contents": [{"role": "user", "parts": parts}],
            "generationConfig": {
                "temperature": temperature,
                "responseMimeType": "application/json",
            },
        }
        url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={self.api_key}"
        req = urllib.request.Request(
            url,
            data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=self.timeout_s) as resp:
            data = json.loads(resp.read().decode("utf-8"))

        candidates = data.get("candidates") or []
        if not candidates:
            raise RuntimeError(f"empty Gemini candidates: {str(data)[:400]}")
        parts_out = candidates[0].get("content", {}).get("parts") or []
        text = "".join(p.get("text", "") for p in parts_out if not p.get("thought")).strip()
        if text.startswith("```"):
            lines = text.splitlines()
            if lines and lines[0].startswith("```"):
                lines = lines[1:]
            if lines and lines[-1].strip() == "```":
                lines = lines[:-1]
            text = "\n".join(lines).strip()
        parsed = json.loads(text)
        return parsed


def aggregate_blindtest_results(trials: list[dict], answer_key: dict) -> dict:
    """将匿名化评审 trial 记录与独立答案表合算，计算辨真率、各版评分与最出戏样例。"""
    key_by_pair = {p["pair_id"]: p for p in answer_key.get("pairs", [])}

    per_pair_stats: list[dict] = []
    group_buckets: dict[str, list[dict]] = {}
    pos_picks = {"video_1": 0, "video_2": 0}
    all_awkward_by_ver: dict[str, list[dict]] = {"A": [], "B": [], "C": []}

    trials_by_pair: dict[str, list[dict]] = {}
    for tr in trials:
        if tr.get("ok"):
            trials_by_pair.setdefault(tr["pair_id"], []).append(tr)

    for pair_id, meta in key_by_pair.items():
        group = meta["group"]  # "story_fixed" | "formulaic_battle" | "formulaic_control_c"
        pair_trials = trials_by_pair.get(pair_id, [])
        clip_to_ver = {
            meta["left_clip_id"]: meta["left_version"],
            meta["right_clip_id"]: meta["right_version"],
        }

        correct_cnt = 0
        total_cnt = 0
        scores_by_ver: dict[str, dict[str, list[float]]] = {}
        pair_awkward: dict[str, list[dict]] = {}
        cues: list[str] = []

        for tr in pair_trials:
            res = tr.get("result") or {}
            pick = res.get("which_is_real")
            if pick not in ("video_1", "video_2"):
                continue
            pos_picks[pick] += 1
            v1_clip = tr["video_1_clip_id"]
            v2_clip = tr["video_2_clip_id"]
            v1_ver = clip_to_ver[v1_clip]
            v2_ver = clip_to_ver[v2_clip]

            picked_ver = v1_ver if pick == "video_1" else v2_ver
            total_cnt += 1
            if picked_ver == "A":
                correct_cnt += 1

            for ver, t_key, c_key, awk_key in (
                (v1_ver, "video_1_timing_score", "video_1_content_score", "video_1_awkward_examples"),
                (v2_ver, "video_2_timing_score", "video_2_content_score", "video_2_awkward_examples"),
            ):
                bkt = scores_by_ver.setdefault(ver, {"timing": [], "content": []})
                ts = res.get(t_key)
                cs = res.get(c_key)
                if isinstance(ts, (int, float)):
                    bkt["timing"].append(float(ts))
                if isinstance(cs, (int, float)):
                    bkt["content"].append(float(cs))
                for ex in res.get(awk_key) or []:
                    if isinstance(ex, dict) and ex.get("text"):
                        rec = {
                            "pair_id": pair_id,
                            "group": group,
                            "version": ver,
                            "clip_label": meta.get("label", ""),
                            "time_s": str(ex.get("time_s") or ""),
                            "text": str(ex.get("text") or ""),
                            "reason": str(ex.get("reason") or ""),
                        }
                        pair_awkward.setdefault(ver, []).append(rec)
                        if ver in all_awkward_by_ver:
                            all_awkward_by_ver[ver].append(rec)

            cue = str(res.get("distinguishing_cues") or "").strip()
            if cue:
                cues.append(cue)

        def _avg(xs: list[float]) -> float | None:
            return round(statistics.mean(xs), 2) if xs else None

        ver_summary = {
            ver: {
                "timing_avg": _avg(sc["timing"]),
                "content_avg": _avg(sc["content"]),
                "n": len(sc["timing"]),
            }
            for ver, sc in scores_by_ver.items()
        }
        acc = round(correct_cnt / total_cnt, 4) if total_cnt else None
        pair_stat = {
            "pair_id": pair_id,
            "group": group,
            "label": meta.get("label", ""),
            "source_bvid": meta.get("source_bvid", ""),
            "clip_range_s": meta.get("clip_range_s"),
            "trials_valid": total_cnt,
            "correct_real_picks": correct_cnt,
            "identification_accuracy": acc,
            "scores_by_version": ver_summary,
            "awkward_by_version": pair_awkward,
            "cues_sample": cues[:4],
        }
        per_pair_stats.append(pair_stat)
        group_buckets.setdefault(group, []).append(pair_stat)

    group_summary: dict[str, dict] = {}
    for grp, rows in group_buckets.items():
        tot_t = sum(r["trials_valid"] for r in rows)
        tot_c = sum(r["correct_real_picks"] for r in rows)
        # 按 trial 级汇总各版得分
        ver_t: dict[str, list[float]] = {}
        ver_c: dict[str, list[float]] = {}
        for tr in trials:
            if not tr.get("ok"):
                continue
            meta = key_by_pair.get(tr["pair_id"])
            if not meta or meta["group"] != grp:
                continue
            clip_to_ver = {
                meta["left_clip_id"]: meta["left_version"],
                meta["right_clip_id"]: meta["right_version"],
            }
            res = tr.get("result") or {}
            for clip_key, t_k, c_k in (
                ("video_1_clip_id", "video_1_timing_score", "video_1_content_score"),
                ("video_2_clip_id", "video_2_timing_score", "video_2_content_score"),
            ):
                ver = clip_to_ver[tr[clip_key]]
                if isinstance(res.get(t_k), (int, float)):
                    ver_t.setdefault(ver, []).append(float(res[t_k]))
                if isinstance(res.get(c_k), (int, float)):
                    ver_c.setdefault(ver, []).append(float(res[c_k]))

        scores = {}
        for ver in sorted(set(ver_t) | set(ver_c)):
            scores[ver] = {
                "timing_avg": round(statistics.mean(ver_t[ver]), 2) if ver_t.get(ver) else None,
                "timing_std": round(statistics.stdev(ver_t[ver]), 2) if len(ver_t.get(ver, [])) >= 2 else 0.0,
                "content_avg": round(statistics.mean(ver_c[ver]), 2) if ver_c.get(ver) else None,
                "content_std": round(statistics.stdev(ver_c[ver]), 2) if len(ver_c.get(ver, [])) >= 2 else 0.0,
                "n": len(ver_t.get(ver, [])),
            }
        group_summary[grp] = {
            "pairs_count": len(rows),
            "trials_valid": tot_t,
            "correct_real_picks": tot_c,
            "identification_accuracy": round(tot_c / tot_t, 4) if tot_t else None,
            "scores_by_version": scores,
        }

    total_picks = pos_picks["video_1"] + pos_picks["video_2"]
    return {
        "position_bias": {
            **pos_picks,
            "video_1_share": round(pos_picks["video_1"] / total_picks, 4) if total_picks else None,
        },
        "group_summary": group_summary,
        "per_pair": per_pair_stats,
        "awkward_examples_by_version": all_awkward_by_ver,
    }


def run_gemini_blindtest(
    blind_manifest_path: Path,
    answer_key_path: Path,
    videos_dir: Path,
    output_dir: Path,
    *,
    model: str = "gemini-3-flash-preview",
    trials_per_pair: int = 4,
    temperature: float = 0.4,
    workers: int = 4,
    key_file: Path | None = None,
    cleanup_uploads: bool = True,
) -> dict:
    api_key = load_api_key(key_file)
    client = GeminiFilesClient(api_key)

    blind_manifest = json.loads(blind_manifest_path.read_text(encoding="utf-8"))
    answer_key = json.loads(answer_key_path.read_text(encoding="utf-8"))

    output_dir.mkdir(parents=True, exist_ok=True)
    raw_trials_path = output_dir / "gemini_trials_raw.json"
    summary_path = output_dir / "gemini_summary.json"

    # 支持断点续跑：读取已完成 trial
    existing_map: dict[tuple[str, int], dict] = {}
    if raw_trials_path.exists():
        try:
            prev = json.loads(raw_trials_path.read_text(encoding="utf-8"))
            for t in prev.get("trials", []):
                if t.get("ok"):
                    existing_map[(t["pair_id"], int(t["trial_index"]))] = t
        except Exception:
            pass

    pairs = blind_manifest["pairs"]
    # 找出仍需评审的 pair，按需上传其视频
    needed_clips: dict[str, Path] = {}
    for p in pairs:
        pid = p["pair_id"]
        for ti in range(1, trials_per_pair + 1):
            if (pid, ti) not in existing_map:
                for side in ("left", "right"):
                    cid = p[f"{side}_clip_id"]
                    fn = p[f"{side}_file"]
                    needed_clips[cid] = videos_dir / fn

    uploaded: dict[str, dict] = {}
    lock = threading.Lock()
    trials_map: dict[tuple[str, int], dict] = dict(existing_map)

    def _upload_one(cid: str, vpath: Path) -> tuple[str, dict]:
        print(f"[gemini] uploading {cid} ({vpath.name}, {vpath.stat().st_size / 1e6:.2f} MB)...", flush=True)
        for attempt in range(3):
            try:
                return cid, client.upload_video(vpath, display_name=cid)
            except Exception as e:
                print(f"  upload retry {attempt+1} for {cid}: {e}", flush=True)
                if attempt == 2:
                    raise
                time.sleep(3.0 * (attempt + 1))
        raise RuntimeError(f"unreachable upload error {cid}")

    def _run_one_trial(pid: str, ti: int, l_id: str, r_id: str) -> dict:
        if ti % 2 == 1:
            v1_id, v2_id = l_id, r_id
        else:
            v1_id, v2_id = r_id, l_id
        rec: dict = {
            "pair_id": pid,
            "trial_index": ti,
            "order": "LR" if ti % 2 == 1 else "RL",
            "video_1_clip_id": v1_id,
            "video_2_clip_id": v2_id,
            "model": model,
        }
        for attempt in range(5):
            try:
                res = client.judge_pair(
                    model=model,
                    uri_1=uploaded[v1_id]["uri"],
                    uri_2=uploaded[v2_id]["uri"],
                    temperature=temperature,
                )
                rec["ok"] = True
                rec["result"] = res
                rec.pop("error", None)
                break
            except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError, json.JSONDecodeError, RuntimeError) as e:
                rec["ok"] = False
                rec["error"] = f"{type(e).__name__}: {e}"
                backoff = min(30.0, 4.0 * (2 ** attempt))
                print(f"  judge retry {attempt+1}/5 [{pid} t{ti}] in {backoff:.0f}s: {rec['error']}", flush=True)
                time.sleep(backoff)
        with lock:
            trials_map[(pid, ti)] = rec
            ordered_trials = [trials_map[k] for k in sorted(trials_map)]
            raw_trials_path.write_text(
                json.dumps({"model": model, "trials_per_pair": trials_per_pair, "trials": ordered_trials}, ensure_ascii=False, indent=2),
                encoding="utf-8",
            )
            pick = (rec.get("result") or {}).get("which_is_real")
            print(
                f"[gemini] {pid} trial {ti}/{trials_per_pair} ({rec['order']}): "
                f"ok={rec.get('ok')} pick={pick} "
                f"t1={(rec.get('result') or {}).get('video_1_timing_score')} "
                f"t2={(rec.get('result') or {}).get('video_2_timing_score')}",
                flush=True,
            )
        return rec

    try:
        if needed_clips:
            with ThreadPoolExecutor(max_workers=max(1, min(workers, 4))) as pool:
                futs = [pool.submit(_upload_one, cid, vp) for cid, vp in sorted(needed_clips.items())]
                for fut in as_completed(futs):
                    cid, fobj = fut.result()
                    uploaded[cid] = fobj

        pending_tasks = []
        for p in pairs:
            pid = p["pair_id"]
            l_id = p["left_clip_id"]
            r_id = p["right_clip_id"]
            for ti in range(1, trials_per_pair + 1):
                if (pid, ti) not in trials_map:
                    pending_tasks.append((pid, ti, l_id, r_id))

        if pending_tasks:
            with ThreadPoolExecutor(max_workers=max(1, workers)) as pool:
                futs = [pool.submit(_run_one_trial, *task) for task in pending_tasks]
                for fut in as_completed(futs):
                    fut.result()
    finally:
        if cleanup_uploads:
            for cid, fobj in uploaded.items():
                if fobj.get("name"):
                    client.delete_file(fobj["name"])

    trials = [trials_map[k] for k in sorted(trials_map)]
    summary = aggregate_blindtest_results(trials, answer_key)
    summary["model"] = model
    summary["trials_per_pair"] = trials_per_pair
    summary_path.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    return summary


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="使用 Gemini 视频理解对盲测成对视频进行多轮换序评审")
    ap.add_argument("--manifest", type=Path, required=True, help="匿名盲测清单 blind_manifest.json")
    ap.add_argument("--answer-key", type=Path, required=True, help="独立答案表 answer_key.json")
    ap.add_argument("--videos-dir", type=Path, required=True, help="打乱后的 MP4 片段目录")
    ap.add_argument("--out-dir", type=Path, required=True, help="评审输出目录")
    ap.add_argument("--model", default="gemini-3-flash-preview")
    ap.add_argument("--trials", type=int, default=4, help="每对评审次数（至少 3，推荐 4 保持正反序均衡）")
    ap.add_argument("--temperature", type=float, default=0.4)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--key-file", type=Path)
    ap.add_argument("--keep-uploads", action="store_true")
    args = ap.parse_args(argv)

    summary = run_gemini_blindtest(
        args.manifest,
        args.answer_key,
        args.videos_dir,
        args.out_dir,
        model=args.model,
        trials_per_pair=args.trials,
        temperature=args.temperature,
        workers=args.workers,
        key_file=args.key_file,
        cleanup_uploads=not args.keep_uploads,
    )
    print(json.dumps(summary["group_summary"], ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
