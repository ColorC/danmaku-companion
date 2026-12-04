#!/usr/bin/env python3
"""W12 实体词表与别名表构建器（数据源：ArknightsGameData + 真实非留出弹幕语料 + Gemini 辅助归纳）。

产出两类结构化元数据（不含原始弹幕）：
1. 官方实体表：干员标准名、英文名、职业、唯一技能名→干员反查表、官方关卡号→关卡名。
2. 社区别名表：经防撞与语料核验后的 `canonical_operator -> [aliases]` 与 `canonical_stage -> [aliases]`。
3. 运行时同源实体匹配器 `EntityMatcher`（供 `battle_ocr.py` 与测试共用，语义与 Rust `hud_parser.rs` 对齐）。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from collections import Counter
from pathlib import Path

from tools.blindtest.gemini_judge import load_api_key

ARKNIGHTS_GAMEDATA_BASE = (
    "https://raw.githubusercontent.com/Kengxxiao/ArknightsGameData/master/zh_CN/gamedata/excel"
)

# 留出盲测视频默认硬排除，防止任何别名/梗池数据泄露
DEFAULT_EXCLUDED_BVIDS = frozenset({"BV1dMhGzWEsQ", "BV1kjAUeTELS", "BV1UK411J72f"})

# 绝对禁止作为干员别名的泛化/碰撞高频词
UNSAFE_ALIAS_STOPWORDS = frozenset({
    "干员", "博士", "罗德岛", "巴别塔", "卡兹戴尔", "萨卡兹", "整合运动",
    "近卫", "狙击", "术师", "术士", "重装", "医疗", "辅助", "先锋", "特种",
    "高台", "地面", "快活", "基石", "大核", "单核", "双核", "主c", "副c",
    "技能", "大招", "普攻", "天赋", "模组", "精二", "专三", "满潜", "潜能",
    "无人机", "召唤物", "真伤", "法伤", "物伤", "元素", "损伤", "充电",
    "控制", "永控", "减速", "束缚", "眩晕", "冻结", "停顿", "沉默",
    "好轴", "极限", "撤退", "部署", "再部署", "挂机", "手操", "抄作业",
    "大佬", "老师", "老板", "将军", "真神", "神", "唯一真神", "幻神", "三幻神",
    "小怪", "精英", "boss", "蓝门", "红门", "费用", "回费", "爆费", "卡费",
    "火山", "过载", "圣域", "庇护", "奶", "盾", "拐", "输出", "清杂",
    "叔叔", "老女人", "猫猫", "傻狗", "小车", "鸟", "企鹅", "水", "火",
    "伊神", "羊", "龙", "兔", "狗", "猫", "狐", "狼", "熊", "蛇", "鹿", "驴",
    "sp", "hp", "dp", "cd", "dps", "aoe", "cc", "is", "ex", "up", "ok", "nb", "tql",
    "42", "52", "18", "30", "99", "666", "233",
})

# 已知常驻特殊关卡/危机合约名（stage_table 外补充）
EXTRA_STAGE_ALIASES: dict[str, dict] = {
    "ISW-DF": {"name": "集成战略·险路恶敌", "aliases": ["ISW-DF", "险路恶敌"]},
    "ISW-NO": {"name": "集成战略·作战", "aliases": ["ISW-NO"]},
    "ISW-SP": {"name": "集成战略·紧急作战", "aliases": ["ISW-SP"]},
    "CC-荒废工厂": {"name": "危机合约·荒废工厂", "aliases": ["荒废工厂", "利刃行动"]},
    "CC-净罪作战": {"name": "危机合约·净罪作战", "aliases": ["净罪作战", "危机合约#3"]},
    "CC-弧光作战": {"name": "危机合约·弧光作战", "aliases": ["弧光作战"]},
    "CC-涤墨作战": {"name": "危机合约·涤墨作战", "aliases": ["涤墨作战"]},
    "CC-破碎大道": {"name": "危机合约·破碎大道", "aliases": ["破碎大道"]},
}

# 精选高置信、无歧义的社区高频简称种子（会与 Gemini 归纳结果合并并做防撞与官方校验）
SEED_OPERATOR_ALIASES: dict[str, list[str]] = {
    "阿米娅": ["兔兔", "剑兔", "奶兔", "小兔子", "米娅"],
    "银灰": ["银老板", "老银", "真银斩"],
    "艾雅法拉": ["小羊", "火羊"],
    "纯烬艾雅法拉": ["奶羊", "异格羊", "纯烬小羊", "羊奶"],
    "玛恩纳": ["玛叔叔", "大力王", "老玛"],
    "维什戴尔": ["ew", "维神", "异格W", "异格w"],
    "逻各斯": ["logos", "小逻", "罗哥", "逻神"],
    "凯尔希": ["m3", "凯太后", "凯尔希医生"],
    "塞雷娅": ["塞爹", "钙质化"],
    "史尔特尔": ["42姐", "奶奶"],
    "斯卡蒂": ["蒂蒂", "红蒂", "浊蒂"],
    "浊心斯卡蒂": ["红蒂", "浊蒂"],
    "安洁莉娜": ["洁哥"],
    "刻俄柏": ["小刻", "刻神"],
    "麦哲伦": ["小企鹅", "麦子", "麦麦"],
    "伊芙利特": ["小火龙", "火龙"],
    "齐尔查克": ["齐神", "老齐", "齐尔"],
    "缪尔赛思": ["缪缪", "水精灵"],
    "夜莺": ["鸟笼"],
    "桃金娘": ["桃子", "大将军"],
    "能天使": ["阿能"],
    "拉普兰德": ["拉狗", "拉普"],
    "推进之王": ["推王"],
    "白面鸮": ["白咕咕", "咕咕"],
    "莫斯提马": ["小莫"],
    "赫拉格": ["老爷子"],
    "雷蛇": ["充电宝"],
    "温蒂": ["水炮", "液氮大炮"],
    "古米": ["古米喂鸟", "平底锅"],
    "伊内丝": ["伊内丝"],
    "灵知": ["灵神"],
    "棘刺": ["海胆"],
    "铃兰": ["光", "铃兰大人"],
    "德克萨斯": ["德狗"],
    "缄默德克萨斯": ["异德", "翼德"],
    "麒麟R夜刀": ["异格夜刀", "快活夜刀"],
    "澄闪": ["粉毛", "澄闪"],
    "提丰": ["冰原射手"],
    "山": ["山哥"],
    "陈": ["陈sir"],
    "假日威龙陈": ["水陈"],
    "耀骑士临光": ["耀光"],
    "百炼嘉维尔": ["水嘉维尔", "百嘉"],
    "令": ["令姐"],
    "重岳": ["大哥"],
    "黍": ["黍姐"],
    "伊桑": ["溜溜球"],
    "迷迭香": ["迷迭香"],
    "红": ["小红"],
    "砾": ["砾妹"],
}

# 干员详情面板中稳定出现的 UI 锚词（用于防止战区散字误触发 selected_operator）
OPERATOR_PANEL_ANCHORS = (
    "攻击", "防御", "法抗", "阻挡", "生命", "技能", "特性", "天赋",
    "自动回复", "攻击回复", "受击回复", "手动触发", "自动触发", "攻击范围", "LV", "Lv",
)

STAGE_CODE_RE = re.compile(
    r"(?<![A-Za-z0-9])((?:ISW-[A-Z]{2})|(?:[A-Z]{1,4}\d{0,2}-\d{1,2})|(?:\d{1,2}-\d{1,2}))(?![A-Za-z0-9])"
)

# 纯数字带连字符关卡号（如 4-10、1-7）仅在开局横幅或选关界面认，避免战中暂停+技能文本（如「随机获得4-10点部署费用」）误判
NUMERIC_STAGE_OPENING_OR_SELECT_KEYWORDS = (
    "OPERATION",
    "开始行动",
    "行动开始",
    "推荐平均等级",
    "敌方情报",
    "附加条件",
    "报酬",
    "代理指挥",
    "关卡",
)

NUMERIC_STAGE_REJECT_KEYWORDS = (
    "PAUSE",
    "暂停",
    "特性",
    "天赋",
    "攻击范围",
    "自动回复",
    "攻击回复",
    "受击回复",
    "手动触发",
    "自动触发",
    "剩余可放置",
    "行动结束",
    "MISSION RESULTS",
    "MISSIONRESULTS",
    "任务失败",
    "MISSION FAILED",
    "MISSIONFAILED",
    "行动完成",
    "MISSION ACCOMPLISHED",
    "MISSIONACCOMPLISHED",
)


def is_valid_stage_code(code: str) -> bool:
    """校验官方关卡号：过滤掉纯中文阵营名（如「乌萨斯」「维多利亚」）及无 ASCII 字母数字的占位项（如「???」）。"""
    s = code.strip()
    if len(s) < 2:
        return False
    if s.upper().startswith("CC-") and len(s) > 3:
        return True
    return s.isascii() and any(ch.isalnum() for ch in s)


def download_arknights_gamedata(dest_dir: Path) -> None:
    dest_dir.mkdir(parents=True, exist_ok=True)
    for fname in ("character_table.json", "skill_table.json", "stage_table.json"):
        target = dest_dir / fname
        if target.exists() and target.stat().st_size > 1000:
            continue
        url = f"{ARKNIGHTS_GAMEDATA_BASE}/{fname}"
        req = urllib.request.Request(url, headers={"User-Agent": "dmc-entity-catalog/0.1"})
        with urllib.request.urlopen(req, timeout=60) as resp:
            target.write_bytes(resp.read())


def load_arknights_gamedata(gamedata_dir: Path) -> tuple[dict[str, dict], dict[str, str], dict[str, dict]]:
    """加载 ArknightsGameData，返回 (operators_by_name, unique_skill_to_operator, stages_by_code)。"""
    chars = json.loads((gamedata_dir / "character_table.json").read_text(encoding="utf-8"))
    skills = json.loads((gamedata_dir / "skill_table.json").read_text(encoding="utf-8"))
    stages_raw = json.loads((gamedata_dir / "stage_table.json").read_text(encoding="utf-8"))

    operators: dict[str, dict] = {}
    skill_owners: dict[str, set[str]] = {}

    for cid, entry in chars.items():
        if not cid.startswith("char_"):
            continue
        prof = str(entry.get("profession") or "")
        if prof in ("TOKEN", "TRAP"):
            continue
        name = str(entry.get("name") or "").strip()
        if not name:
            continue
        appellation = str(entry.get("appellation") or "").strip()
        rarity = str(entry.get("rarity") or "")
        op_skills: list[str] = []
        for sk in entry.get("skills") or []:
            sid = sk.get("skillId")
            if sid and sid in skills:
                lvls = skills[sid].get("levels") or []
                sname = str(lvls[0].get("name") or "").strip() if lvls else ""
                if sname and sname not in op_skills:
                    op_skills.append(sname)
                    skill_owners.setdefault(sname, set()).add(name)

        if name not in operators:
            operators[name] = {
                "id": cid,
                "name": name,
                "appellation": appellation,
                "rarity": rarity,
                "profession": prof,
                "skills": op_skills,
            }
        else:
            # 升变形态（如阿米娅近卫/医疗）合并技能表
            for s in op_skills:
                if s not in operators[name]["skills"]:
                    operators[name]["skills"].append(s)

    unique_skill_to_op: dict[str, str] = {}
    for sname, owners in skill_owners.items():
        if len(owners) == 1 and len(sname) >= 3:
            # 过滤掉纯泛化型通用技能名
            if any(g in sname for g in ("强化·", "回复·", "提升·", "充能·")):
                continue
            unique_skill_to_op[sname] = next(iter(owners))

    stages: dict[str, dict] = {}
    for sid, st in (stages_raw.get("stages") or {}).items():
        code = str(st.get("code") or "").strip()
        sname = str(st.get("name") or "").strip()
        if not is_valid_stage_code(code):
            continue
        up_code = code.upper()
        if up_code not in stages:
            stages[up_code] = {
                "code": up_code,
                "name": sname,
                "stage_type": str(st.get("stageType") or ""),
                "aliases": [up_code],
            }
            if sname and len(sname) >= 3 and sname not in stages[up_code]["aliases"]:
                stages[up_code]["aliases"].append(sname)

    for code, meta in EXTRA_STAGE_ALIASES.items():
        if code not in stages:
            stages[code] = {
                "code": code,
                "name": meta["name"],
                "stage_type": "SPECIAL",
                "aliases": list(dict.fromkeys([code] + list(meta["aliases"]))),
            }

    return operators, unique_skill_to_op, stages


def load_corpus_danmaku(
    corpus_paths: list[Path],
    *,
    excluded_bvids: set[str] | frozenset[str] = DEFAULT_EXCLUDED_BVIDS,
) -> list[dict]:
    """从目录或 JSONL 文件加载真实弹幕，自动跳过留出视频。"""
    files: list[Path] = []
    for p in corpus_paths:
        if p.is_file() and p.suffix == ".jsonl":
            files.append(p)
        elif p.is_dir():
            for jf in sorted(p.rglob("*.jsonl")):
                if "danmaku" in jf.name:
                    files.append(jf)

    rows: list[dict] = []
    seen_files: set[Path] = set()
    for jf in files:
        res = jf.resolve()
        if res in seen_files:
            continue
        seen_files.add(res)
        bvid = _infer_bvid_from_path(jf)
        if bvid and bvid in excluded_bvids:
            continue
        # 若同目录存在 merged.jsonl，跳过同级未合并的 p1.danmaku.jsonl 避免重复计数
        if jf.name == "p1.danmaku.jsonl" and (jf.parent / "p1.danmaku.merged.jsonl").exists():
            continue
        for raw in jf.read_text(encoding="utf-8").splitlines():
            s = raw.strip()
            if not s:
                continue
            try:
                obj = json.loads(s)
            except json.JSONDecodeError:
                continue
            txt = str(obj.get("content") or obj.get("text") or "").strip()
            if not txt:
                continue
            rows.append({
                "bvid": bvid or jf.parent.name,
                "text": txt,
                "progress_ms": int(obj.get("progress_ms", 0) or 0),
                "weight": int(obj.get("weight", 5) or 5),
                "source_file": str(jf),
            })
    return rows


def _infer_bvid_from_path(p: Path) -> str | None:
    m = re.search(r"(BV[0-9A-Za-z]{10})", str(p))
    return m.group(1) if m else None


_ASCII_ALIAS_RE_CACHE: dict[str, re.Pattern[str]] = {}


def alias_matches_text(alias: str, text: str) -> bool:
    """精确匹配别名（纯 ASCII/字母数字别名要求词边界，中文别名子串匹配）。"""
    if not alias or not text:
        return False
    if alias.isascii():
        lo = alias.lower()
        if lo not in text.lower():
            return False
        pat = _ASCII_ALIAS_RE_CACHE.get(lo)
        if pat is None:
            pat = re.compile(rf"(?<![A-Za-z0-9]){re.escape(lo)}(?![A-Za-z0-9])", re.IGNORECASE)
            _ASCII_ALIAS_RE_CACHE[lo] = pat
        return pat.search(text) is not None
    return alias in text


def extract_corpus_term_summary(corpus_rows: list[dict], operators: dict[str, dict]) -> dict:
    """从真实语料中抽高频词段与含干员上下文的样本行，提供给 Gemini 做社区外号归纳。"""
    cjk_grams: Counter[str] = Counter()
    ascii_tokens: Counter[str] = Counter()
    sample_lines: list[str] = []

    cjk_re = re.compile(r"[\u4e00-\u9fff]{2,5}")
    ascii_re = re.compile(r"\b[A-Za-z][A-Za-z0-9]{1,10}\b")
    op_names_ge2 = [n for n in operators if len(n) >= 2]

    for row in corpus_rows:
        txt = row["text"]
        for tok in ascii_re.findall(txt):
            lo = tok.lower()
            if lo not in UNSAFE_ALIAS_STOPWORDS and not lo.startswith("bv"):
                ascii_tokens[lo] += 1
        for seg in cjk_re.findall(txt):
            for n in (2, 3):
                for i in range(0, len(seg) - n + 1):
                    g = seg[i : i + n]
                    if g not in UNSAFE_ALIAS_STOPWORDS:
                        cjk_grams[g] += 1
        if len(sample_lines) < 220 and (
            any(n in txt for n in op_names_ge2)
            or any(k in txt for k in ("神", "羊", "兔", "蒂", "刻", "缪", "洁", "爹", "老板", "小火龙", "水炮", "充电宝", "鸟笼"))
        ):
            if 4 <= len(txt) <= 40 and txt not in sample_lines:
                sample_lines.append(txt)

    return {
        "top_cjk_grams": [g for g, c in cjk_grams.most_common(160) if c >= 4],
        "top_ascii_tokens": [t for t, c in ascii_tokens.most_common(60) if c >= 3],
        "sample_lines": sample_lines[:180],
    }


def induce_aliases_with_gemini(
    operators: dict[str, dict],
    term_summary: dict,
    *,
    api_key: str,
    model: str = "gemini-3-flash-preview",
) -> dict[str, list[str]]:
    """调用 Gemini 从真实弹幕语料样本 + 官方干员名表中归纳高精度社区外号/简称。"""
    # 只发送官方 5/6 星与语料相关干员名列表以节省上下文并确保标准名精确
    op_list = sorted(operators.keys())
    prompt = (
        "你是《明日方舟》社区语料整理助手。下面给你两部分输入：\n"
        "1) 从真实 B 站明日方舟弹幕语料里抽出的高频词段与弹幕样本；\n"
        "2) 官方 ArknightsGameData 干员标准中文名列表。\n\n"
        "请只为【在弹幕样本/高频词段里出现过，或社区有极高知名度外号】的干员（约 40~80 名，无需列全表）归纳无歧义的社区外号/简称，输出严格 JSON 对象：\n"
        '{"aliases": {"官方标准名": ["外号1", "外号2"], ...}}\n\n'
        "硬性规则：\n"
        "1. 键名必须逐字等于官方标准名列表中的干员名，禁止编造不存在的干员。\n"
        "2. 每个外号至少 2 个字符（纯中文 2~5 字，或明确无歧义的英文/字母简称如 ew、logos、m3）。\n"
        "3. 严禁输出容易与日常词汇或其他干员碰撞的泛词（如 火山、无人机、充电、真伤、叔叔、老板、猫猫、小车、42、伊神、神、龙、兔 等）。\n"
        "4. 同一个外号绝不能分配给两个不同干员（例如 艾雅法拉=小羊，纯烬艾雅法拉=奶羊，二者严格区分）。\n"
        "5. 只输出合法 JSON，不要 Markdown 代码块。\n\n"
        f"高频中文词段：{json.dumps(term_summary['top_cjk_grams'][:90], ensure_ascii=False)}\n"
        f"高频英文词段：{json.dumps(term_summary['top_ascii_tokens'][:40], ensure_ascii=False)}\n"
        f"真实弹幕样本：{json.dumps(term_summary['sample_lines'][:80], ensure_ascii=False)}\n"
        f"官方干员标准名（共 {len(op_list)} 名）：{json.dumps(op_list, ensure_ascii=False)}"
    )

    payload = {
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": {
            "temperature": 0.15,
            "responseMimeType": "application/json",
            "thinkingConfig": {"thinkingBudget": 1024},
        },
    }
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    last_err: Exception | None = None
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=120) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            cands = data.get("candidates") or []
            if not cands:
                raise RuntimeError(f"empty Gemini response: {str(data)[:300]}")
            parts = cands[0].get("content", {}).get("parts") or []
            text = "".join(p.get("text", "") for p in parts if not p.get("thought")).strip()
            if text.startswith("```"):
                lines = text.splitlines()
                lines = [ln for ln in lines if not ln.strip().startswith("```")]
                text = "\n".join(lines).strip()
            parsed = json.loads(text)
            raw = parsed.get("aliases") if isinstance(parsed, dict) and "aliases" in parsed else parsed
            if not isinstance(raw, dict):
                raise RuntimeError(f"unexpected alias JSON shape: {type(raw)}")
            out: dict[str, list[str]] = {}
            for k, v in raw.items():
                if isinstance(k, str) and isinstance(v, list):
                    out[k.strip()] = [str(x).strip() for x in v if str(x).strip()]
            return out
        except Exception as exc:
            last_err = exc
            time.sleep(2.5 * (attempt + 1))
    raise RuntimeError(f"Gemini alias induction failed: {last_err}")


def sanitize_operator_aliases(
    raw_aliases: dict[str, list[str]],
    operators: dict[str, dict],
    corpus_rows: list[dict],
) -> tuple[dict[str, list[str]], dict[str, int]]:
    """校验并清洗别名表：官方名核验、禁用泛词、跨干员碰撞消解与语料命中统计。"""
    # 先合并：标准名（>=2字）+ 种子表 + 传入归纳表 + 明确安全的英文名（长度>=4）
    merged: dict[str, list[str]] = {}
    for op_name, meta in operators.items():
        cands: list[str] = []
        if len(op_name) >= 2:
            cands.append(op_name)
        for seed in SEED_OPERATOR_ALIASES.get(op_name, []):
            cands.append(seed)
        for cand in raw_aliases.get(op_name, []):
            cands.append(cand)
        app = str(meta.get("appellation") or "").strip()
        if app and app.isascii() and len(app) >= 5 and re.fullmatch(r"[A-Za-z][A-Za-z0-9'\- ]+", app):
            if app.lower() not in UNSAFE_ALIAS_STOPWORDS:
                cands.append(app)
        # 去重保持顺序
        deduped: list[str] = []
        seen_lo: set[str] = set()
        for c in cands:
            c_clean = c.strip()
            if not c_clean:
                continue
            lo = c_clean.lower()
            if lo in seen_lo:
                continue
            if len(c_clean) < 2:
                continue
            if c_clean.isdigit():
                continue
            if lo in UNSAFE_ALIAS_STOPWORDS and c_clean != op_name:
                continue
            seen_lo.add(lo)
            deduped.append(c_clean)
        merged[op_name] = deduped

    # 检测跨干员碰撞：除各自官方标准名外，若一个别名出现在多个干员下则全部移除防误判
    alias_owners: dict[str, set[str]] = {}
    for op_name, als in merged.items():
        for a in als:
            alias_owners.setdefault(a.lower(), set()).add(op_name)

    cleaned: dict[str, list[str]] = {}
    for op_name, als in merged.items():
        keep = []
        for a in als:
            owners = alias_owners.get(a.lower(), set())
            if len(owners) > 1 and a != op_name:
                continue
            keep.append(a)
        # 始终保留官方标准名（即使单字如“山”“陈”“红”“砾”“年”“令”也保留在 canonical 列表供面板精确匹配）
        if op_name not in keep:
            keep.insert(0, op_name)
        cleaned[op_name] = keep

    # 统计语料命中（预计算小写文本加速 1000x；单字官方名不作为弹幕子串匹配项）
    corpus_pairs = [(r["text"], r["text"].lower()) for r in corpus_rows]
    hit_counts: dict[str, int] = {}
    for op_name, als in cleaned.items():
        searchable = [(a, a.lower(), a.isascii()) for a in als if len(a) >= 2]
        cnt = 0
        for txt, txt_lo in corpus_pairs:
            matched = False
            for a, a_lo, is_asc in searchable:
                if is_asc:
                    if a_lo in txt_lo and alias_matches_text(a, txt):
                        matched = True
                        break
                elif a in txt:
                    matched = True
                    break
            if matched:
                cnt += 1
        if cnt > 0:
            hit_counts[op_name] = cnt

    return cleaned, hit_counts


def build_entity_catalog(
    gamedata_dir: Path,
    corpus_paths: list[Path],
    *,
    use_gemini: bool = False,
    model: str = "gemini-3-flash-preview",
    excluded_bvids: set[str] | frozenset[str] = DEFAULT_EXCLUDED_BVIDS,
) -> dict:
    operators, unique_skill_to_op, stages = load_arknights_gamedata(gamedata_dir)
    corpus_rows = load_corpus_danmaku(corpus_paths, excluded_bvids=excluded_bvids)
    gemini_aliases: dict[str, list[str]] = {}
    gemini_used = False
    if use_gemini and corpus_rows:
        api_key = load_api_key()
        term_summary = extract_corpus_term_summary(corpus_rows, operators)
        gemini_aliases = induce_aliases_with_gemini(operators, term_summary, api_key=api_key, model=model)
        gemini_used = True

    cleaned_aliases, hit_counts = sanitize_operator_aliases(gemini_aliases, operators, corpus_rows)

    op_entries: dict[str, dict] = {}
    for op_name in sorted(operators.keys()):
        meta = operators[op_name]
        op_entries[op_name] = {
            "id": meta["id"],
            "appellation": meta["appellation"],
            "profession": meta["profession"],
            "skills": meta["skills"],
            "aliases": cleaned_aliases[op_name],
            "corpus_hits": hit_counts.get(op_name, 0),
        }

    # 统计社区外号数量（不含官方标准名本身）
    extra_alias_count = sum(
        len([a for a in e["aliases"] if a != name and a != e["appellation"]])
        for name, e in op_entries.items()
    )
    return {
        "schema_version": 1,
        "game": "arknights",
        "source": "ArknightsGameData + W5a/W7a non-holdout corpus" + (" + Gemini" if gemini_used else ""),
        "excluded_bvids": sorted(excluded_bvids),
        "stats": {
            "operator_count": len(op_entries),
            "skill_to_operator_count": len(unique_skill_to_op),
            "stage_count": len(stages),
            "community_alias_count": extra_alias_count,
            "operators_with_corpus_hits": len(hit_counts),
            "corpus_danmaku_count": len(corpus_rows),
        },
        "operators": op_entries,
        "skill_to_operator": unique_skill_to_op,
        "stages": stages,
    }


def build_sample_catalog(full_catalog: dict, sample_operators: list[str], sample_stages: list[str]) -> dict:
    """生成可入 git 仓库的极小示例实体表。"""
    ops = {k: full_catalog["operators"][k] for k in sample_operators if k in full_catalog["operators"]}
    sk_map = {
        sk: op
        for sk, op in full_catalog["skill_to_operator"].items()
        if op in ops
    }
    sts = {k: full_catalog["stages"][k] for k in sample_stages if k in full_catalog["stages"]}
    return {
        "schema_version": 1,
        "game": full_catalog.get("game", "arknights"),
        "source": "compact sample subset (full catalog generated into data/entity_pools/)",
        "operators": ops,
        "skill_to_operator": sk_map,
        "stages": sts,
    }


def _levenshtein_le1(a: str, b: str) -> bool:
    """快速判断两个字符串的编辑距离是否 <= 1。"""
    if a == b:
        return True
    la, lb = len(a), len(b)
    if abs(la - lb) > 1:
        return False
    if la == lb:
        diffs = sum(1 for x, y in zip(a, b) if x != y)
        return diffs == 1
    # Ensure a is shorter
    if la > lb:
        a, b = b, a
        la, lb = lb, la
    i = j = diffs = 0
    while i < la and j < lb:
        if a[i] == b[j]:
            i += 1
            j += 1
        else:
            diffs += 1
            if diffs > 1:
                return False
            j += 1
    return True


class EntityMatcher:
    """运行期同源实体解析器（根据干员表/技能表/关卡表解析 `selected_operator` 与 `stage_code`）。"""

    def __init__(self, catalog: dict):
        ops_dict = catalog.get("operators") or {}
        self.operator_names: list[str] = sorted(ops_dict.keys(), key=len, reverse=True)
        self.operator_name_set: set[str] = set(self.operator_names)
        self.operator_names_ge2: list[str] = [n for n in self.operator_names if len(n) >= 2]
        self.operator_names_ge3: list[str] = [n for n in self.operator_names if len(n) >= 3]
        self.skill_to_operator: dict[str, str] = dict(catalog.get("skill_to_operator") or {})
        self.skill_names_desc: list[str] = sorted(self.skill_to_operator.keys(), key=len, reverse=True)

        stages_dict = catalog.get("stages") or {}
        self.stage_codes: set[str] = set()
        self.stage_title_to_code: dict[str, str] = {}
        for code, meta in stages_dict.items():
            if not is_valid_stage_code(str(code)):
                continue
            up_code = str(code).strip().upper()
            self.stage_codes.add(up_code)
            for alias in meta.get("aliases") or []:
                if alias and not alias.isascii() and len(alias) >= 3:
                    self.stage_title_to_code[alias] = up_code

    @classmethod
    def from_file(cls, path: Path) -> "EntityMatcher":
        return cls(json.loads(path.read_text(encoding="utf-8")))

    def match_operator_panel(self, lines: list[str], *, require_anchor: bool = True) -> str | None:
        """从左侧干员面板 OCR 行里解析出官方标准干员名。"""
        if not lines:
            return None
        joined = " ".join(lines)
        has_anchor = any(anc in joined for anc in OPERATOR_PANEL_ANCHORS)
        if require_anchor and not has_anchor:
            # 即使缺统计锚词，只要直接命中了唯一技能名也允许确认
            for sk in self.skill_names_desc:
                if sk in joined:
                    return self.skill_to_operator[sk]
            return None

        # 1. 优先对顶部短行做精确干员名匹配（面板中干员名通常独占一行，例如 "麦哲伦"、"阿米娅"、"山"）
        cleaned_lines = [re.sub(r"[\s·•:：\[\]()（）]+", "", ln).strip() for ln in lines if ln.strip()]
        for ln in cleaned_lines[:6]:
            if ln in self.operator_name_set:
                return ln
        # 2. 对多字干员名（>=2字）在顶部行中做包含匹配（如 "麦哲伦 LV90"）
        top_text = " ".join(cleaned_lines[:5])
        for name in self.operator_names_ge2:
            if name in top_text:
                return name
        # 3. 唯一技能名反查（如 "高效制冷模块" -> "麦哲伦"，可纠偏干员名漏识）
        for sk in self.skill_names_desc:
            if sk in joined:
                return self.skill_to_operator[sk]
        # 4. 针对 >=3 字干员名做编辑距离 <=1 容错（仅在顶部短行上匹配，防止误伤长说明）
        for ln in cleaned_lines[:4]:
            if 2 <= len(ln) <= 7 and all("\u4e00" <= ch <= "\u9fff" or ch.isalnum() for ch in ln):
                for name in self.operator_names_ge3:
                    if _levenshtein_le1(ln, name):
                        return name
        return None

    def match_stage_code(self, lines: list[str], roi_name: str = "", *, in_battle: bool = False) -> str | None:
        """从开局/选关/顶栏区域解析官方关卡号（校验属于 stage_table.json 或特殊关卡集）。

        带字母前缀的关卡号（如 `JT8-3`、`H15-4`、`ISW-DF`）可在非底栏区域识别；
        纯数字带连字符关卡号（如 `4-10`、`1-7`）仅在开局横幅或选关界面识别，避免战中暂停/干员技能说明误判。
        """
        if roi_name in ("bottom_bar", "bottom_right", "operator_panel"):
            return None
        if not lines:
            return None
        joined = " ".join(lines)
        joined_upper = joined.upper()
        # 1. 标准关卡号正则 + stage_table 白名单校验
        for m in STAGE_CODE_RE.finditer(joined):
            cand = m.group(1).upper()
            if cand not in self.stage_codes:
                continue
            if any(ch.isalpha() for ch in cand):
                return cand
            # 纯数字带连字符关卡号仅在开局或选关界面认
            if in_battle or roi_name not in ("", "center_banner"):
                continue
            if any(bad in joined or bad in joined_upper for bad in NUMERIC_STAGE_REJECT_KEYWORDS):
                continue
            if any(kw in joined or kw in joined_upper for kw in NUMERIC_STAGE_OPENING_OR_SELECT_KEYWORDS):
                return cand
        # 2. 危机合约/特殊关卡标题匹配（如 荒废工厂、净罪作战、弧光作战、涤墨作战）
        for title, code in self.stage_title_to_code.items():
            if title in joined:
                return code
        return None


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="构建明日方舟实体词表与社区别名表（ArknightsGameData + 真实弹幕）")
    ap.add_argument("--gamedata-dir", type=Path, required=True, help="ArknightsGameData excel JSON 目录")
    ap.add_argument("--download-gamedata", action="store_true", help="缺少官方表时自动拉取")
    ap.add_argument("--corpus", type=Path, action="append", default=[], help="非留出真实弹幕目录或 JSONL 文件（可重复）")
    ap.add_argument("--exclude-bvid", action="append", default=[], help="额外排除的 BVID（默认已排除 3 个留出视频）")
    ap.add_argument("--use-gemini", action="store_true", help="调用 Gemini 辅助从语料归纳社区外号")
    ap.add_argument("--model", default="gemini-3-flash-preview")
    ap.add_argument("-o", "--out", type=Path, required=True, help="完整实体词表+别名表输出 JSON 路径")
    ap.add_argument("--sample-out", type=Path, help="可选：小体积示例实体表路径（供入仓单测用）")
    args = ap.parse_args(argv)

    if args.download_gamedata:
        download_arknights_gamedata(args.gamedata_dir)

    excluded = set(DEFAULT_EXCLUDED_BVIDS) | set(args.exclude_bvid)
    catalog = build_entity_catalog(
        args.gamedata_dir,
        args.corpus,
        use_gemini=args.use_gemini,
        model=args.model,
        excluded_bvids=excluded,
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(catalog, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(catalog["stats"], ensure_ascii=False, indent=2))

    if args.sample_out:
        sample = build_sample_catalog(
            catalog,
            sample_operators=["阿米娅", "银灰", "麦哲伦", "伊内丝", "齐尔查克", "古米", "夜莺", "逻各斯", "山", "桃金娘"],
            sample_stages=["H15-4", "JT8-3", "1-7", "14-1", "CC-净罪作战", "CC-荒废工厂"],
        )
        args.sample_out.parent.mkdir(parents=True, exist_ok=True)
        args.sample_out.write_text(json.dumps(sample, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"Wrote compact sample catalog to {args.sample_out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
