#!/usr/bin/env python3
"""W12 实体梗池构建器：从已有非留出真实弹幕语料按干员与关卡提取、过滤并输出通用命名池 JSON。

硬约束：
1. 100% 逐字取自已有真实弹幕，严禁让模型编造或改写弹幕。
2. 默认严格排除 3 个留出盲测视频（BV1dMhGzWEsQ / BV1kjAUeTELS / BV1UK411J72f），杜绝数据泄露。
3. 语料不够（过滤后去重条数 < min_pool_size）的实体不建池，宁缺毋滥。
4. 防跨实体污染：干员 X 的独立梗池自动剔除同时提及另一干员 Y != X 或特定视频/肉鸽局外词的弹幕。
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import math
import re
import sys
import time
import urllib.request
from pathlib import Path

from tools.blindtest.gemini_judge import load_api_key
from tools.filter_danmaku import apply_rule_filter
from tools.formulaic.entity_catalog import (
    DEFAULT_EXCLUDED_BVIDS,
    alias_matches_text,
    load_corpus_danmaku,
)
from tools.formulaic.peaks import is_meta_noise, is_pool_eligible, normalize_danmaku

# 明显属于特定肉鸽/单视频/局外元讨论、不应混入通用战斗干员池的过滤词
BATTLE_POOL_BAN_SUBSTRINGS = (
    "肉鸽", "藏品", "源石锭", "希望", "萨卡兹", "水月", "界园", "傀影", "银凇",
    "N15", "n15", "N18", "n18", "五结局", "二结局", "三结局", "四结局", "坎诺特",
    "通宝", "热水壶", "血脉之辩", "不期而遇", "英雄无名", "预备干员", "预备", "蓝图",
    "830", "920", "7940", "2019", "19年", "2024", "2025", "2026", "三年后",
    "菈玛莲", "白垩", "阿莱克", "崩铁", "绝区零", "终末地", "原神", "音律联觉",
    "首杀", "登顶", "平民", "低配", "高配", "抄作业", "攻略", "解说", "芯片本",
    "精二", "专三", "潜能", "满潜", "皮肤", "卸载", "抽卡", "歪了", "保底",
    "视频", "弹幕", "up", "UP", "老师", "前排", "二刷", "三刷", "考古", "三连",
    "关注", "点赞", "收藏", "投币", "剪辑", "封面", "标题", "合集", "录播",
    "bgm", "BGM", "配音", "中配", "日配", "声优", "剧情", "主线", "刀子", "泪目",
    "死了", "复活", "皮肤", "模组", "技能书", "理智", "基建", "宿舍", "合约",
)

# 关卡池同样排除纯局外元评论，但允许关卡相关机制/敌方名讨论
STAGE_POOL_BAN_SUBSTRINGS = (
    "视频", "弹幕", "up", "UP", "老师", "前排", "二刷", "三刷", "考古", "三连",
    "关注", "点赞", "收藏", "投币", "剪辑", "封面", "标题", "合集", "录播",
    "bgm", "BGM", "卸载", "崩铁", "原神", "音律联觉", "抄作业", "攻略", "解说",
    "2019", "19年", "2024", "2025", "2026", "芯片本", "精二",
    "830", "920", "7940", "620", "840", "首杀", "登顶",
    "以为在打", "堪比", "的感觉", "似的",
)

# 过滤依赖单局随机数值的过细描述（避免与玩家实际画面数字矛盾）
HYPER_SPECIFIC_NUM_RE = re.compile(r"(?:\d{2,}费|\+\d费|第[二三四五六七八九十]次回|[二三四五六七八九十]次技能|一千血|56费)")

# 特定关卡号或危机合约名用于防止跨关卡污染干员通用池
SPECIFIC_STAGE_MARKERS = (
    "H15-4", "h15-4", "15-4", "JT8-3", "jt8-3", "8-3", "14-1", "1-7",
    "弧光作战", "涤墨作战", "净罪作战", "荒废工厂", "利刃行动", "破碎大道",
    "H15", "h15", "JT8", "jt8",
)


def _has_stage_marker(text: str) -> bool:
    return any(m in text for m in SPECIFIC_STAGE_MARKERS)


# ---- R2：干员独有性（跨干员频次，类似 IDF）----
# 业主：「可爱什么的很通用唉，难不成看到所有干员都可爱吗」。把句子里任何干员名/别名换成 <X>、去掉语气词与
# 程度副词得到模板，在「只提到一个干员」的全部候选弹幕上统计跨干员频次（出现过它的不同干员数）：
#   1. 整句模板在 >= GENERIC_MIN_OPERATORS 个干员里出现：名字换谁都成立（X可爱 / X yyds / 懂了X / X天下第一）；
#   2. 去掉名字后剩下的每个二字片段都在 >= GENERIC_ALL_UNITS_MIN 个干员里出现：句子没有任何只属于这个干员的内容
#      （带X / 可以用X / X不行 / 太帅了X）；
#   3. 含一个极常见的评价片段（>= 候选干员数的 8%，如「可爱」「技能」「可以」），其余片段也都不是独有的（>= 2 个干员）
#      （她是麦麦她很可爱 / 小阿米娅也好可爱 / X三技能可以的）。
# 只喊名字/外号（模板只剩 <X>）保留：喊外号本身就是这个干员独有的。剩下的是技能、机制、梗、外号、强度定位类内容
# （伊内丝铺地板 / 风笛这能活？ / 齐神又走了 / 小刻啥都吃）。
GENERIC_MIN_OPERATORS = 3
GENERIC_ALL_UNITS_MIN = 6
GENERIC_HIGH_SHARE = 0.08
_TPL_FILLER_RE = re.compile(r"[啊呀吖吧呢哦噢哇捏嘛啦了的诶欸嘿哟呐真太好超最很也就是还又都我们的这那个~～!！?？。，,.、…：:—\-_\s]+")
_TPL_REPEAT_RE = re.compile(r"(.+?)\1+")


def operator_template(text: str, alias_terms: list[str]) -> str:
    """干员名/别名 -> <X>，去语气词与程度副词、折叠重复，得到跨干员可比的模板。alias_terms 须长名在前。"""
    s = normalize_danmaku(text)
    for t in alias_terms:
        if t and alias_matches_text(t, s):
            if t.isascii():
                s = re.sub(rf"(?<![A-Za-z0-9]){re.escape(t.lower())}(?![A-Za-z0-9])", "\x00", s, flags=re.IGNORECASE)
            else:
                s = s.replace(t.lower(), "\x00")
    s = re.sub(r"\x00+", "\x00", s)
    parts = [_TPL_REPEAT_RE.sub(r"\1", _TPL_FILLER_RE.sub("", p)) for p in s.split("\x00")]
    return "<X>".join(parts)


def template_units(tpl: str) -> set[str]:
    """名字以外的内容片段：每段的二字片段；只有一个字的段取这个字。"""
    out: set[str] = set()
    for seg in tpl.split("<X>"):
        if len(seg) == 1:
            out.add(seg)
        out.update(seg[i : i + 2] for i in range(len(seg) - 1))
    return out


def all_alias_terms(op_matchers: dict[str, list[str]]) -> list[str]:
    return sorted({t for terms in op_matchers.values() for t in terms}, key=len, reverse=True)


class GenericityModel:
    """op_texts: 干员 -> 只提到该干员的候选弹幕。统计模板与片段各出现在多少个不同干员里。"""

    def __init__(self, op_texts: dict[str, list[str]], alias_terms: list[str], *,
                 min_operators: int = GENERIC_MIN_OPERATORS, all_units_min: int = GENERIC_ALL_UNITS_MIN,
                 high_share: float = GENERIC_HIGH_SHARE):
        self.alias_terms = alias_terms
        self.min_operators = min_operators
        self.all_units_min = all_units_min
        self.tpl_df: dict[str, set[str]] = {}
        self.unit_df: dict[str, set[str]] = {}
        for op, texts in op_texts.items():
            for t in texts:
                tpl = operator_template(t, alias_terms)
                self.tpl_df.setdefault(tpl, set()).add(op)
                for u in template_units(tpl):
                    self.unit_df.setdefault(u, set()).add(op)
        self.high = max(8, round(high_share * max(1, len(op_texts))))

    def reason(self, text: str) -> str | None:
        """通用则返回命中的判据（'template'/'all_units'/'high_unit'），独有返回 None。"""
        tpl = operator_template(text, self.alias_terms)
        if "<X>" not in tpl or tpl.replace("<X>", "") == "":
            return None  # 名字没匹配上（交给其它过滤）/ 只喊名字外号（独有）
        if len(self.tpl_df.get(tpl, ())) >= self.min_operators:
            return "template"
        dfs = [len(self.unit_df.get(u, ())) for u in template_units(tpl)]
        if not dfs:
            return None
        if min(dfs) >= self.all_units_min:
            return "all_units"
        if max(dfs) >= self.high and min(dfs) >= 2:
            return "high_unit"
        return None

    def top_generic_templates(self, n: int = 30) -> list[tuple[str, int]]:
        top = [(t, len(o)) for t, o in self.tpl_df.items() if len(o) >= self.min_operators and t.replace("<X>", "")]
        return sorted(top, key=lambda x: -x[1])[:n]


def filter_generic_operator_pools(
    pools: dict[str, list[dict]],
    model: GenericityModel,
    *,
    min_pool_size: int = 3,
) -> tuple[dict[str, list[dict]], dict]:
    """剔除通用句；剔除后不足 min_pool_size 的干员不建池。返回 (新池, 统计)。"""
    out: dict[str, list[dict]] = {}
    removed: dict[str, list[list[str]]] = {}
    by_reason: dict[str, int] = {}
    dropped_pools: list[str] = []
    for op, entries in pools.items():
        keep = []
        for e in entries:
            why = model.reason(e["text"])
            if why:
                removed.setdefault(op, []).append([e["text"], why])
                by_reason[why] = by_reason.get(why, 0) + 1
            else:
                keep.append(e)
        if len(keep) >= min_pool_size:
            out[op] = keep
        else:
            dropped_pools.append(op)
    return out, {
        "min_operators": model.min_operators,
        "all_units_min": model.all_units_min,
        "high_unit_min": model.high,
        "pools_before": len(pools),
        "lines_before": sum(len(v) for v in pools.values()),
        "pools_after": len(out),
        "lines_after": sum(len(v) for v in out.values()),
        "removed_by_reason": by_reason,
        "pools_dropped_below_min": sorted(dropped_pools),
        "removed": removed,
        "top_generic_templates": model.top_generic_templates(),
    }


def build_operator_matchers(catalog: dict) -> dict[str, list[str]]:
    """返回每个干员的可检索别名列表（仅保留长度 >= 2 的安全词）。"""
    out: dict[str, list[str]] = {}
    for op_name, meta in (catalog.get("operators") or {}).items():
        terms = [a for a in (meta.get("aliases") or []) if isinstance(a, str) and len(a.strip()) >= 2]
        if terms:
            out[op_name] = terms
    return out


def is_clean_entity_danmaku(text: str, *, kind: str) -> bool:
    """对真实弹幕做确定性质量过滤（绝不修改原文）。"""
    s = text.strip()
    if len(s) < 2 or len(s) > 26:
        return False
    if is_meta_noise(s) or not is_pool_eligible(s):
        return False
    dec = apply_rule_filter(s, "pool", None, [])
    if dec.drop:
        return False
    # 过滤纯问句提问式/弹幕互动指向他人（如“楼上说的对”“前面那个”）
    if any(w in s for w in ("楼上", "前面那个", "上面那个", "评论区", "简介", "置顶", "P1", "p1", "空降")):
        return False
    # 过滤带大量乱码/URL/时间戳
    if re.search(r"https?://|\d{1,2}:\d{2}", s):
        return False
    bans = BATTLE_POOL_BAN_SUBSTRINGS if kind == "operator" else STAGE_POOL_BAN_SUBSTRINGS
    if any(b in s for b in bans):
        return False
    if kind == "operator" and (_has_stage_marker(s) or HYPER_SPECIFIC_NUM_RE.search(s)):
        return False
    return True


def gemini_filter_entity_batch(
    entity_type: str,
    batch: list[tuple[str, list[str]]],
    *,
    api_key: str,
    model: str = "gemini-3-flash-preview",
) -> dict[str, set[int]]:
    """批量用 Gemini 做纯只读保留/剔除判断（绝不改写或编造弹幕）。"""
    if not batch:
        return {}
    payload_items = {
        ent: [{"id": i, "text": t} for i, t in enumerate(cands)]
        for ent, cands in batch
    }
    kind_desc = "干员（普通战斗中选中或操作该干员时）" if entity_type == "operator" else "关卡/模式（战斗过程中）"
    prompt = (
        f"你是《明日方舟》弹幕质量审核员。下面给出多个{kind_desc}的真实 B 站候选弹幕。\n"
        "请逐条判断哪些弹幕【自然、简短口语化、且在任意普通战斗局面下提到该实体时都不会出戏】，只返回每个实体保留条目的 id 列表。\n"
        "剔除标准：\n"
        "1. 明显依赖特定历史视频、特定不相关敌人/Boss（如“别抓我麻麻”只适用女妖Boss）、特定肉鸽或剧情上下文的句子；\n"
        "2. 像攻略解说、新手提问、或者与其他观众吵架/纠错的对话残句；\n"
        "3. 实际并非在说该干员/关卡的误匹配。\n"
        '只输出合法 JSON：{"实体名": [0, 2, ...], ...}，绝不要改写文本。\n\n'
        f"候选列表：{json.dumps(payload_items, ensure_ascii=False)}"
    )
    payload = {
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": {
            "temperature": 0.1,
            "responseMimeType": "application/json",
            "thinkingConfig": {"thinkingBudget": 512},
        },
    }
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    fallback = {ent: set(range(len(cands))) for ent, cands in batch}
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=90) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            cands_resp = data.get("candidates") or []
            if not cands_resp:
                return fallback
            parts = cands_resp[0].get("content", {}).get("parts") or []
            text = "".join(p.get("text", "") for p in parts if not p.get("thought")).strip()
            if text.startswith("```"):
                text = "\n".join(ln for ln in text.splitlines() if not ln.strip().startswith("```")).strip()
            parsed = json.loads(text)
            if not isinstance(parsed, dict):
                return fallback
            out: dict[str, set[int]] = {}
            for ent, cands in batch:
                raw_ids = parsed.get(ent)
                if isinstance(raw_ids, list):
                    out[ent] = {int(x) for x in raw_ids if isinstance(x, int) and 0 <= x < len(cands)}
                else:
                    out[ent] = set(range(len(cands)))
            return out
        except Exception:
            time.sleep(2.0 * (attempt + 1))
    return fallback


def extract_entity_pools(
    catalog: dict,
    corpus_rows: list[dict],
    *,
    min_pool_size: int = 3,
    max_per_entity: int = 18,
    use_gemini_filter: bool = False,
    model: str = "gemini-3-flash-preview",
    generic_min_operators: int = GENERIC_MIN_OPERATORS,
) -> dict:
    """从真实弹幕列表抽取干员梗池与关卡梗池，严格保证 100% 原文可追溯。"""
    op_matchers = build_operator_matchers(catalog)
    stages_meta = catalog.get("stages") or {}

    # 预先构建全量原文集合，供最终 100% 逐字断言
    verbatim_set: set[str] = {r["text"] for r in corpus_rows}

    # 按规范化文本聚类统计频次，保留最短自然原文（优先带叹号/口语的自然形态）
    op_buckets: dict[str, dict[str, dict]] = {}
    stage_buckets: dict[str, dict[str, dict]] = {}

    # 关卡匹配器（高精关卡码 + 特殊关卡组）
    stage_match_rules: dict[str, list[str]] = {
        "JT8-3": ["JT8-3", "jt8-3", "塔露拉", "塔rua", "火雨", "黑蛇", "科西切"],
        "H15-4": ["H15-4", "h15-4", "15-4"],
        "CC": ["危机合约", "合约", "旧约", "新约"],
        "CC-荒废工厂": ["荒废工厂", "利刃行动"],
        "CC-净罪作战": ["净罪作战"],
        "CC-弧光作战": ["弧光作战"],
        "CC-涤墨作战": ["涤墨作战"],
        "ISW-DF": ["不容拒绝", "险路恶敌", "五结局"],
    }
    for code, meta in stages_meta.items():
        if code not in stage_match_rules and re.fullmatch(r"(?:H|JT|R|EX|S)\d+-\d+", code):
            stage_match_rules[code] = [code]

    for row in corpus_rows:
        txt = row["text"]
        bvid = row["bvid"]
        norm = normalize_danmaku(txt)
        if not norm:
            continue

        # 找出本条弹幕命中的所有干员
        matched_ops = [
            op_name
            for op_name, terms in op_matchers.items()
            if any(alias_matches_text(t, txt) for t in terms)
        ]

        # 1. 干员独立池：必须【唯一】命中 1 个干员（彻底杜绝跨干员污染）且通过战斗干净度过滤
        if len(matched_ops) == 1 and is_clean_entity_danmaku(txt, kind="operator"):
            op_name = matched_ops[0]
            bkt = op_buckets.setdefault(op_name, {})
            if norm not in bkt:
                bkt[norm] = {"text": txt, "freq": 1, "bvids": {bvid}}
            else:
                bkt[norm]["freq"] += 1
                bkt[norm]["bvids"].add(bvid)
                # 若新版本更紧凑自然则更新代表句
                if len(txt) < len(bkt[norm]["text"]):
                    bkt[norm]["text"] = txt

        # 2. 关卡池：允许包含该关卡专属 Boss 名（如 JT8-3 的塔露拉），但排除无关我方干员防出戏
        if is_clean_entity_danmaku(txt, kind="stage"):
            for st_key, st_terms in stage_match_rules.items():
                if any(alias_matches_text(t, txt) for t in st_terms):
                    unrelated_ops = [op for op in matched_ops if op not in st_terms]
                    if unrelated_ops:
                        continue
                    bkt = stage_buckets.setdefault(st_key, {})
                    if norm not in bkt:
                        bkt[norm] = {"text": txt, "freq": 1, "bvids": {bvid}}
                    else:
                        bkt[norm]["freq"] += 1
                        bkt[norm]["bvids"].add(bvid)

    api_key = load_api_key() if use_gemini_filter else ""

    def finalize_namespace(ns_name: str, buckets: dict[str, dict[str, dict]]) -> tuple[dict[str, list[dict]], dict[str, int]]:
        pools_out: dict[str, list[dict]] = {}
        dropped_below_min: dict[str, int] = {}

        eligible: list[tuple[str, list[dict]]] = []
        for ent_name in sorted(buckets.keys()):
            items = sorted(
                buckets[ent_name].values(),
                key=lambda x: (-x["freq"], -len(x["bvids"]), len(x["text"]), x["text"]),
            )
            if len(items) < min_pool_size:
                dropped_below_min[ent_name] = len(items)
                continue
            eligible.append((ent_name, items[: max(max_per_entity * 2, 30)]))

        kept_by_entity: dict[str, list[dict]] = {}
        if use_gemini_filter and eligible:
            chunk_size = 12
            chunks = [eligible[i : i + chunk_size] for i in range(0, len(eligible), chunk_size)]

            def _filter_chunk(chunk: list[tuple[str, list[dict]]]) -> dict[str, list[dict]]:
                res_ids = gemini_filter_entity_batch(
                    ns_name,
                    [(ent, [it["text"] for it in cands]) for ent, cands in chunk],
                    api_key=api_key,
                    model=model,
                )
                return {
                    ent: [cands[i] for i in range(len(cands)) if i in res_ids.get(ent, set())]
                    for ent, cands in chunk
                }

            with ThreadPoolExecutor(max_workers=4) as pool:
                futs = [pool.submit(_filter_chunk, ch) for ch in chunks]
                for fut in as_completed(futs):
                    kept_by_entity.update(fut.result())
        else:
            for ent_name, cand_items in eligible:
                kept_by_entity[ent_name] = cand_items

        for ent_name, _ in eligible:
            kept = kept_by_entity.get(ent_name, [])
            if len(kept) < min_pool_size:
                dropped_below_min[ent_name] = len(kept)
                continue

            entries: list[dict] = []
            for it in kept[:max_per_entity]:
                raw_txt = it["text"]
                assert raw_txt in verbatim_set, f"Non-verbatim text detected: {raw_txt!r}"
                # 权重温和压缩，防止单一高频句垄断抽签
                w = round(1.0 + 0.55 * math.log1p(it["freq"]), 2)
                entries.append({
                    "text": raw_txt,
                    "weight": w,
                    "mode": "scroll",
                    "color": "#FFFFFF",
                    "font_size": 22.0,
                    "delay_secs": 0.0,
                })
            pools_out[ent_name] = entries

        return pools_out, dropped_below_min

    # R2：先按跨干员模板频次剔除通用句，再进入建池/（可选）模型过滤
    alias_terms = all_alias_terms(op_matchers)
    gmodel = GenericityModel({op: [it["text"] for it in b.values()] for op, b in op_buckets.items()}, alias_terms,
                             min_operators=generic_min_operators)
    generic_removed = 0
    for op in list(op_buckets):
        for norm in [k for k, it in op_buckets[op].items() if gmodel.reason(it["text"])]:
            del op_buckets[op][norm]
            generic_removed += 1

    op_pools, op_dropped = finalize_namespace("operator", op_buckets)
    stage_pools, stage_dropped = finalize_namespace("stage", stage_buckets)

    total_op_lines = sum(len(v) for v in op_pools.values())
    total_st_lines = sum(len(v) for v in stage_pools.values())

    return {
        "schema_version": 1,
        "game": catalog.get("game", "arknights"),
        "source": "W5a/W7a non-holdout real danmaku (100% verbatim, zero synthetic text)",
        "excluded_bvids": catalog.get("excluded_bvids", sorted(DEFAULT_EXCLUDED_BVIDS)),
        "min_pool_size": min_pool_size,
        "stats": {
            "operator_pools_count": len(op_pools),
            "operator_lines_total": total_op_lines,
            "operators_skipped_insufficient": len(op_dropped),
            "stage_pools_count": len(stage_pools),
            "stage_lines_total": total_st_lines,
            "stages_skipped_insufficient": len(stage_dropped),
            "source_corpus_danmaku": len(corpus_rows),
            "gemini_filter_used": use_gemini_filter,
            "generic_min_operators": generic_min_operators,
            "generic_candidates_removed": generic_removed,
        },
        "pools": {
            "operator": op_pools,
            "stage": stage_pools,
        },
    }


def operator_candidate_texts(catalog: dict, corpus_rows: list[dict]) -> dict[str, list[str]]:
    """与 extract_entity_pools 同口径的干员候选：只提到一个干员、过了确定性干净度过滤。供 --refilter 算模板频次。"""
    op_matchers = build_operator_matchers(catalog)
    out: dict[str, dict[str, str]] = {}
    for row in corpus_rows:
        txt = row["text"]
        norm = normalize_danmaku(txt)
        if not norm:
            continue
        matched = [op for op, terms in op_matchers.items() if any(alias_matches_text(t, txt) for t in terms)]
        if len(matched) == 1 and is_clean_entity_danmaku(txt, kind="operator"):
            out.setdefault(matched[0], {}).setdefault(norm, txt)
    return {op: list(v.values()) for op, v in out.items()}


def refilter_existing_pools(full_pools: dict, catalog: dict, corpus_rows: list[dict], *,
                            min_operators: int = GENERIC_MIN_OPERATORS, min_pool_size: int = 3) -> tuple[dict, dict]:
    """对已建好的池（例如 W14 用模型过滤过的）只做通用句剔除，不重跑模型。"""
    alias_terms = all_alias_terms(build_operator_matchers(catalog))
    gmodel = GenericityModel(operator_candidate_texts(catalog, corpus_rows), alias_terms, min_operators=min_operators)
    ops = (full_pools.get("pools") or {}).get("operator") or {}
    new_ops, report = filter_generic_operator_pools(ops, gmodel, min_pool_size=min_pool_size)
    out = json.loads(json.dumps(full_pools))
    out["pools"]["operator"] = new_ops
    st = out.setdefault("stats", {})
    st["operator_pools_count"] = len(new_ops)
    st["operator_lines_total"] = sum(len(v) for v in new_ops.values())
    st["generic_min_operators"] = min_operators
    st["generic_refilter"] = {k: report[k] for k in ("pools_before", "lines_before", "pools_after", "lines_after")}
    return out, report


def build_sample_pools(full_pools: dict, max_ops: int = 5, max_stages: int = 2, max_items: int = 4) -> dict:
    """生成可入仓的极小示例梗池（仅留少量演示条目）。"""
    op_src = (full_pools.get("pools") or {}).get("operator") or {}
    st_src = (full_pools.get("pools") or {}).get("stage") or {}

    preferred_ops = ["阿米娅", "银灰", "伊内丝", "齐尔查克", "古米", "逻各斯", "夜莺", "塞雷娅", "维什戴尔"]
    chosen_ops = [k for k in preferred_ops if k in op_src][:max_ops]
    for k in sorted(op_src.keys()):
        if len(chosen_ops) >= max_ops:
            break
        if k not in chosen_ops:
            chosen_ops.append(k)

    chosen_stages = list(st_src.keys())[:max_stages]
    return {
        "schema_version": 1,
        "game": full_pools.get("game", "arknights"),
        "source": "compact sample entity pools (full pools generated into data/entity_pools/)",
        "pools": {
            "operator": {k: op_src[k][:max_items] for k in chosen_ops},
            "stage": {k: st_src[k][:max_items] for k in chosen_stages},
        },
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="按干员/关卡从非留出真实弹幕构建实体梗池")
    ap.add_argument("--catalog", type=Path, required=True, help="entity_catalog.py 生成的实体词表+别名表 JSON")
    ap.add_argument("--corpus", type=Path, action="append", required=True, help="真实弹幕目录或 JSONL 文件（可重复）")
    ap.add_argument("--exclude-bvid", action="append", default=[], help="额外排除的 BVID（默认已排除 3 个留出视频）")
    ap.add_argument("--min-pool-size", type=int, default=3, help="实体建池最低条数门槛（不足不建池）")
    ap.add_argument("--max-per-entity", type=int, default=18)
    ap.add_argument("--gemini-filter", action="store_true", help="用 Gemini 仅做只读保留/剔除过滤（绝不编造）")
    ap.add_argument("--model", default="gemini-3-flash-preview")
    ap.add_argument("-o", "--out", type=Path, required=True, help="完整实体梗池输出 JSON 路径（放 data/）")
    ap.add_argument("--sample-out", type=Path, help="可选：小体积示例梗池输出路径（入仓用）")
    ap.add_argument("--generic-min-operators", type=int, default=GENERIC_MIN_OPERATORS,
                    help="模板在 >= N 个干员候选里出现就判为通用句剔除（类似 IDF）")
    ap.add_argument("--refilter", type=Path, help="只对这份已建好的池做通用句剔除（不重建、不调模型）")
    ap.add_argument("--report-out", type=Path, help="--refilter 时写出剔除明细 JSON")
    args = ap.parse_args(argv)

    catalog = json.loads(args.catalog.read_text(encoding="utf-8"))
    excluded = set(DEFAULT_EXCLUDED_BVIDS) | set(args.exclude_bvid)
    corpus_rows = load_corpus_danmaku(args.corpus, excluded_bvids=excluded)

    if args.refilter:
        result, report = refilter_existing_pools(
            json.loads(args.refilter.read_text(encoding="utf-8")), catalog, corpus_rows,
            min_operators=args.generic_min_operators, min_pool_size=args.min_pool_size,
        )
        if args.report_out:
            args.report_out.parent.mkdir(parents=True, exist_ok=True)
            args.report_out.write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding="utf-8")
    else:
        result = extract_entity_pools(
            catalog,
            corpus_rows,
            min_pool_size=args.min_pool_size,
            max_per_entity=args.max_per_entity,
            use_gemini_filter=args.gemini_filter,
            model=args.model,
            generic_min_operators=args.generic_min_operators,
        )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(result["stats"], ensure_ascii=False, indent=2))

    if args.sample_out:
        sample = build_sample_pools(result)
        args.sample_out.parent.mkdir(parents=True, exist_ok=True)
        args.sample_out.write_text(json.dumps(sample, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"Wrote compact sample entity pools to {args.sample_out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
