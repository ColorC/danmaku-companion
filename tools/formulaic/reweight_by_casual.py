#!/usr/bin/env python3
"""R2：按普通玩家实打语料调整方舟公式化规则的弹幕权重。

业主 12-04：「没有点打的菜的吗？……感觉有点歪」。原挖掘语料几乎全是首杀/纪录/攻略视频，观众说的话偏向
「见证历史」「好轴」「吓哭了」；普通玩家实打视频里观众说的是「哈哈」「危」「寄」「天才（反讽）」「下饭」。

做法（确定性，不调模型）：
1. 用 mine_formulaic.py 把原语料与 data/corpus_casual 一起挖，得到每个模板在两份语料里的条数（corpora 字段）。
2. 每个模板的调整系数 = sqrt((普通玩家语料里的占比 + s) / (原语料方舟视频里的占比 + s))，夹在 [0.5, 2.0]；
   s 是 2 条/普通玩家语料总量的平滑。两份语料合计少于 MIN_EVIDENCE 条的模板不动；
   要上调（系数 > 1）还得在 >= 2 个普通玩家视频里出现，免得一个视频的口头禅被放大。
3. 规则里每条弹幕按 mine_formulaic.normalize 得到模板，乘上系数。
4. 普通玩家视频里齐刷、原规则里没有、且语义与某条规则的触发画面直接对得上的几条，按原文加进对应规则的
   第一个弹幕池（CASUAL_ADDITIONS，每条写明齐刷证据）。

一次性操作：manifest.json 里写入 reweight 记录，已有记录时拒绝重复执行（--force 覆盖）。
"""
from __future__ import annotations

import argparse
import json
import math
import statistics
import sys
from pathlib import Path

from tools.formulaic.mine_formulaic import build_alias_re, load_aliases, normalize

MIN_EVIDENCE = 5
FACTOR_MIN, FACTOR_MAX = 0.5, 2.0
CASUAL = "corpus_casual"

# (规则 id, 原文, 依据)。原文逐字取自普通玩家实打视频弹幕；依据里的齐刷数据来自 R2 挖掘（6 秒内 >=3 个不同观众）。
CASUAL_ADDITIONS = [
    ("ak_battle_life_leak", "危", "普通玩家语料 96 条 / 4 个视频，3 个视频齐刷；出现在漏怪、兽群压线前后"),
    ("ak_battle_life_leak", "寄", "普通玩家语料 26 条 / 3 个视频，2 个视频齐刷；与「要漏」「别啊」同屏"),
    ("ak_battle_mission_failed", "寄", "同上；行动失败是「寄」的本义"),
    ("ak_battle_mission_failed", "下饭", "普通玩家语料 16 条 / 3 个视频；伴随「够下饭」「把下饭打在公屏上」"),
    ("ak_battle_operator_wipe_burst", "天才", "普通玩家语料 95 条，单次最多 21 人齐刷；干员被秒/站位失误时的反讽（「迫不及待die」「早死早再部署」）"),
    ("ak_is_emergency_panic", "已经开始笑了", "普通玩家语料 48 条 / 3 个视频，单次 11 人齐刷；紧急兽群开局、预感要翻车"),
]


def template_factors(templates: list[dict]) -> dict[str, dict]:
    tot_e = sum(t["games"].get("arknights", 0) - t["corpora"].get(CASUAL, 0) for t in templates)
    tot_c = sum(t["corpora"].get(CASUAL, 0) for t in templates)
    if tot_e <= 0 or tot_c <= 0:
        raise SystemExit("templates.json 里缺原语料或普通玩家语料（corpora 字段），先用 mine_formulaic.py 两份 --corpus 重跑")
    s = 2.0 / tot_c
    out = {}
    for t in templates:
        e = t["games"].get("arknights", 0) - t["corpora"].get(CASUAL, 0)
        c = t["corpora"].get(CASUAL, 0)
        if e + c < MIN_EVIDENCE:
            continue
        f = math.sqrt((c / tot_c + s) / (e / tot_e + s))
        if f > 1.0 and t.get("df_by_corpus", {}).get(CASUAL, 0) < 2:
            f = 1.0
        f = min(FACTOR_MAX, max(FACTOR_MIN, f))
        out[t["template"]] = {"factor": round(f, 3), "elite": e, "casual": c}
    return out


def _iter_choices(obj):
    if isinstance(obj, dict):
        if "text" in obj and "weight" in obj:
            yield obj
        for v in obj.values():
            yield from _iter_choices(v)
    elif isinstance(obj, list):
        for v in obj:
            yield from _iter_choices(v)


def reweight_rules(rules: list[dict], factors: dict[str, dict], alias_re) -> dict:
    changed: dict[str, dict] = {}
    for c in _iter_choices(rules):
        f = factors.get(normalize(c["text"], alias_re))
        if not f or abs(f["factor"] - 1.0) < 0.05:
            continue
        old = c["weight"]
        c["weight"] = round(old * f["factor"], 2)
        e = changed.setdefault(normalize(c["text"], alias_re), {**f, "choices": 0})
        e["choices"] += 1
    return changed


def add_casual_lines(rules: list[dict]) -> list[dict]:
    by_id = {r["id"]: r for r in rules}
    added = []
    for rid, text, why in CASUAL_ADDITIONS:
        r = by_id.get(rid)
        if r is None:
            raise SystemExit(f"规则 {rid} 不存在")
        pool = next(a for a in r["actions"] if a.get("kind") == "danmaku_pool")
        if any(c["text"] == text for c in pool["choices"]):
            continue
        tmpl = pool["choices"][0]
        w = round(statistics.median(c["weight"] for c in pool["choices"]), 2)
        pool["choices"].append({**tmpl, "text": text, "weight": w})
        prov = r.setdefault("provenance", {})
        prov.setdefault("segments", []).append(f"R2 普通玩家实打语料：「{text}」——{why}")
        added.append({"rule": rid, "text": text, "weight": w, "why": why})
    return added


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--templates", type=Path, required=True, help="两份语料一起挖出的 templates.json")
    ap.add_argument("--aliases", type=Path, required=True)
    ap.add_argument("--pack", type=Path, default=Path("examples/formulaic-arknights"))
    ap.add_argument("--report-out", type=Path)
    ap.add_argument("--force", action="store_true")
    a = ap.parse_args(argv)

    manifest_path = a.pack / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("reweight") and not a.force:
        print("已按普通玩家语料调过权重（manifest.reweight），不重复执行；要重来先 git checkout 规则再加 --force", file=sys.stderr)
        return 1

    data = json.loads(a.templates.read_text(encoding="utf-8"))
    factors = template_factors(data["templates"])
    alias_re = build_alias_re(load_aliases(a.aliases))
    rules_path = a.pack / "rules.json"
    rules = json.loads(rules_path.read_text(encoding="utf-8"))
    changed = reweight_rules(rules, factors, alias_re)
    added = add_casual_lines(rules)
    rules_path.write_text(json.dumps(rules, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")

    casual_videos = sorted({v.split("/")[0] for v, m in data["videos"].items() if m.get("corpus") == CASUAL})
    manifest["reweight"] = {
        "by": "R2 tools/formulaic/reweight_by_casual.py",
        "casual_videos": casual_videos,
        "rule": f"factor = sqrt(casual share / elite share), clamp [{FACTOR_MIN}, {FACTOR_MAX}], min evidence {MIN_EVIDENCE}",
        "templates_changed": len(changed),
        "lines_added": len(added),
    }
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
    report = {"changed": changed, "added": added, "casual_videos": casual_videos}
    if a.report_out:
        a.report_out.write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding="utf-8")
    ups = sorted(((k, v) for k, v in changed.items() if v["factor"] > 1), key=lambda x: -x[1]["factor"])
    downs = sorted(((k, v) for k, v in changed.items() if v["factor"] < 1), key=lambda x: x[1]["factor"])
    print(f"templates changed={len(changed)} (up {len(ups)}, down {len(downs)}), lines added={len(added)}")
    print("up:", [(k, v["factor"], v["choices"]) for k, v in ups])
    print("down:", [(k, v["factor"], v["choices"]) for k, v in downs])
    return 0


if __name__ == "__main__":
    sys.exit(main())
