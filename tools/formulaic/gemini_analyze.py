#!/usr/bin/env python3
"""Gemini 多模态爆点归因与规则草案生成工具（W5a 公式化弹幕）。

读取统一凭据中的 Gemini API Key（环境变量 `GEMINI_API_KEY` 或
`~/.gemini/config/gemini_api_key.txt`，永不打印或写入日志），将每个弹幕爆点的：
1. 三帧联系图（t-3s, t-1s, t+1s）
2. 同源 OCR 识别文本、HUD 数值变化与区域帧差（roi_change）
3. 聚类后的真实观众弹幕与梗类
一并发送给 Gemini，要求其判断画面上发生了什么、是否可由运行时信号稳定观测，并提出可落地的
`dmc-core` 规则草案与去噪后的代表弹幕池。
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

DEFAULT_KEY_FILE = Path.home() / ".gemini" / "config" / "gemini_api_key.txt"

SYSTEM_PROMPT = """你是游戏直播弹幕与 UI 信号分析专家，负责把游戏战斗/肉鸽视频中的真实弹幕爆点归因为可执行的「公式化弹幕触发规则」。

严格约束：
1. 运行时客户端只能拿到三类信号（来自 W3 信号层 WGC+PP-OCR / MaaFramework）：
   - `ocr_hit`: 指定画面 ROI（如 top_hud/top_left/top_right/center_banner/bottom_bar/bottom_right/top_bar/bottom_shop/top_boss/center_action）中识别到的文字 `text`
   - `ocr_hud`: 仅从画面 HUD 数字里解析出的数值（如方舟 `enemy_defeated`/`enemy_total`/`enemy_remaining`/`enemy_progress`/`life_points`/`dp_cost`/`deploy_limit`/`ingots`/`hope`；崩铁 `coins`/`stage_round`；终末地 `boss_level`）
   - `roi_change`: 画面核心战区剧烈变动（`diff_ratio`, `diff_mad`）以及它们的滑窗次数/连续次数
2. 严禁虚构运行时画面上不可见的条件（例如“主播说了某句话”“角色隐藏暴击率”“BGM 切歌”）。如果某爆点纯靠 UP 主口播/整活而非画面信号触发，必须如实把 `is_runtime_observable` 设为 `false` 并说明原因。
3. 代表弹幕池必须从给出的真实观众弹幕中精选/轻度规范化，去掉指名 UP 主、直播间、求 BGM、三连、打卡等元信息，保留有梗、自然、通用的玩家弹幕。

请严格按 JSON 返回，包含字段：
{
  "scene_summary": "一句话描述这几秒画面上发生了什么",
  "why_audience_reacted": "观众为什么在此刻集中刷屏",
  "is_runtime_observable": true/false,
  "unobservable_reason": "若为 false，说明原因；否则空字符串",
  "rule_category": "battle_general | rogue_is | currency_wars | endfield_battle | none",
  "trigger_signal_type": "ocr_hit | ocr_hud | roi_change | combo | none",
  "suggested_roi": "相关 ROI 名称或空",
  "suggested_keywords": ["仅填写画面 OCR 确实会出现或极高频出现的稳定关键词"],
  "suggested_numeric_condition": "如 life_points delta <= -1 或 enemy_progress >= 0.85 或空",
  "suggested_rule_id": "英文 snake_case 建议规则 ID",
  "suggested_rule_name": "简短中文规则名",
  "recommended_cooldown_secs": 30,
  "recommended_probability": 0.8,
  "clean_danmaku_pool": ["5到8条干净代表弹幕"]
}
"""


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


def call_gemini_multimodal(
    *,
    api_key: str,
    model: str,
    prompt_text: str,
    image_path: Path | None,
    timeout_s: int = 90,
) -> dict:
    parts: list[dict] = []
    if image_path and image_path.exists():
        b64 = base64.b64encode(image_path.read_bytes()).decode("ascii")
        parts.append({"inline_data": {"mime_type": "image/jpeg", "data": b64}})
    parts.append({"text": prompt_text})

    payload = {
        "system_instruction": {"parts": [{"text": SYSTEM_PROMPT}]},
        "contents": [{"role": "user", "parts": parts}],
        "generationConfig": {
            "temperature": 0.2,
            "responseMimeType": "application/json",
        },
    }
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout_s) as resp:
        data = json.loads(resp.read().decode("utf-8"))

    candidates = data.get("candidates") or []
    if not candidates:
        raise RuntimeError(f"empty Gemini candidates: {str(data)[:300]}")
    parts_out = candidates[0].get("content", {}).get("parts") or []
    text = "".join(p.get("text", "") for p in parts_out if not p.get("thought")).strip()
    if text.startswith("```"):
        text = text.strip("`").lstrip("json").strip()
    return json.loads(text)


def build_bundle_prompt(game: str, category: str, bundle: dict) -> str:
    clusters_txt = []
    for cl in bundle.get("clusters", [])[:5]:
        samples = " / ".join(cl.get("samples", [])[:6])
        clusters_txt.append(f"- [{cl['label']}] ({cl['count']}条, {cl['share']*100:.0f}%): {samples}")
    ocr_ctx = bundle.get("ocr_context") or {}
    ocr_lines = [
        f"  t={h['t']}s [{h['roi']}] {h['text']}"
        for h in (ocr_ctx.get("ocr_hits") or [])[:16]
    ]
    hud_lines = [json.dumps(h, ensure_ascii=False) for h in (ocr_ctx.get("hud_snapshots") or [])[:8]]
    rc_lines = [
        f"  t={c['t']}s diff_ratio={c['diff_ratio']} diff_mad={c['diff_mad']}"
        for c in (ocr_ctx.get("roi_changes") or [])[:8]
    ]
    return (
        f"游戏：{game}（素材分类：{category}）\n"
        f"视频：{bundle.get('bvid')}《{bundle.get('title', '')}》\n"
        f"爆点：{bundle.get('peak_id')} 峰值 t={bundle.get('t_peak_s')}s "
        f"区间 [{bundle.get('t_start_s')}s, {bundle.get('t_end_s')}s]，窗口弹幕数 {bundle.get('danmaku_count')}（z={bundle.get('z_score')}）\n\n"
        f"### 爆点弹幕聚类（已去 UP 主元信息）：\n"
        + ("\n".join(clusters_txt) if clusters_txt else "(无)")
        + "\n\n### 同源 OCR 识别记录（t-6s ~ t+3s）：\n"
        + ("\n".join(ocr_lines) if ocr_lines else "(无显著 OCR 文本)")
        + "\n\n### 同源 HUD 数值快照：\n"
        + ("\n".join(hud_lines) if hud_lines else "(无)")
        + "\n\n### 战区画面变动 (roi_change)：\n"
        + ("\n".join(rc_lines) if rc_lines else "(无显著剧烈变动)")
        + "\n\n请结合附带的三帧联系图（t-3s / t-1s / t+1s）与上述 OCR/弹幕证据，输出归因 JSON。"
    )


def analyze_bundles(
    bundles_path: Path,
    output_path: Path,
    *,
    game: str,
    category: str,
    model: str = "gemini-3-flash-preview",
    sheets_root: Path | None = None,
    key_file: Path | None = None,
    max_bundles: int = 12,
    sleep_s: float = 0.6,
) -> dict:
    api_key = load_api_key(key_file)
    data = json.loads(bundles_path.read_text(encoding="utf-8"))
    bundles = (data.get("bundles") or [])[:max_bundles]

    # 支持断点续跑
    existing: dict[str, dict] = {}
    if output_path.exists():
        try:
            prev = json.loads(output_path.read_text(encoding="utf-8"))
            for item in prev.get("analyses", []):
                if item.get("ok") and item.get("peak_id"):
                    existing[item["peak_id"]] = item
        except Exception:
            pass

    analyses = []
    for b in bundles:
        pid = b["peak_id"]
        if pid in existing:
            analyses.append(existing[pid])
            continue

        img_path = None
        if b.get("sheet_path"):
            p = Path(b["sheet_path"])
            if p.exists():
                img_path = p
            elif sheets_root and (sheets_root / p.name).exists():
                img_path = sheets_root / p.name

        prompt = build_bundle_prompt(game, category, b)
        rec = {
            "bvid": b.get("bvid"),
            "peak_id": pid,
            "t_peak_s": b.get("t_peak_s"),
            "t_start_s": b.get("t_start_s"),
            "t_end_s": b.get("t_end_s"),
            "danmaku_count": b.get("danmaku_count"),
            "top_cluster": b.get("top_cluster"),
            "sheet_used": str(img_path) if img_path else None,
        }
        for attempt in range(3):
            try:
                res = call_gemini_multimodal(
                    api_key=api_key,
                    model=model,
                    prompt_text=prompt,
                    image_path=img_path,
                )
                rec["ok"] = True
                rec["analysis"] = res
                break
            except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError, json.JSONDecodeError, RuntimeError) as e:
                rec["ok"] = False
                rec["error"] = f"{type(e).__name__}: {e}"
                time.sleep(2.0 * (attempt + 1))

        analyses.append(rec)
        out_obj = {
            "bvid": data.get("bvid"),
            "title": data.get("title"),
            "game": game,
            "category": category,
            "model": model,
            "analyses": analyses,
        }
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_text(json.dumps(out_obj, ensure_ascii=False, indent=2), encoding="utf-8")
        print(
            f"[{data.get('bvid')} {pid} @ {b.get('t_peak_s')}s] ok={rec.get('ok')} "
            f"obs={(rec.get('analysis') or {}).get('is_runtime_observable')} "
            f"rule={(rec.get('analysis') or {}).get('suggested_rule_id')}",
            flush=True,
        )
        time.sleep(sleep_s)

    return {
        "bvid": data.get("bvid"),
        "total": len(analyses),
        "succeeded": sum(1 for a in analyses if a.get("ok")),
        "observable": sum(1 for a in analyses if (a.get("analysis") or {}).get("is_runtime_observable")),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="调用 Gemini 多模态归因爆点画面与 OCR 上下文")
    ap.add_argument("--bundles", type=Path, required=True)
    ap.add_argument("-o", "--output", type=Path, required=True)
    ap.add_argument("--game", required=True)
    ap.add_argument("--category", required=True)
    ap.add_argument("--model", default="gemini-3-flash-preview")
    ap.add_argument("--sheets-root", type=Path, help="若 sheet_path 为远端路径，从此目录按文件名查找本地副本")
    ap.add_argument("--key-file", type=Path)
    ap.add_argument("--max-bundles", type=int, default=12)
    args = ap.parse_args(argv)

    summary = analyze_bundles(
        args.bundles,
        args.output,
        game=args.game,
        category=args.category,
        model=args.model,
        sheets_root=args.sheets_root,
        key_file=args.key_file,
        max_bundles=args.max_bundles,
    )
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
