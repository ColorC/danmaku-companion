#!/usr/bin/env python3
"""生成 100% 本地离线、零外部依赖的人工盲测 HTML 页面（支持单轮 W7a 与多轮改前/改后对比）。

设计要点：
- 打开即用（支持直接双击 file:// 打开，无需启动本地服务器，不上传任何外部服务）。
- 支持单轮模式（向后兼容 W7a）以及多轮标签切换模式（例如第一轮 W7a 改前 14 组 + 第二轮 W10 改后 8 组），保留全部原视频与盲测编号。
- 视频成对并排播放，支持「同步播放/暂停（自动静音右轨防回声）」「同时重播」「单看甲/乙切换」。
- 界面在提交前绝不泄露 A/B/C 身份、组别、BV 号或模型评审结论；答案表以 Base64 折叠内嵌，仅点击「提交并揭晓答案」后才解码展示统计、改前改后对照与逐题对账。
- 自动持久化草稿至 localStorage（并兼容读取旧版 W7a 缓存），支持导出本地 JSON 结果。
"""
from __future__ import annotations

import argparse
import base64
import json
import sys
from pathlib import Path


def _b64_json(obj: object) -> str:
    raw = json.dumps(obj, ensure_ascii=False).encode("utf-8")
    return base64.b64encode(raw).decode("ascii")


def _collect_public_pairs(manifest: dict, *, round_id: str, video_rel_prefix: str) -> list[dict]:
    out: list[dict] = []
    for idx, p in enumerate(manifest.get("pairs", []), start=1):
        out.append({
            "index": idx,
            "round_id": round_id,
            "pair_id": p["pair_id"],
            "duration_s": p.get("duration_s", 45),
            "left_src": f"{video_rel_prefix}{p['left_file']}",
            "right_src": f"{video_rel_prefix}{p['right_file']}",
            "left_clip_id": p["left_clip_id"],
            "right_clip_id": p["right_clip_id"],
        })
    return out


def build_blindtest_html(
    blind_manifest: dict,
    answer_key: dict,
    gemini_summary: dict | None = None,
    *,
    title: str = "弹幕伴玩 · W7a 盲测人工评审页",
    video_rel_prefix: str = "videos/",
    rounds: list[dict] | None = None,
    default_round: str | None = None,
) -> str:
    """构建本地离线盲测页面。

    - 若未传 ``rounds``，按单轮模式渲染 ``blind_manifest`` / ``answer_key`` / ``gemini_summary``（100% 兼容旧调用）。
    - 若传入 ``rounds``，每个元素为 ``{id, label, desc?, manifest, answer_key, gemini_summary?}``，
      页面顶部显示分轮切换标签，支持单独查看某轮或全部题目，并在揭晓区展示各轮分组统计与改前/改后对比。
    """
    if rounds:
        round_defs = rounds
    else:
        round_defs = [
            {
                "id": "default",
                "label": "全部盲测",
                "desc": "",
                "manifest": blind_manifest,
                "answer_key": answer_key,
                "gemini_summary": gemini_summary,
            }
        ]

    public_rounds: list[dict] = []
    public_pairs: list[dict] = []
    sealed_answer_pairs: list[dict] = []
    sealed_gemini_per_pair: list[dict] = []
    sealed_gemini_groups: dict[str, dict] = {}
    sealed_gemini_by_round: dict[str, dict | None] = {}

    global_idx = 0
    for rd in round_defs:
        rid = rd["id"]
        rd_pairs = _collect_public_pairs(rd["manifest"], round_id=rid, video_rel_prefix=video_rel_prefix)
        for item in rd_pairs:
            global_idx += 1
            item["global_index"] = global_idx
            public_pairs.append(item)
        public_rounds.append({
            "id": rid,
            "label": rd.get("label", rid),
            "desc": rd.get("desc", ""),
            "count": len(rd_pairs),
        })
        for kp in rd["answer_key"].get("pairs", []):
            kp_copy = dict(kp)
            kp_copy["round_id"] = rid
            sealed_answer_pairs.append(kp_copy)
        gs = rd.get("gemini_summary")
        sealed_gemini_by_round[rid] = gs
        if gs:
            for pp in gs.get("per_pair", []):
                pp_copy = dict(pp)
                pp_copy["round_id"] = rid
                sealed_gemini_per_pair.append(pp_copy)
            for gk, gv in (gs.get("group_summary") or {}).items():
                sealed_gemini_groups[gk] = gv

    active_round = default_round or (public_rounds[-1]["id"] if len(public_rounds) > 1 else public_rounds[0]["id"])

    sealed_payload = {
        "answer_key": {"pairs": sealed_answer_pairs},
        "gemini_summary": {
            "per_pair": sealed_gemini_per_pair,
            "group_summary": sealed_gemini_groups,
            "by_round": sealed_gemini_by_round,
        }
        if (sealed_gemini_per_pair or sealed_gemini_groups)
        else None,
    }
    public_rounds_json = json.dumps(public_rounds, ensure_ascii=False)
    public_json = json.dumps(public_pairs, ensure_ascii=False)
    sealed_b64 = _b64_json(sealed_payload)
    multi_round_flag = "true" if len(public_rounds) > 1 else "false"

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>{title}</title>
<style>
  :root {{
    --bg: #0b1120;
    --panel: #111827;
    --panel-2: #1e293b;
    --border: #334155;
    --text: #f1f5f9;
    --muted: #94a3b8;
    --accent: #38bdf8;
    --accent-2: #818cf8;
    --ok: #34d399;
    --warn: #fbbf24;
    --bad: #f87171;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font-family: "Microsoft YaHei", "PingFang SC", "Segoe UI", system-ui, sans-serif;
    line-height: 1.5;
  }}
  header {{
    position: sticky;
    top: 0;
    z-index: 40;
    background: rgba(11, 17, 32, 0.94);
    backdrop-filter: blur(8px);
    border-bottom: 1px solid var(--border);
    padding: 12px 20px;
  }}
  .header-inner {{
    max-width: 1400px;
    margin: 0 auto;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }}
  h1 {{ margin: 0; font-size: 19px; font-weight: 700; }}
  .subtitle {{ color: var(--muted); font-size: 13px; margin-top: 2px; }}
  .controls-top {{ display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }}
  .badge {{
    padding: 4px 10px;
    border-radius: 999px;
    background: var(--panel-2);
    border: 1px solid var(--border);
    font-size: 13px;
    color: var(--accent);
  }}
  button {{
    cursor: pointer;
    border: 1px solid var(--border);
    background: var(--panel-2);
    color: var(--text);
    border-radius: 8px;
    padding: 7px 14px;
    font-size: 13px;
    font-family: inherit;
    transition: background .15s, border-color .15s;
  }}
  button:hover {{ background: #273549; border-color: var(--accent); }}
  button.primary {{
    background: #0284c7;
    border-color: #38bdf8;
    color: #fff;
    font-weight: 600;
  }}
  button.primary:hover {{ background: #0369a1; }}
  button.danger {{ border-color: #7f1d1d; color: #fca5a5; }}
  button.danger:hover {{ background: #450a0a; }}
  .round-tabs {{
    max-width: 1400px;
    margin: 10px auto 0;
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }}
  .round-tab {{
    padding: 6px 14px;
    border-radius: 8px;
    font-size: 13px;
    background: var(--panel);
    border: 1px solid var(--border);
    color: #cbd5e1;
  }}
  .round-tab.active {{
    background: rgba(56, 189, 248, 0.2);
    border-color: var(--accent);
    color: #fff;
    font-weight: 700;
  }}
  .nav-pills {{
    max-width: 1400px;
    margin: 8px auto 0;
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }}
  .pill {{
    padding: 3px 9px;
    border-radius: 6px;
    font-size: 12px;
    background: var(--panel);
    border: 1px solid var(--border);
    color: var(--muted);
    text-decoration: none;
  }}
  .pill.done {{ border-color: var(--ok); color: var(--ok); background: rgba(52, 211, 153, 0.1); }}
  .pill.missing {{ border-color: var(--warn); color: var(--warn); }}
  main {{
    max-width: 1400px;
    margin: 18px auto 60px;
    padding: 0 20px;
  }}
  .intro-box {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 14px 18px;
    margin-bottom: 18px;
    font-size: 14px;
    color: #cbd5e1;
  }}
  .intro-box strong {{ color: var(--text); }}
  .round-banner {{
    background: rgba(30, 41, 59, 0.65);
    border-left: 4px solid var(--accent);
    border-radius: 8px;
    padding: 10px 14px;
    margin: 14px 0 14px;
    font-size: 13px;
    color: #e2e8f0;
  }}
  .pair-card {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 14px;
    padding: 18px;
    margin-bottom: 22px;
    scroll-margin-top: 152px;
  }}
  .pair-card.complete {{ border-color: #1e4b3c; }}
  .pair-head {{
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin-bottom: 12px;
  }}
  .pair-title {{ font-size: 16px; font-weight: 700; }}
  .pair-tools {{ display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }}
  .video-grid {{
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 14px;
    margin-bottom: 16px;
  }}
  .video-grid.solo-left {{ grid-template-columns: 1fr; }}
  .video-grid.solo-left .vcol-right {{ display: none; }}
  .video-grid.solo-right {{ grid-template-columns: 1fr; }}
  .video-grid.solo-right .vcol-left {{ display: none; }}
  @media (max-width: 960px) {{
    .video-grid {{ grid-template-columns: 1fr; }}
  }}
  .vcol {{
    background: #020617;
    border: 1px solid var(--border);
    border-radius: 10px;
    overflow: hidden;
  }}
  .vlabel {{
    padding: 7px 12px;
    font-size: 13px;
    font-weight: 600;
    background: var(--panel-2);
    border-bottom: 1px solid var(--border);
    display: flex;
    justify-content: space-between;
    align-items: center;
  }}
  video {{
    width: 100%;
    display: block;
    background: #000;
    max-height: 460px;
  }}
  .q-section {{
    background: rgba(30, 41, 59, 0.45);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 14px;
    display: grid;
    gap: 12px;
  }}
  .q-row {{ display: flex; flex-wrap: wrap; align-items: center; gap: 10px; }}
  .q-label {{ min-width: 170px; font-size: 14px; font-weight: 600; }}
  .radio-group {{ display: flex; gap: 8px; flex-wrap: wrap; }}
  .radio-btn {{
    padding: 6px 13px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--panel);
    color: #cbd5e1;
    font-size: 13px;
    cursor: pointer;
    user-select: none;
  }}
  .radio-btn.selected {{
    background: rgba(56, 189, 248, 0.22);
    border-color: var(--accent);
    color: #fff;
    font-weight: 600;
  }}
  .score-grid {{
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }}
  @media (max-width: 820px) {{
    .score-grid {{ grid-template-columns: 1fr; }}
  }}
  .score-box {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 10px 12px;
  }}
  .score-box h4 {{ margin: 0 0 8px; font-size: 13px; color: var(--accent); }}
  .scale-row {{
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin: 6px 0;
    font-size: 13px;
  }}
  .scale-btns {{ display: flex; gap: 5px; }}
  .scale-btn {{
    width: 30px;
    height: 28px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border-radius: 6px;
    font-size: 13px;
  }}
  .scale-btn.selected {{
    background: #4f46e5;
    border-color: #818cf8;
    color: #fff;
    font-weight: 700;
  }}
  textarea {{
    width: 100%;
    min-height: 46px;
    background: var(--panel);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 8px 10px;
    font-family: inherit;
    font-size: 13px;
    resize: vertical;
  }}
  #results-panel {{
    display: none;
    background: var(--panel);
    border: 2px solid var(--accent);
    border-radius: 14px;
    padding: 20px;
    margin-bottom: 24px;
  }}
  #results-panel.visible {{ display: block; }}
  .kpi-grid {{
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
    gap: 12px;
    margin: 14px 0 18px;
  }}
  .kpi-card {{
    background: var(--panel-2);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 12px 14px;
  }}
  .kpi-card.w10-highlight {{
    border-color: var(--ok);
  }}
  .kpi-card .k-title {{ font-size: 13px; color: var(--muted); }}
  .kpi-card .k-val {{ font-size: 24px; font-weight: 700; margin: 4px 0; color: var(--accent); }}
  .kpi-card .k-sub {{ font-size: 12px; color: #cbd5e1; }}
  table {{
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
    margin-top: 10px;
  }}
  th, td {{
    border: 1px solid var(--border);
    padding: 8px 10px;
    text-align: left;
    vertical-align: top;
  }}
  th {{ background: var(--panel-2); color: #e2e8f0; }}
  .tag-ok {{ color: var(--ok); font-weight: 700; }}
  .tag-miss {{ color: var(--warn); font-weight: 700; }}
  .tag-tie {{ color: var(--accent); font-weight: 700; }}
  .note-inline {{ font-size: 12px; color: var(--muted); }}
</style>
</head>
<body>
<header>
  <div class="header-inner">
    <div>
      <h1>{title}</h1>
      <div class="subtitle">纯本地离线页面（不上传任何数据）· 同字体同速度渲染 · 提交后揭晓真实标签与改前改后统计</div>
    </div>
    <div class="controls-top">
      <span class="badge" id="progress-badge">已完成 0 / 0</span>
      <button type="button" id="btn-submit" class="primary">提交评审并揭晓答案</button>
      <button type="button" id="btn-export" style="display:none;">导出结果 JSON</button>
      <button type="button" id="btn-reset" class="danger">清空重填</button>
    </div>
  </div>
  <div class="round-tabs" id="round-tabs" style="display:none;"></div>
  <div class="nav-pills" id="nav-pills"></div>
</header>

<main>
  <div class="intro-box">
    <strong>盲测说明：</strong>每组包含同一段游戏视频的两个弹幕版本（<strong>版本甲</strong> 与 <strong>版本乙</strong>），其中一版是该视频真实的 B 站观众弹幕，另一版是系统投放（或对照）弹幕，均采用完全相同的字体、字号与速度烧录。
    请观看每对视频并判断<strong>「哪版更像真人弹幕」</strong>，给两版的<strong>时机合理度（1–5）</strong>与<strong>内容相关度（1–5）</strong>打分，顺手记下明显出戏的弹幕。
    <span class="note-inline">提示：点「同步播放」会自动静音版本乙以避免双轨回声；所有回答自动缓存在本机浏览器；如有多轮标签，可只做某一轮或两轮都做后点「提交评审并揭晓答案」。</span>
  </div>

  <section id="results-panel"></section>
  <div id="pairs-container"></div>
</main>

<script>
const PUBLIC_ROUNDS = {public_rounds_json};
const PUBLIC_PAIRS = {public_json};
const MULTI_ROUND = {multi_round_flag};
const SEALED_B64 = "{sealed_b64}";
const STORAGE_KEY = "dmc_blindtest_state_v2";
const LEGACY_STORAGE_KEY = "dmc_w7a_blindtest_state_v1";

const GROUP_LABELS = {{
  "story_fixed": "W7a 改前 · 剧情固定弹幕（A 真人 vs B 合并轨锚点重投）",
  "formulaic_battle": "W7a 改前 · 公式化战斗弹幕（A 真人 vs B 旧规则包）",
  "formulaic_control_c": "W7a 随机下限对照（A 真人 vs C 随机时刻撒弹幕）",
  "w10_formulaic_battle": "W10 改后 · 公式化战斗弹幕（A 真人 vs B 调优后规则包）",
  "w10_story_eq": "W10 改后 · 剧情等密度热度筛选（A 真人 vs B 热度+独立性）"
}};

let activeRound = "{active_round}";
let state = loadState();
let submitted = false;

function loadState() {{
  try {{
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) return JSON.parse(raw);
    const legacy = localStorage.getItem(LEGACY_STORAGE_KEY);
    if (legacy) {{
      const parsed = JSON.parse(legacy);
      return {{ answers: parsed.answers || {{}}, submitted: false }};
    }}
  }} catch (e) {{}}
  return {{ answers: {{}}, submitted: false }};
}}

function saveState() {{
  try {{
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  }} catch (e) {{}}
}}

function decodeSealed() {{
  const bin = atob(SEALED_B64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return JSON.parse(new TextDecoder("utf-8").decode(bytes));
}}

function getAns(pid) {{
  if (!state.answers[pid]) {{
    state.answers[pid] = {{
      real_pick: "",
      left_timing: 0,
      left_content: 0,
      right_timing: 0,
      right_content: 0,
      note: ""
    }};
  }}
  return state.answers[pid];
}}

function isPairDone(pid) {{
  const a = getAns(pid);
  return Boolean(a.real_pick && a.left_timing && a.left_content && a.right_timing && a.right_content);
}}

function visiblePairs() {{
  if (!MULTI_ROUND || activeRound === "__all__") return PUBLIC_PAIRS;
  return PUBLIC_PAIRS.filter(p => p.round_id === activeRound);
}}

function renderRoundTabs() {{
  const tabsEl = document.getElementById("round-tabs");
  if (!MULTI_ROUND) {{
    tabsEl.style.display = "none";
    return;
  }}
  tabsEl.style.display = "flex";
  tabsEl.innerHTML = "";

  const tabSpecs = [
    ...PUBLIC_ROUNDS.map(r => ({{
      id: r.id,
      label: r.label,
      done: PUBLIC_PAIRS.filter(p => p.round_id === r.id && isPairDone(p.pair_id)).length,
      total: r.count
    }})),
    {{
      id: "__all__",
      label: `全部对比（${{PUBLIC_PAIRS.length}} 组）`,
      done: PUBLIC_PAIRS.filter(p => isPairDone(p.pair_id)).length,
      total: PUBLIC_PAIRS.length
    }}
  ];

  for (const ts of tabSpecs) {{
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "round-tab" + (activeRound === ts.id ? " active" : "");
    btn.textContent = `${{ts.label}} · ${{ts.done}}/${{ts.total}}`;
    btn.onclick = () => {{
      activeRound = ts.id;
      renderPairs();
      window.scrollTo({{ top: 0, behavior: "smooth" }});
    }};
    tabsEl.appendChild(btn);
  }}
}}

function updateProgress() {{
  const vis = visiblePairs();
  let doneVis = 0;
  const pillsEl = document.getElementById("nav-pills");
  pillsEl.innerHTML = "";
  for (const p of vis) {{
    const ok = isPairDone(p.pair_id);
    if (ok) doneVis++;
    const a = document.createElement("a");
    a.href = "#card-" + p.pair_id;
    a.className = "pill" + (ok ? " done" : "");
    a.textContent = (ok ? "✓ " : "") + p.pair_id;
    pillsEl.appendChild(a);
    const card = document.getElementById("card-" + p.pair_id);
    if (card) card.classList.toggle("complete", ok);
  }}
  const doneAll = PUBLIC_PAIRS.filter(p => isPairDone(p.pair_id)).length;
  document.getElementById("progress-badge").textContent = MULTI_ROUND && activeRound !== "__all__"
    ? `本轮已完成 ${{doneVis}} / ${{vis.length}}（总 ${{doneAll}}/${{PUBLIC_PAIRS.length}}）`
    : `已完成 ${{doneAll}} / ${{PUBLIC_PAIRS.length}}`;
  renderRoundTabs();
}}

function makeScale(pid, field, labelText) {{
  const row = document.createElement("div");
  row.className = "scale-row";
  const lbl = document.createElement("span");
  lbl.textContent = labelText;
  const btns = document.createElement("div");
  btns.className = "scale-btns";
  const ans = getAns(pid);
  for (let v = 1; v <= 5; v++) {{
    const b = document.createElement("button");
    b.type = "button";
    b.className = "scale-btn" + (ans[field] === v ? " selected" : "");
    b.textContent = String(v);
    b.onclick = () => {{
      ans[field] = v;
      saveState();
      btns.querySelectorAll("button").forEach((x, idx) => x.classList.toggle("selected", idx + 1 === v));
      updateProgress();
    }};
    btns.appendChild(b);
  }}
  row.appendChild(lbl);
  row.appendChild(btns);
  return row;
}}

function renderPairs() {{
  const container = document.getElementById("pairs-container");
  container.innerHTML = "";
  const vis = visiblePairs();
  const roundMetaById = Object.fromEntries(PUBLIC_ROUNDS.map(r => [r.id, r]));
  let lastRound = null;

  for (const p of vis) {{
    if (MULTI_ROUND && p.round_id !== lastRound) {{
      lastRound = p.round_id;
      const rm = roundMetaById[p.round_id];
      if (rm) {{
        const banner = document.createElement("div");
        banner.className = "round-banner";
        banner.innerHTML = `<strong>${{rm.label}}</strong>${{rm.desc ? " — " + rm.desc : ""}}`;
        container.appendChild(banner);
      }}
    }}

    const ans = getAns(p.pair_id);
    const card = document.createElement("section");
    card.className = "pair-card";
    card.id = "card-" + p.pair_id;

    card.innerHTML = `
      <div class="pair-head">
        <div class="pair-title">盲测编号 ${{p.pair_id}} <span class="note-inline">（本轮第 ${{p.index}} 组 · 约 ${{Math.round(p.duration_s)}} 秒）</span></div>
        <div class="pair-tools">
          <button type="button" data-act="sync-toggle">▶ 同步播放 / 暂停</button>
          <button type="button" data-act="restart">↺ 同时重播</button>
          <button type="button" data-act="view-both">并排</button>
          <button type="button" data-act="view-left">单看甲</button>
          <button type="button" data-act="view-right">单看乙</button>
        </div>
      </div>
      <div class="video-grid" data-grid>
        <div class="vcol vcol-left">
          <div class="vlabel"><span>版本甲</span><span class="note-inline">${{p.left_clip_id}}</span></div>
          <video controls preload="metadata" playsinline data-vid="left" src="${{p.left_src}}"></video>
        </div>
        <div class="vcol vcol-right">
          <div class="vlabel"><span>版本乙</span><span class="note-inline">${{p.right_clip_id}}</span></div>
          <video controls preload="metadata" playsinline data-vid="right" src="${{p.right_src}}"></video>
        </div>
      </div>
    `;

    const grid = card.querySelector("[data-grid]");
    const vL = card.querySelector('video[data-vid="left"]');
    const vR = card.querySelector('video[data-vid="right"]');

    card.querySelector('[data-act="sync-toggle"]').onclick = () => {{
      if (vL.paused && vR.paused) {{
        vR.muted = true;
        vL.muted = false;
        const t = vL.currentTime;
        vR.currentTime = t;
        vL.play().catch(() => {{}});
        vR.play().catch(() => {{}});
      }} else {{
        vL.pause();
        vR.pause();
      }}
    }};
    card.querySelector('[data-act="restart"]').onclick = () => {{
      vR.muted = true;
      vL.muted = false;
      vL.currentTime = 0;
      vR.currentTime = 0;
      vL.play().catch(() => {{}});
      vR.play().catch(() => {{}});
    }};
    card.querySelector('[data-act="view-both"]').onclick = () => {{
      grid.classList.remove("solo-left", "solo-right");
    }};
    card.querySelector('[data-act="view-left"]').onclick = () => {{
      grid.classList.add("solo-left");
      grid.classList.remove("solo-right");
      vR.pause();
      vL.muted = false;
    }};
    card.querySelector('[data-act="view-right"]').onclick = () => {{
      grid.classList.add("solo-right");
      grid.classList.remove("solo-left");
      vL.pause();
      vR.muted = false;
    }};

    const qSec = document.createElement("div");
    qSec.className = "q-section";

    const row1 = document.createElement("div");
    row1.className = "q-row";
    row1.innerHTML = `<div class="q-label">1. 哪版是真人弹幕？</div>`;
    const rg = document.createElement("div");
    rg.className = "radio-group";
    const opts = [
      ["left", "版本甲是真人"],
      ["right", "版本乙是真人"],
      ["unsure", "完全分不出（像五五开）"]
    ];
    for (const [val, text] of opts) {{
      const btn = document.createElement("div");
      btn.className = "radio-btn" + (ans.real_pick === val ? " selected" : "");
      btn.textContent = text;
      btn.onclick = () => {{
        ans.real_pick = val;
        saveState();
        rg.querySelectorAll(".radio-btn").forEach(el => el.classList.remove("selected"));
        btn.classList.add("selected");
        updateProgress();
      }};
      rg.appendChild(btn);
    }}
    row1.appendChild(rg);
    qSec.appendChild(row1);

    const sGrid = document.createElement("div");
    sGrid.className = "score-grid";

    const boxL = document.createElement("div");
    boxL.className = "score-box";
    boxL.innerHTML = `<h4>2A. 版本甲评分（1=很差，5=很自然）</h4>`;
    boxL.appendChild(makeScale(p.pair_id, "left_timing", "时机合理度"));
    boxL.appendChild(makeScale(p.pair_id, "left_content", "内容相关度"));

    const boxR = document.createElement("div");
    boxR.className = "score-box";
    boxR.innerHTML = `<h4>2B. 版本乙评分（1=很差，5=很自然）</h4>`;
    boxR.appendChild(makeScale(p.pair_id, "right_timing", "时机合理度"));
    boxR.appendChild(makeScale(p.pair_id, "right_content", "内容相关度"));

    sGrid.appendChild(boxL);
    sGrid.appendChild(boxR);
    qSec.appendChild(sGrid);

    const noteWrap = document.createElement("div");
    const ta = document.createElement("textarea");
    ta.placeholder = "3. 备注（选填）：有没有明显不合时宜/像机器人的弹幕？例如「甲 18s 某某弹幕提前剧透 / 乙弹幕太少」";
    ta.value = ans.note || "";
    ta.oninput = () => {{
      ans.note = ta.value;
      saveState();
    }};
    noteWrap.appendChild(ta);
    qSec.appendChild(noteWrap);

    card.appendChild(qSec);
    container.appendChild(card);
  }}
  updateProgress();
}}

function avg(arr) {{
  if (!arr.length) return "-";
  return (arr.reduce((a, b) => a + b, 0) / arr.length).toFixed(2);
}}

function revealResults(forcePartial = false) {{
  const vis = visiblePairs();
  const missingVis = vis.filter(p => !isPairDone(p.pair_id));
  if (missingVis.length > 0 && !forcePartial) {{
    const ok = confirm(`当前视图还有 ${{missingVis.length}} 组未填完（${{missingVis.map(m => m.pair_id).join(", ")}}）。\n点击「确定」仍立即揭晓已填题目的答案与统计；点击「取消」返回继续填写。`);
    if (!ok) {{
      const el = document.getElementById("card-" + missingVis[0].pair_id);
      if (el) el.scrollIntoView({{ behavior: "smooth" }});
      return;
    }}
  }}

  submitted = true;
  state.submitted = true;
  saveState();

  const sealed = decodeSealed();
  const keyPairs = sealed.answer_key.pairs || [];
  const keyById = Object.fromEntries(keyPairs.map(x => [x.pair_id, x]));
  const gemSum = sealed.gemini_summary || null;
  const gemByPair = gemSum ? Object.fromEntries((gemSum.per_pair || []).map(x => [x.pair_id, x])) : {{}};

  const groups = {{}};
  const groupOrder = [];
  const rowsHtml = [];

  for (const p of PUBLIC_PAIRS) {{
    const k = keyById[p.pair_id];
    const a = getAns(p.pair_id);
    const grp = k.group;
    if (!groups[grp]) {{
      groupOrder.push(grp);
      groups[grp] = {{
        answered: 0, strictCorrect: 0, softScoreSum: 0, unsure: 0,
        scores: {{ A: {{ t: [], c: [] }}, B: {{ t: [], c: [] }}, C: {{ t: [], c: [] }} }}
      }};
    }}
    const g = groups[grp];
    const realSide = k.left_version === "A" ? "left" : "right";
    const leftVer = k.left_version;
    const rightVer = k.right_version;

    let verdictHtml = '<span class="note-inline">未答</span>';
    if (a.real_pick) {{
      g.answered++;
      if (a.real_pick === realSide) {{
        g.strictCorrect++;
        g.softScoreSum += 1.0;
        verdictHtml = '<span class="tag-ok">识破真版</span>';
      }} else if (a.real_pick === "unsure") {{
        g.unsure++;
        g.softScoreSum += 0.5;
        verdictHtml = '<span class="tag-tie">分不出（理想）</span>';
      }} else {{
        verdictHtml = '<span class="tag-miss">误认系统版为真</span>';
      }}
    }}
    if (a.left_timing) g.scores[leftVer].t.push(a.left_timing);
    if (a.left_content) g.scores[leftVer].c.push(a.left_content);
    if (a.right_timing) g.scores[rightVer].t.push(a.right_timing);
    if (a.right_content) g.scores[rightVer].c.push(a.right_content);

    const gemP = gemByPair[p.pair_id];
    const gemAcc = gemP && gemP.identification_accuracy !== null
      ? `${{(gemP.identification_accuracy * 100).toFixed(0)}}% (${{gemP.correct_real_picks}}/${{gemP.trials_valid}})`
      : "-";

    const pickMap = {{ left: "版本甲", right: "版本乙", unsure: "分不出", "": "-" }};
    const refTag = k.w7a_ref_pair_id ? ` <span class="note-inline">（对照 ${{k.w7a_ref_pair_id}}）</span>` : "";
    rowsHtml.push(`
      <tr>
        <td><strong>${{p.pair_id}}</strong>${{refTag}}<br><span class="note-inline">${{grp}}</span></td>
        <td>${{k.label || ""}}<br><span class="note-inline">${{k.source_bvid || ""}} [${{(k.clip_range_s||[]).join("s–")}}s]</span></td>
        <td>甲 = <strong>${{leftVer}}</strong>（${{k.left_dm_count ?? "?"}}条）<br>乙 = <strong>${{rightVer}}</strong>（${{k.right_dm_count ?? "?"}}条）</td>
        <td>${{pickMap[a.real_pick]}}<br>${{verdictHtml}}</td>
        <td>甲：时 ${{a.left_timing || "-"}} / 容 ${{a.left_content || "-"}}<br>乙：时 ${{a.right_timing || "-"}} / 容 ${{a.right_content || "-"}}</td>
        <td>${{gemAcc}}</td>
        <td>${{(a.note || "").replace(/</g, "&lt;")}}</td>
      </tr>
    `);
  }}

  const preferredOrder = [
    "w10_formulaic_battle",
    "formulaic_battle",
    "w10_story_eq",
    "story_fixed",
    "formulaic_control_c"
  ];
  const orderedGroups = [
    ...preferredOrder.filter(g => groups[g]),
    ...groupOrder.filter(g => !preferredOrder.includes(g))
  ];

  const kpiCards = [];
  for (const grp of orderedGroups) {{
    const g = groups[grp];
    if (!g) continue;
    const altVer = grp === "formulaic_control_c" ? "C" : "B";
    const softRate = g.answered ? ((g.softScoreSum / g.answered) * 100).toFixed(1) + "%" : "-";
    const strictRate = g.answered ? ((g.strictCorrect / g.answered) * 100).toFixed(1) + "%" : "-";
    const gemG = gemSum && gemSum.group_summary ? gemSum.group_summary[grp] : null;
    const gemStr = gemG && gemG.identification_accuracy !== null
      ? `Gemini 辨真率 ${{(gemG.identification_accuracy * 100).toFixed(1)}}% | A(${{gemG.scores_by_version?.A?.timing_avg ?? "-"}}/${{gemG.scores_by_version?.A?.content_avg ?? "-"}}) vs ${{altVer}}(${{gemG.scores_by_version?.[altVer]?.timing_avg ?? "-"}}/${{gemG.scores_by_version?.[altVer]?.content_avg ?? "-"}})`
      : "无模型对照数据";
    const hiCls = grp.startsWith("w10_") ? " w10-highlight" : "";
    kpiCards.push(`
      <div class="kpi-card${{hiCls}}">
        <div class="k-title">${{GROUP_LABELS[grp] || grp}}</div>
        <div class="k-val">辨真率 ${{softRate}}</div>
        <div class="k-sub">
          严格识破 ${{strictRate}}（${{g.strictCorrect}}/${{g.answered}}，分不出 ${{g.unsure}}）<br>
          你的均分 — A真版：时机 <strong>${{avg(g.scores.A.t)}}</strong> / 内容 <strong>${{avg(g.scores.A.c)}}</strong><br>
          你的均分 — ${{altVer}}版：时机 <strong>${{avg(g.scores[altVer].t)}}</strong> / 内容 <strong>${{avg(g.scores[altVer].c)}}</strong><br>
          <span class="note-inline">${{gemStr}}</span>
        </div>
      </div>
    `);
  }}

  const panel = document.getElementById("results-panel");
  panel.innerHTML = `
    <h2 style="margin:0 0 6px;">盲测揭晓与统计汇总</h2>
    <div class="note-inline">辨真率定义：识破真版计 1、分不出计 0.5、误认系统版计 0；<strong>50% 代表产品与真人弹幕真假难分（越接近 50% 越好）</strong>；C 版下限对照越接近 100% 越说明评审区分力有效。</div>
    <div class="kpi-grid">${{kpiCards.join("")}}</div>
    <table>
      <thead>
        <tr>
          <th>盲测编号</th>
          <th>片段来源</th>
          <th>真实标签（弹幕数）</th>
          <th>你的判断</th>
          <th>你的打分（时/容）</th>
          <th>Gemini 辨真率</th>
          <th>你的备注</th>
        </tr>
      </thead>
      <tbody>${{rowsHtml.join("")}}</tbody>
    </table>
  `;
  panel.classList.add("visible");
  document.getElementById("btn-export").style.display = "inline-block";
  panel.scrollIntoView({{ behavior: "smooth" }});
}}

document.getElementById("btn-submit").onclick = () => revealResults(false);
document.getElementById("btn-reset").onclick = () => {{
  if (!confirm("确定清空所有已填评分并隐藏答案吗？")) return;
  state = {{ answers: {{}}, submitted: false }};
  submitted = false;
  saveState();
  document.getElementById("results-panel").classList.remove("visible");
  document.getElementById("btn-export").style.display = "none";
  renderPairs();
}};
document.getElementById("btn-export").onclick = () => {{
  const sealed = decodeSealed();
  const exportObj = {{
    exported_at: new Date().toISOString(),
    answers: state.answers,
    answer_key_pairs: sealed.answer_key.pairs
  }};
  const blob = new Blob([JSON.stringify(exportObj, null, 2)], {{ type: "application/json;charset=utf-8" }});
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = "blindtest_human_result.json";
  a.click();
  URL.revokeObjectURL(url);
}};

renderPairs();
if (state.submitted) {{
  revealResults(true);
}}
</script>
</body>
</html>
"""


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="生成本地离线盲测人工评审 HTML 页面（支持单轮与多轮对比）")
    ap.add_argument("--manifest", type=Path, required=True)
    ap.add_argument("--answer-key", type=Path, required=True)
    ap.add_argument("--gemini-summary", type=Path)
    ap.add_argument("--round-id", default="w7a", help="主轮次 ID（仅在启用 --extra-round 时显示）")
    ap.add_argument("--round-label", default="第一轮 · W7a 改前基线", help="主轮次标签")
    ap.add_argument("--round-desc", default="", help="主轮次说明")
    ap.add_argument(
        "--extra-round",
        action="append",
        default=[],
        help="追加对比轮次 JSON 配置文件路径（含 id/label/desc/manifest/answer_key/gemini_summary）",
    )
    ap.add_argument("--title", default="弹幕伴玩 · 盲测人工评审页")
    ap.add_argument("-o", "--output", type=Path, required=True)
    ap.add_argument("--video-prefix", default="videos/")
    args = ap.parse_args(argv)

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    answer_key = json.loads(args.answer_key.read_text(encoding="utf-8"))
    gemini = (
        json.loads(args.gemini_summary.read_text(encoding="utf-8"))
        if args.gemini_summary and args.gemini_summary.exists()
        else None
    )

    rounds = None
    if args.extra_round:
        rounds = [
            {
                "id": args.round_id,
                "label": args.round_label,
                "desc": args.round_desc,
                "manifest": manifest,
                "answer_key": answer_key,
                "gemini_summary": gemini,
            }
        ]
        for cfg_path_str in args.extra_round:
            spec = json.loads(Path(cfg_path_str).read_text(encoding="utf-8"))
            rounds.append({
                "id": spec["id"],
                "label": spec["label"],
                "desc": spec.get("desc", ""),
                "manifest": json.loads(Path(spec["manifest"]).read_text(encoding="utf-8")),
                "answer_key": json.loads(Path(spec["answer_key"]).read_text(encoding="utf-8")),
                "gemini_summary": (
                    json.loads(Path(spec["gemini_summary"]).read_text(encoding="utf-8"))
                    if spec.get("gemini_summary") and Path(spec["gemini_summary"]).exists()
                    else None
                ),
            })

    html = build_blindtest_html(
        manifest,
        answer_key,
        gemini,
        title=args.title,
        video_rel_prefix=args.video_prefix,
        rounds=rounds,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(html, encoding="utf-8")
    print(f"Wrote local blindtest HTML: {args.output} ({len(html)} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
