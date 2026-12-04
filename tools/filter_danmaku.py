#!/usr/bin/env python3
"""固定弹幕轨语义过滤器（W5b：清理提及 UP 主本人、直播间与视频播放元信息的弹幕）。

两阶段过滤架构：
1. 规则初筛（确定性、零外部依赖，可独立离线跑 `--mode rules`）：
   - 显式 UP 主名/昵称（支持按来源 `--up-alias SOURCE=别名1,别名2` 与全局 `--up-name` 配置）
   - 直播间/视频平台元信息（主播、直播间、录播、舰长/SC、三连/投币、倍速/进度条/空降、
     求 BGM、音画/麦/光标吐槽、剧透吵架、打卡/报时/熬夜等）
2. 语义精筛（`--mode hybrid`，默认）：
   - 将规则阶段保留的弹幕结合对应台词上下文，分批送给 Gemini 判定是否存在隐性提及 UP 主、
     回应主播口播/暂停吐槽、直播间互动或视频观看元信息（例如「笑死我了老哥」「又开始分析了」
     「这声音怎么像…」「快点下一页」「别挡字」等纯规则难覆盖的语境弹幕）。
   - 同时显式保护方舟等游戏剧情的真实观众反应、角色梗与情绪刷屏（如「泪目」「刀死我了」
     「兔兔可爱」「鹰角没有心」等）。

输出保持与 W4 固定弹幕轨完全兼容的 JSONL，可直接喂给 `dmc pack import-fixed`。
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import random
import re
import sys
import time
import urllib.error
import urllib.request
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

DEFAULT_KEY_FILE = Path.home() / ".gemini" / "config" / "gemini_api_key.txt"


@dataclass(frozen=True)
class FilterDecision:
    drop: bool
    stage: str  # "rule" | "llm" | "keep"
    category: str  # "keep" | "up_mention" | "livestream_meta" | "playback_meta" | "spoiler_meta" | "commentary_reaction" | "off_topic_meta"
    reason: str


# 高精度确定性规则（严格避免误伤游戏专有名词与剧情梗，如卡兹戴尔、pull up、U酱主播、Logos缓冲等）
RULE_PATTERNS: list[tuple[str, str, re.Pattern[str]]] = [
    (
        "up_mention",
        "generic_up_streamer",
        re.compile(
            r"(?i)(?:(?<!U酱)(?<!u酱)(?<!尤里卡)主播|(?<![a-z])up主|"
            r"阿婆主|录播组|切片员|剪辑师|房管|大航海|舰长|提督|总督|"
            r"弹幕姬|醒目留言|男主播|女主播)"
        ),
    ),
    (
        "livestream_meta",
        "livestream_room",
        re.compile(
            r"(?i)(?:直播间|直播(?:里|中|的|时|看)|开播|下播|停播|复播|录播|"
            r"补档|切片|弹幕池|弹幕太少|弹幕好少|弹幕好多|弹幕护体|关弹幕|开弹幕|"
            r"清屏|弹幕礼仪|举报了|拉黑了|热评|评论区|左(?:边|侧)弹幕|右(?:边|侧)弹幕|"
            r"一键三连|三连(?:了|支持|走起|走一波)?|投币|白嫖|下次一定|关注了|取关|催更|"
            r"粉丝牌|灯牌|上舰|续费|水友)"
        ),
    ),
    (
        "playback_meta",
        "video_player_meta",
        re.compile(
            r"(?i)(?:(?:[012](?:\.\d+)?|倍)\s*倍速|二倍速|三倍速|进度条|空降|指路|"
            r"(?<!\d)\d{1,2}:\d{2}(?:空降|指路|高能)?|^前排[!！~。]?$|^第一[!！~。]?$|^签到[!！~。]?$|打卡|来晚了|"
            r"求\s*bgm|bgm\s*(?:是|叫|名)|这首歌叫什么|求歌名|"
            r"耳机党|外放|音量(?:太)?[大小]|(?:主播|你)?麦炸了|炸麦|没声音|声音(?:太)?[大小]|画质|码率|"
            r"视频卡|画面卡|卡顿|太卡了|视频缓冲|一直缓冲|加载不出来|"
            r"标题党|封面党|分p|第一p|第\d+p|(?<![a-z])p\d{1,2}(?![a-z\d])|bv1[0-9a-z]{10}|"
            r"鼠标(?:移开|挡|放)|挡字|挡字幕|别挡字)"
        ),
    ),
    (
        "playback_meta",
        "reading_pace_commentary",
        re.compile(
            r"(?:读错了|念错了|读错字|念错字|认错字|不认识这[个]?字|口胡|读剧情|读一下|快点下一页|点快点|别暂停|又暂停|水时长|别水了|"
            r"漏看了|往回翻|看回放|读太慢|点太快|跳过剧情)"
        ),
    ),
    (
        "pronunciation_correction",
        "explicit_phonetic_correction",
        re.compile(
            r"(?:音同[\u4e00-\u9fff]|"
            r"(?:这[个一]?字|那[个一]?字|应该|这里|其实)?[读念](?:作|成|为|音|第?[一二三四1234]声)|"
            r"(?:怎么读|怎么念|多音字|生僻字|读音[是为同]|发音[是为同]|拼音[是为])|"
            r"^[\u4e00-\u9fff]\s*[读念]\s*[\u4e00-\u9fff](?:[吧啊呀哦喔]?[!！。？?]?)$)"
        ),
    ),
    (
        "spoiler_meta",
        "spoiler_police",
        re.compile(
            r"(?:别剧透|不要剧透|禁止剧透|防剧透|剧透(?:死|狗|党|司马|滚|闭嘴|可耻|警告|慎入)|"
            r"多周目|二周目|三周目|回来重温|重温一遍|剧透侠)"
        ),
    ),
    (
        "off_topic_meta",
        "realtime_clock_or_life",
        re.compile(
            r"(?:(?:20\d\d|二〇\d\d)[年./-]\d{1,2}[月./-]\d{1,2}|"
            r"凌晨\d|半夜\d|几点了|报时|明天早八|明天上班|明天上学|网课摸鱼|熬夜看|"
            r"睡了晚安|晚安各位|睡觉去了|在被窝里看)"
        ),
    ),
]

# 明确属于游戏内梗/角色台词扮演的白名单（不被通用规则误杀）
STORY_ALLOWLIST = re.compile(
    r"(?i)(?:U酱主播|尤里卡主播|巨兽[：:]\s*你麦炸了|logos缓冲)"
)

# ---------------------------------------------------------------------------
# P2-1: 读音纠错 / 括号注音专项检测（精确匹配合法汉语拼音音节，避免误杀 (bushi)/(doge) 等弹幕梗）
# ---------------------------------------------------------------------------

_TONE_MARK_MAP = str.maketrans(
    "āáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜü",
    "aaaaeeeeiiiioooouuuuvvvvv",
)
_TONE_DIACRITIC_RE = re.compile(r"[āáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜ]")

# 标准现代汉语拼音音节表（不含声调）
MANDARIN_PINYIN_SYLLABLES: frozenset[str] = frozenset({
    "a", "ai", "an", "ang", "ao",
    "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi", "bian", "biao", "bie", "bin", "bing", "bo", "bu",
    "ca", "cai", "can", "cang", "cao", "ce", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou", "cu", "cuan", "cui", "cun", "cuo",
    "da", "dai", "dan", "dang", "dao", "de", "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui", "dun", "duo",
    "e", "ei", "en", "eng", "er",
    "fa", "fan", "fang", "fei", "fen", "feng", "fo", "fou", "fu",
    "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo",
    "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun", "huo",
    "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun",
    "ka", "kai", "kan", "kang", "kao", "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun", "kuo",
    "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo", "lv", "lve",
    "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu",
    "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nue", "nun", "nuo", "nv", "nve",
    "o", "ou",
    "pa", "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu",
    "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan", "que", "qun",
    "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua", "ruan", "rui", "run", "ruo",
    "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui", "sun", "suo",
    "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo",
    "wa", "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu",
    "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun",
    "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun",
    "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
})

# 括号内或独立出现时绝不是注音的常见弹幕梗/英文缩写
NON_PINYIN_MEME_TAGS: frozenset[str] = frozenset({
    "bushi", "doge", "dogo", "laugh", "cry", "meme", "haha", "hehe", "xswl", "yyds",
    "tql", "bgm", "ok", "no", "up", "op", "ed", "cv", "cg", "pv", "sp", "hp", "cd",
    "ai", "ba", "ma", "wa", "ya", "la", "na", "ta", "da", "pa", "ha", "he", "hi", "ho",
    "oh", "ah", "en", "em", "yo", "ye", "me", "we", "go", "so", "to", "do", "be", "in",
    "on", "an", "as", "is", "it", "at", "by", "my", "or", "us", "man", "can", "fan",
    "pan", "tan", "ban", "dan", "gan", "han", "lan", "nan", "san", "wan", "yan", "zan",
    "ran", "hen", "men", "pen", "ten", "ben", "den", "fen", "gen", "ken", "nen", "ren",
    "sen", "wen", "zen", "pin", "bin", "din", "fin", "gin", "hin", "jin", "kin", "lin",
    "min", "nin", "qin", "sin", "tin", "win", "xin", "yin", "zin", "sun", "run", "gun",
    "fun", "bun", "dun", "hun", "jun", "kun", "lun", "nun", "pun", "qun", "tun", "xun",
    "yun", "zun", "die", "lie", "pie", "tie", "she", "the", "are", "you", "one", "two",
    "six", "out", "now", "how", "new", "old", "big", "bad", "sad", "mad", "red", "hot",
    "top", "bot", "pop", "cut", "but", "put", "get", "let", "set", "yet", "yes", "not",
    "too", "for", "her", "his", "our", "its", "who", "why", "way", "day", "say", "may",
    "pay", "boy", "toy", "joy", "god", "dog", "cat", "bug", "pro", "max", "min", "end",
    "rip", "wtf", "lol", "omg", "irl", "afk", "dps", "aoe", "dot", "rng", "npc", "pvp",
    "pve", "ova", "ost", "mv", "tv", "ex", "ap", "mp", "xp", "lv", "ss", "sr", "ssr",
    "ur", "pr", "ui", "ux", "pc", "vr", "ar", "hd", "fps", "rpg", "gal", "slg", "act",
    "avg", "sfx", "mad", "amv", "mmd", "cos", "cp", "oc", "au", "oe", "te", "ne", "ge",
    "se", "flag", "buff", "boss", "mod", "lag", "wp", "gl", "hf", "ez", "bd", "ptsd",
    "pua", "cpu", "gpu", "ram", "rom", "ssd", "hdd", "usb", "led", "lcd", "dpi", "rgb",
    "hdr", "sdr", "qaq", "owo", "uwu", "xd", "nb", "gg", "er", "de", "le", "ne",
})

_BRACKET_PINYIN_RE = re.compile(
    r"[\u4e00-\u9fff]\s*[（(]\s*([a-zA-Zāáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜü]{1,7})\s*([1-4])?\s*[）)]"
)
_READ_PINYIN_RE = re.compile(
    r"(?:^|[\u4e00-\u9fff，,。；;：:\s])[读念]\s*([a-zA-Zāáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜü]{1,7})\s*([1-4])?(?:\s*(?:吧|啊|呀|哦|喔|声|音)?(?:[!！。？?\s]|$))"
)
_STANDALONE_PINYIN_RE = re.compile(
    r"^(?:是|应该|应该是|读|念|应该读|应该念)?\s*([a-zA-Zāáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜü]{2,7})\s*([1-4]|第?[一二三四]声)?\s*(?:吧|啊|呀|哦|喔|音)?[!！?？。]?$"
)


def _is_valid_pinyin_annotation(raw_syllable: str, has_tone_digit: bool, *, strict_standalone: bool = False) -> bool:
    low = raw_syllable.lower()
    has_diacritic = bool(_TONE_DIACRITIC_RE.search(low))
    plain = low.translate(_TONE_MARK_MAP)
    if plain not in MANDARIN_PINYIN_SYLLABLES:
        return False
    # 明确带声调符号或声调数字（如 zhào / zhao4）几乎必然是注音
    if has_diacritic or has_tone_digit:
        return True
    if low in NON_PINYIN_MEME_TAGS:
        return False
    if strict_standalone:
        # 独立短语如 "zhao吧" / "zhuo吧" 要求音节 >= 3 字母，避免误杀短英文词/语气词
        return len(plain) >= 3
    return len(plain) >= 2


def detect_pronunciation_correction(text: str) -> str | None:
    """检测主播读音纠错 / 生僻字注音类弹幕，命中时返回原因标签，否则返回 None。"""
    t = text.strip()
    if not t:
        return None

    for m in _BRACKET_PINYIN_RE.finditer(t):
        syl, tone = m.group(1), m.group(2)
        if _is_valid_pinyin_annotation(syl, bool(tone), strict_standalone=False):
            return f"bracket_pinyin:{m.group(0)}"

    for m in _READ_PINYIN_RE.finditer(t):
        syl, tone = m.group(1), m.group(2)
        if _is_valid_pinyin_annotation(syl, bool(tone), strict_standalone=False):
            return f"read_pinyin:{m.group(0).strip()}"

    m_alone = _STANDALONE_PINYIN_RE.match(t)
    if m_alone:
        syl, tone = m_alone.group(1), m_alone.group(2)
        # 独立无标点纯字母只有在带声调/声调数字或后跟「吧/啊/呀/哦/喔/音」/前带「读/念/是」时才判注音
        has_context_cue = bool(tone) or bool(_TONE_DIACRITIC_RE.search(syl)) or (t.lower() != syl.lower())
        if has_context_cue and _is_valid_pinyin_annotation(syl, bool(tone), strict_standalone=True):
            return f"standalone_pinyin:{t}"

    return None


def parse_up_aliases(
    up_alias_specs: Iterable[str],
    global_up_names: Iterable[str],
) -> tuple[list[str], dict[str, list[str]]]:
    global_names: list[str] = []
    for raw in global_up_names:
        for item in raw.split(","):
            name = item.strip()
            if name and name not in global_names:
                global_names.append(name)

    per_source: dict[str, list[str]] = {}
    for spec in up_alias_specs:
        if "=" not in spec:
            for item in spec.split(","):
                name = item.strip()
                if name and name not in global_names:
                    global_names.append(name)
            continue
        prefix, rhs = spec.split("=", 1)
        prefix = prefix.strip()
        names = [x.strip() for x in rhs.split(",") if x.strip()]
        if prefix and names:
            per_source.setdefault(prefix, []).extend(names)
    return global_names, per_source


def compile_alias_regex(names: list[str]) -> re.Pattern[str] | None:
    cleaned = sorted({n.strip() for n in names if n.strip()}, key=len, reverse=True)
    if not cleaned:
        return None
    parts = []
    for name in cleaned:
        esc = re.escape(name)
        # 纯 ASCII 短名加词边界，避免误匹配
        if re.fullmatch(r"[A-Za-z0-9_]+", name):
            parts.append(rf"(?<![A-Za-z0-9_]){esc}(?![A-Za-z0-9_])")
        else:
            parts.append(esc)
    return re.compile("(?i)(?:" + "|".join(parts) + ")")


def apply_rule_filter(
    text: str,
    source_id: str,
    global_alias_re: re.Pattern[str] | None,
    source_alias_res: list[tuple[str, re.Pattern[str]]],
) -> FilterDecision:
    t = text.strip()
    if not t:
        return FilterDecision(True, "rule", "off_topic_meta", "empty_text")

    # 1. 来源专属 UP 别名（如 BV1eT421X7Nc 对应杨颜/颜子/老杨）
    for prefix, pat in source_alias_res:
        if source_id.startswith(prefix):
            m = pat.search(t)
            if m:
                return FilterDecision(
                    True,
                    "rule",
                    "up_mention",
                    f"source_up_alias:{m.group(0)}",
                )

    # 2. 全局 UP 别名
    if global_alias_re is not None:
        m = global_alias_re.search(t)
        if m:
            return FilterDecision(
                True,
                "rule",
                "up_mention",
                f"global_up_alias:{m.group(0)}",
            )

    # 3. 通用高置信度规则（先检查游戏内白名单梗）
    if STORY_ALLOWLIST.search(t):
        return FilterDecision(False, "keep", "keep", "")

    for category, rule_name, pat in RULE_PATTERNS:
        m = pat.search(t)
        if m:
            return FilterDecision(True, "rule", category, f"{rule_name}:{m.group(0)}")

    pron_reason = detect_pronunciation_correction(t)
    if pron_reason is not None:
        return FilterDecision(True, "rule", "pronunciation_correction", pron_reason)

    return FilterDecision(False, "keep", "keep", "")


GEMINI_SYSTEM_PROMPT = """你是游戏剧情弹幕清洗专家。这些弹幕来自 B 站 UP 主游玩/录播《明日方舟》等游戏剧情的视频，我们正在把它们制作成「脱离原视频独立播放的剧情伴玩固定弹幕包」（观众玩游戏或看无解说/AI配音视频时回放）。

你的任务：对每条弹幕判断是否应该 **过滤掉（drop）**。

应当过滤掉（仅返回需要过滤的条目 ID）：
1. `up_mention`：提及或称呼 UP 主本人（含外号/代称如杨颜/颜子/杨小姐/老哥/哥们/他/你明显在指代正在播视频/直播的 UP 主，或评价 UP 主的人设/操作/声音/笑声/破防/口癖）。
2. `commentary_reaction`：明显在接 UP 主的口播梗、吐槽、现场朗读/配音或回应视频画面里内嵌的直播聊天框（例如「←」指向左侧直播聊天框、「看左边」「读得真好」「这配音笑死」「又开始分析」「确实，我也觉得你说的对」「快读下一句」「别念了」），以及针对原主播读错字的读音纠错/生僻字注音（例如「桂棹（zhao）兮兰桨」「zhao吧」「音同照」「高亢（kang）」），离开原视频后观众会一头雾水或违和。
3. `livestream_meta`：直播间互动、刷礼物、点歌、催更、问候、聊直播平台/弹幕氛围本身（如「弹幕好冷清」「弹幕真的闹麻了」「弹幕笑死」「前面的你让我ptsd」）。
4. `playback_meta`：视频播放器/剪辑/画质/声音/倍速/进度条/P数/打卡/重温/防剧透吵架等元信息。
5. `off_topic_meta`：与剧情完全无关的个人日常报时、刷屏广告、无意义乱码。

必须保留（绝对不要过滤！）：
- 所有针对游戏剧情、角色、台词、世界观、立绘、CG、选项、音乐氛围、文案/编剧/游戏官方（如鹰角/海猫）的讨论、吐槽、玩梗、共情、玩文字游戏、角色扮演（如「巨兽：你麦炸了我听不见」）、飞机失速梗（如「PULL UP」）、游戏内设定（如明日方舟干员 U-Official/U酱本身就是游戏内主播）。
- 所有通用的即时情绪刷屏（如「哈哈哈」「草」「？」「卧槽」「泪目」「爆哭」「帅」「可爱」「刀死了」「名场面」「太痛了」「来了」「好家伙」「666」「典」「绷不住了」），即使短小也必须保留——它们是剧情弹幕氛围的核心！
- 存疑时**宁可保留，不要误删**！只过滤你有较高把握确实属于 UP 主/直播间/视频元信息的弹幕。

严格输出 JSON：
{"drop": [{"id": 12, "category": "up_mention|commentary_reaction|livestream_meta|playback_meta|spoiler_meta|off_topic_meta", "reason": "不超过15字的简短原因"}]}
如果本批全部应保留，输出 {"drop": []}。"""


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


def call_gemini_filter_batch(
    *,
    api_key: str,
    model: str,
    batch_items: list[dict],
    source_context: str,
    timeout_s: int = 90,
    max_retries: int = 3,
) -> list[dict]:
    lines_txt = []
    for it in batch_items:
        ctx = f" | 台词:{it['line_ctx']}" if it.get("line_ctx") else ""
        lines_txt.append(f"[{it['id']}] ({it['source_id']}{ctx}) {it['text']}")

    prompt = (
        f"来源背景说明：{source_context}\n"
        f"请审查以下 {len(batch_items)} 条固定弹幕，只返回应当过滤掉的条目：\n\n"
        + "\n".join(lines_txt)
    )

    payload = {
        "system_instruction": {"parts": [{"text": GEMINI_SYSTEM_PROMPT}]},
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": {
            "temperature": 0.1,
            "responseMimeType": "application/json",
        },
    }
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"

    last_err: Exception | None = None
    for attempt in range(1, max_retries + 1):
        try:
            req = urllib.request.Request(
                url,
                data=json.dumps(payload).encode("utf-8"),
                headers={"Content-Type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            candidates = data.get("candidates") or []
            if not candidates:
                raise RuntimeError(f"empty candidates: {str(data)[:240]}")
            text = "".join(
                p.get("text", "")
                for p in (candidates[0].get("content", {}).get("parts") or [])
            ).strip()
            parsed = json.loads(text)
            drops = parsed.get("drop")
            if not isinstance(drops, list):
                raise RuntimeError(f"unexpected JSON structure: {text[:240]}")
            return drops
        except Exception as e:
            last_err = e
            if attempt < max_retries:
                time.sleep(1.5 * attempt)
    raise RuntimeError(f"Gemini batch failed after {max_retries} attempts: {last_err}")


def load_story_context(story_path: Path | None) -> dict[tuple[str, int], str]:
    if story_path is None or not story_path.exists():
        return {}
    out: dict[tuple[str, int], str] = {}
    with story_path.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            key = (str(obj.get("story_id", "")), int(obj.get("line_index", -1)))
            spk = str(obj.get("speaker") or "").strip()
            txt = str(obj.get("text") or "").strip()
            snippet = f"{spk}:{txt}" if spk else txt
            if len(snippet) > 42:
                snippet = snippet[:40] + "…"
            out[key] = snippet
    return out


def filter_danmaku_records(
    records: list[dict],
    *,
    mode: str = "hybrid",
    global_up_names: list[str] | None = None,
    per_source_aliases: dict[str, list[str]] | None = None,
    story_context: dict[tuple[str, int], str] | None = None,
    source_description: str = "",
    gemini_model: str = "gemini-3.5-flash",
    api_key: str | None = None,
    batch_size: int = 100,
    workers: int = 4,
) -> tuple[list[dict], list[dict], dict]:
    global_alias_re = compile_alias_regex(global_up_names or [])
    source_alias_res: list[tuple[str, re.Pattern[str]]] = []
    for prefix, names in (per_source_aliases or {}).items():
        pat = compile_alias_regex(names)
        if pat is not None:
            source_alias_res.append((prefix, pat))

    decisions: list[FilterDecision | None] = [None] * len(records)
    surviving_indices: list[int] = []

    # Stage 1: deterministic rules
    for i, rec in enumerate(records):
        text = str(rec.get("text", ""))
        src = str(rec.get("source_id") or rec.get("source") or "")
        dec = apply_rule_filter(text, src, global_alias_re, source_alias_res)
        if dec.drop:
            decisions[i] = dec
        else:
            surviving_indices.append(i)

    llm_batches_run = 0
    llm_errors: list[str] = []

    # Stage 2: Gemini semantic filter on all rule-surviving records
    if mode == "hybrid" and surviving_indices:
        key = api_key or load_api_key()
        ctx_map = story_context or {}
        src_desc = source_description or (
            "多来源 B 站剧情视频聚合弹幕；部分来源为直播实况解说（可能含观众与主播对话/吐槽主播），"
            "部分来源为纯剧情无解说录播。"
        )
        batches: list[list[dict]] = []
        for pos in range(0, len(surviving_indices), batch_size):
            chunk_ids = surviving_indices[pos : pos + batch_size]
            batch_items = []
            for idx in chunk_ids:
                r = records[idx]
                story_key = (str(r.get("story_id", "")), int(r.get("line_index", -1)))
                batch_items.append(
                    {
                        "id": idx,
                        "source_id": str(r.get("source_id") or r.get("source") or ""),
                        "line_ctx": ctx_map.get(story_key, ""),
                        "text": str(r.get("text", "")),
                    }
                )
            batches.append(batch_items)

        def run_one(b_idx: int, items: list[dict]) -> tuple[int, list[dict]]:
            drops = call_gemini_filter_batch(
                api_key=key,
                model=gemini_model,
                batch_items=items,
                source_context=src_desc,
            )
            return b_idx, drops

        valid_id_set = set(surviving_indices)
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, workers)) as ex:
            futs = [ex.submit(run_one, bi, b) for bi, b in enumerate(batches)]
            for fut in concurrent.futures.as_completed(futs):
                try:
                    _bi, drops = fut.result()
                    llm_batches_run += 1
                    for item in drops:
                        if not isinstance(item, dict):
                            continue
                        rid = item.get("id")
                        if not isinstance(rid, int) or rid not in valid_id_set:
                            continue
                        cat = str(item.get("category") or "off_topic_meta").strip()
                        reason = str(item.get("reason") or "semantic_meta").strip()
                        decisions[rid] = FilterDecision(True, "llm", cat, reason)
                except Exception as e:
                    llm_errors.append(str(e))

    kept: list[dict] = []
    dropped: list[dict] = []
    stage_counts: Counter[str] = Counter()
    category_counts: Counter[str] = Counter()
    per_source_before: Counter[str] = Counter()
    per_source_after: Counter[str] = Counter()
    per_source_dropped_rule: Counter[str] = Counter()
    per_source_dropped_llm: Counter[str] = Counter()

    for i, rec in enumerate(records):
        src = str(rec.get("source_id") or rec.get("source") or "unknown")
        per_source_before[src] += 1
        dec = decisions[i]
        if dec is not None and dec.drop:
            stage_counts[dec.stage] += 1
            category_counts[dec.category] += 1
            if dec.stage == "rule":
                per_source_dropped_rule[src] += 1
            else:
                per_source_dropped_llm[src] += 1
            drec = dict(rec)
            drec["filter_stage"] = dec.stage
            drec["filter_category"] = dec.category
            drec["filter_reason"] = dec.reason
            dropped.append(drec)
        else:
            per_source_after[src] += 1
            kept.append(rec)

    stats = {
        "mode": mode,
        "gemini_model": gemini_model if mode == "hybrid" else None,
        "total_before": len(records),
        "total_after": len(kept),
        "total_dropped": len(dropped),
        "drop_ratio": round(len(dropped) / max(1, len(records)), 4),
        "dropped_by_stage": dict(stage_counts),
        "dropped_by_category": dict(category_counts),
        "per_source": {
            src: {
                "before": per_source_before[src],
                "after": per_source_after[src],
                "dropped_total": per_source_before[src] - per_source_after[src],
                "dropped_rule": per_source_dropped_rule[src],
                "dropped_llm": per_source_dropped_llm[src],
                "drop_ratio": round(
                    (per_source_before[src] - per_source_after[src])
                    / max(1, per_source_before[src]),
                    4,
                ),
            }
            for src in sorted(per_source_before.keys())
        },
        "llm_batches_run": llm_batches_run,
        "llm_errors": llm_errors,
    }
    return kept, dropped, stats


def build_report_markdown(
    stats: dict,
    dropped: list[dict],
    kept: list[dict],
    sample_size: int = 30,
    seed: int = 20261204,
) -> tuple[str, dict]:
    rng = random.Random(seed)
    dropped_rule = [d for d in dropped if d.get("filter_stage") == "rule"]
    dropped_llm = [d for d in dropped if d.get("filter_stage") == "llm"]

    half = max(1, sample_size // 2)
    sample_rule = rng.sample(dropped_rule, min(half, len(dropped_rule)))
    sample_llm = rng.sample(dropped_llm, min(sample_size - len(sample_rule), len(dropped_llm)))
    sample_kept = rng.sample(kept, min(sample_size, len(kept)))

    samples = {
        "dropped_rule_sample": [
            {
                "source_id": d.get("source_id"),
                "story_id": d.get("story_id"),
                "line_index": d.get("line_index"),
                "text": d.get("text"),
                "category": d.get("filter_category"),
                "reason": d.get("filter_reason"),
            }
            for d in sample_rule
        ],
        "dropped_llm_sample": [
            {
                "source_id": d.get("source_id"),
                "story_id": d.get("story_id"),
                "line_index": d.get("line_index"),
                "text": d.get("text"),
                "category": d.get("filter_category"),
                "reason": d.get("filter_reason"),
            }
            for d in sample_llm
        ],
        "kept_sample": [
            {
                "source_id": k.get("source_id"),
                "story_id": k.get("story_id"),
                "line_index": k.get("line_index"),
                "text": k.get("text"),
            }
            for k in sample_kept
        ],
    }

    lines = [
        "# 固定弹幕语义过滤报告",
        "",
        f"- 过滤模式：`{stats['mode']}`"
        + (f"（模型：`{stats['gemini_model']}`）" if stats.get("gemini_model") else ""),
        f"- 过滤前：**{stats['total_before']}** 条",
        f"- 过滤后：**{stats['total_after']}** 条",
        f"- 共滤除：**{stats['total_dropped']}** 条（{stats['drop_ratio']*100:.2f}%）",
        f"  - 规则阶段：`{stats['dropped_by_stage'].get('rule', 0)}` 条",
        f"  - 语义模型阶段：`{stats['dropped_by_stage'].get('llm', 0)}` 条",
        "",
        "## 按来源统计",
        "",
        "| 来源 | 过滤前 | 过滤后 | 规则滤除 | 语义滤除 | 总滤除占比 |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for src, s in stats["per_source"].items():
        lines.append(
            f"| `{src}` | {s['before']} | {s['after']} | {s['dropped_rule']} | {s['dropped_llm']} | {s['drop_ratio']*100:.2f}% |"
        )

    lines += [
        "",
        "## 按过滤类别统计",
        "",
        "| 类别 | 条数 |",
        "|---|---:|",
    ]
    for cat, cnt in sorted(stats["dropped_by_category"].items(), key=lambda kv: -kv[1]):
        lines.append(f"| `{cat}` | {cnt} |")

    lines += ["", f"## 规则阶段滤除抽样（{len(sample_rule)} 条）", ""]
    for d in sample_rule:
        lines.append(
            f"- `[{d.get('source_id')} #{d.get('line_index')}]` `{d.get('filter_category')}` ({d.get('filter_reason')}): {d.get('text')}"
        )

    lines += ["", f"## 语义模型阶段滤除抽样（{len(sample_llm)} 条）", ""]
    for d in sample_llm:
        lines.append(
            f"- `[{d.get('source_id')} #{d.get('line_index')}]` `{d.get('filter_category')}` ({d.get('filter_reason')}): {d.get('text')}"
        )

    lines += ["", f"## 保留弹幕随机抽样（{len(sample_kept)} 条，核查漏滤）", ""]
    for k in sample_kept:
        lines.append(
            f"- `[{k.get('source_id')} #{k.get('line_index')}]` {k.get('text')}"
        )

    return "\n".join(lines) + "\n", samples


# ---------------------------------------------------------------------------
# P2-2: W9 一致的热度 + 独立性降密度挑选策略（不均匀抽样，去重去碎片）
# ---------------------------------------------------------------------------

_TRAD_TO_SIMP = str.maketrans({
    "戰": "战", "爭": "争", "獸": "兽", "說": "说", "這": "这", "個": "个",
    "們": "们", "嗎": "吗", "麼": "么", "來": "来", "為": "为", "發": "发",
    "擊": "击", "無": "无", "時": "时", "點": "点", "會": "会", "對": "对",
    "開": "开", "關": "关", "裡": "里", "裏": "里", "學": "学", "國": "国",
    "機": "机", "氣": "气", "進": "进", "過": "过", "還": "还", "沒": "没",
    "動": "动", "實": "实", "體": "体", "見": "见", "聽": "听", "寫": "写",
    "讀": "读", "問": "问", "題": "题", "聲": "声", "應": "应", "該": "该",
    "樣": "样", "頭": "头", "難": "难", "龍": "龙", "劍": "剑", "彈": "弹",
    "號": "号", "總": "总", "終": "终", "與": "与", "車": "车", "砲": "炮",
    "飛": "飞", "艇": "艇", "艦": "舰", "裝": "装", "傳": "传", "萬": "万",
    "歲": "岁", "經": "经", "網": "网", "腦": "脑",
})

_IGNORABLE_PUNCT = frozenset(
    "!?.,:;~-_/\\\"'`()[]<>{}。，、：；～…·—“”‘’（）【】《》「」『』"
)

_COUNT_SUFFIX_RE = re.compile(r"\s*[×x]\d+\s*$")
_DANGLING_REPLY_PREFIX_RE = re.compile(
    r"^(?:[↑↓←→]|前面的|楼上|楼下|上面|下面|确实|是的|对的|我也|不是[，, ]|是一直|就是|还是|"
    r"但是|所以|因为|而且|不过|其实|还有|原来|难怪|怪不得|同感|\+1|附议|同意|赞同|那倒|也不)"
)
_SCREEN_EFFECT_SETTING_RE = re.compile(r"(?:地震了|震屏|屏幕[在都]?抖|晃瞎|晃晕|闪瞎)")
_ELONGATED_LATIN_RE = re.compile(r"(?i)([a-z])\1{3,}")
_HANZI_RE = re.compile(r"[\u4e00-\u9fff]")


def normalize_for_dedup(raw: str) -> str:
    """与 W9 `crates/dmc-overlay/src/dedup.rs` 完全对齐的弹幕归一化算法。"""
    base = _COUNT_SUFFIX_RE.sub("", str(raw or "").strip()).strip()
    if not base:
        return ""

    chars: list[str] = []
    for ch in base:
        if ch.isspace() or ch in ("\u3000", "\u200b"):
            continue
        code = ord(ch)
        if 0xFF01 <= code <= 0xFF5E:
            ch = chr(code - 0xFEE0)
        ch = ch.lower().translate(_TRAD_TO_SIMP)
        chars.append(ch)

    # Strip trailing meme tags like `(bushi)`, `[doge]`, `(` when prefix >= 4 chars
    while chars:
        if chars[-1] in ("(", "[", "【", "（") and len(chars) > 4:
            chars.pop()
            continue
        pair = {")": "(", "]": "[", "】": "【", "）": "（"}.get(chars[-1])
        if pair is None:
            break
        open_pos = -1
        for i in range(len(chars) - 2, -1, -1):
            if chars[i] == pair:
                open_pos = i
                break
        if open_pos >= 4 and (len(chars) - (open_pos + 2)) <= 8:
            chars = chars[:open_pos]
            continue
        break

    out: list[str] = []
    prev: str | None = None
    run_len = 0
    for ch in chars:
        if ch in _IGNORABLE_PUNCT:
            continue
        if ch == prev:
            run_len += 1
            if run_len <= 2:
                out.append(ch)
        else:
            prev = ch
            run_len = 1
            out.append(ch)

    if not out:
        prev_p: str | None = None
        for ch in chars:
            if ch != prev_p:
                out.append(ch)
                prev_p = ch
    return "".join(out)


def _levenshtein(a: str, b: str) -> int:
    if not a:
        return len(b)
    if not b:
        return len(a)
    prev = list(range(len(b) + 1))
    curr = [0] * (len(b) + 1)
    for i, ac in enumerate(a):
        curr[0] = i + 1
        for j, bc in enumerate(b):
            cost = 0 if ac == bc else 1
            curr[j + 1] = min(prev[j + 1] + 1, curr[j] + 1, prev[j] + cost)
        prev, curr = curr, prev
    return prev[-1]


def are_similar_danmaku(norm_a: str, norm_b: str) -> bool:
    """与 W9 `crates/dmc-overlay/src/dedup.rs::are_similar` 完全一致的近似句判定。"""
    if not norm_a or not norm_b:
        return False
    if norm_a == norm_b:
        return True
    min_len = min(len(norm_a), len(norm_b))
    max_len = max(len(norm_a), len(norm_b))
    if min_len < 4:
        return False
    digits_a = "".join(c for c in norm_a if c.isdigit())
    digits_b = "".join(c for c in norm_b if c.isdigit())
    if digits_a != digits_b:
        return False
    len_ratio = min_len / float(max_len)
    if len_ratio < 0.65:
        return False
    if min_len >= 5 and len_ratio >= 0.68 and (norm_a in norm_b or norm_b in norm_a):
        return True
    dist = _levenshtein(norm_a, norm_b)
    sim = 1.0 - (dist / float(max_len))
    if max_len >= 6:
        return sim >= 0.75
    return min_len >= 5 and dist <= 1


def compute_w9_heat_score(
    *,
    priority: int = 0,
    merged_count: int = 1,
    repeat_count: int = 1,
    weight: int = 5,
) -> float:
    """与 W9 `crates/dmc-overlay/src/scheduler.rs::compute_heat_score` 一致的热度公式。"""
    priority_boost = max(0, int(priority)) * 2.5
    mc = max(1, int(merged_count))
    rc = max(1, int(repeat_count))
    total_count = float(max(rc, mc, 1))
    repeat_score = (total_count - 1.0) * 18.0 / (1.0 + 0.15 * (total_count - 1.0)) + max(0, mc - 1) * 6.0
    w_clamped = max(1, min(15, int(weight)))
    weight_score = w_clamped * 1.5
    return priority_boost + repeat_score + weight_score


def compute_independence_score(text: str, cluster_size: int = 1) -> float:
    """评估单条弹幕在低密度下的语境独立性与自然观感（惩罚碎片、接话、纯拟声、冗长书面语）。"""
    t = str(text or "").strip()
    if not t:
        return -100.0
    score = 0.0
    n_chars = len(t)
    n_hanzi = len(_HANZI_RE.findall(t))

    # 1. 强惩罚：依赖前文/相邻弹幕的接话碎片（如「是一直都小」「前面的说错了」）
    if _DANGLING_REPLY_PREFIX_RE.search(t):
        score -= 22.0

    # 2. 强惩罚：跨视频画面设置敏感吐槽（如开/关震屏）
    if _SCREEN_EFFECT_SETTING_RE.search(t):
        score -= 14.0

    # 3. 强惩罚：纯拉丁/拟声拉长串（如 hughhhhhh / AUGHHHHH！）在稀疏密度下单看极像音频转写
    if n_hanzi == 0:
        score -= 34.0 if _ELONGATED_LATIN_RE.search(t) else 20.0
    elif _ELONGATED_LATIN_RE.search(t):
        score -= 18.0

    # 4. 惩罚极短孤立碎片（无共识簇支撑时容易不知所云）与过长书面语录
    if n_chars <= 3 and cluster_size <= 1:
        score -= 6.0
    elif 4 <= n_chars <= 18 and n_hanzi >= 3:
        score += 8.0
    elif 19 <= n_chars <= 24:
        score += 2.0
    elif n_chars > 24:
        score -= 10.0
        if t.endswith("。"):
            score -= 6.0

    # 5. 书面句号结尾的整句语录在极低密度下容易显“台词库搬运感”
    if n_chars >= 16 and t.endswith("。"):
        score -= 6.0

    # 6. 轻度奖励地道口语/角色代入表达（仅限含中文语义的弹幕，避免奖励纯拟声感叹号）
    if n_hanzi >= 2 and any(tok in t for tok in ("：", ":", "？", "?", "！", "!", "哈", "呜", "草", "笑", "可爱", "泪", "（", "(")):
        score += 3.5

    return score


def select_danmaku_by_heat_and_independence(
    records: list[dict],
    target_count: int,
    *,
    time_key: str = "t_sec",
    text_key: str = "text",
    cluster_window_secs: float = 12.0,
    drop_pronunciation: bool = True,
) -> list[dict]:
    """按 W9 一致的热度（共识簇大小/merged_count/B站 weight）+ 独立性挑选 top-k 弹幕。

    与暴力均匀抽样不同：
    1. 自动剔除读音纠错/注音残余；
    2. 对时间邻近的相同/近似弹幕聚簇计算真实共识热度，并在每簇只选 1 条最佳代表；
    3. 结合独立性分惩罚孤立接话碎片、纯拟声词与冗长书面语录；
    4. 通过软时间分散惩罚避免全部挤在同一秒，同时严格禁止选出语义重复条目。
    """
    if target_count <= 0 or not records:
        return []

    def _get_t(r: dict) -> float:
        if time_key in r:
            val = float(r[time_key])
            return val / 1000.0 if time_key.endswith("_ms") else val
        if "progress_ms" in r:
            return float(r["progress_ms"]) / 1000.0
        if "offset_ms" in r:
            return float(r["offset_ms"]) / 1000.0
        return 0.0

    prepared: list[dict] = []
    for idx, rec in enumerate(records):
        txt = str(rec.get(text_key) or rec.get("content") or "").strip()
        if not txt:
            continue
        if drop_pronunciation and detect_pronunciation_correction(txt) is not None:
            continue
        t_val = _get_t(rec)
        norm = normalize_for_dedup(txt)
        prepared.append({
            "idx": idx,
            "rec": rec,
            "t": t_val,
            "text": txt,
            "norm": norm,
            "weight": int(rec.get("weight", 5) or 5),
            "merged_count": max(1, int(rec.get("merged_count", 1) or 1)),
            "priority": int(rec.get("priority", 0) or 0),
        })

    if len(prepared) <= target_count:
        prepared.sort(key=lambda x: (x["t"], x["idx"]))
        return [x["rec"] for x in prepared]

    prepared.sort(key=lambda x: (x["t"], x["idx"]))

    # Step 1: 近似句聚簇（同时间窗内合并统计共识热度）
    clusters: list[list[dict]] = []
    for item in prepared:
        placed = False
        for cl in clusters:
            rep = cl[0]
            if abs(item["t"] - rep["t"]) <= cluster_window_secs and are_similar_danmaku(item["norm"], rep["norm"]):
                cl.append(item)
                placed = True
                break
        if not placed:
            clusters.append([item])

    # Step 2: 每个共识簇选出最佳代表并计算综合分
    candidates: list[dict] = []
    for cl in clusters:
        cluster_repeat = sum(x["merged_count"] for x in cl)
        max_mc = max(x["merged_count"] for x in cl)
        best_item = None
        best_score = -1e9
        for x in cl:
            heat = compute_w9_heat_score(
                priority=x["priority"],
                merged_count=max_mc,
                repeat_count=cluster_repeat,
                weight=x["weight"],
            )
            indep = compute_independence_score(x["text"], cluster_size=cluster_repeat)
            sc = heat + indep
            if sc > best_score:
                best_score = sc
                best_item = x
        assert best_item is not None
        candidates.append({
            **best_item,
            "cluster_size": cluster_repeat,
            "base_score": best_score,
        })

    # Step 3: 贪心挑选 top-k（兼顾热度独立性、全局语义去重与时间分布均衡）
    t_min = min(c["t"] for c in candidates)
    t_max = max(c["t"] for c in candidates)
    span = max(1.0, t_max - t_min)
    min_gap = max(2.2, 0.45 * span / float(target_count))

    selected: list[dict] = []
    remaining = list(candidates)

    while len(selected) < target_count and remaining:
        best_pos = -1
        best_eff = -1e18
        for pos, cand in enumerate(remaining):
            # 全局防重复：避免跨窗口选中近似复读弹幕
            if any(are_similar_danmaku(cand["norm"], s["norm"]) for s in selected):
                continue
            # 同梗族去重惩罚：避免低密度下同一短梗（如「会赢的」及其变体）占据多条配额
            meme_pen = 0.0
            cn = cand["norm"]
            if len(cn) >= 3:
                for s in selected:
                    sn = s["norm"]
                    if len(sn) >= 3 and (cn in sn or sn in cn):
                        meme_pen += 28.0
            # 软时间分散惩罚：避免所有弹幕扎堆在同一秒
            crowd_pen = 0.0
            for s in selected:
                dt = abs(cand["t"] - s["t"])
                if dt < min_gap:
                    crowd_pen += 12.0 * (1.0 - dt / min_gap)
            eff = cand["base_score"] - crowd_pen - meme_pen
            if eff > best_eff:
                best_eff = eff
                best_pos = pos
        if best_pos < 0:
            break
        selected.append(remaining.pop(best_pos))

    # 若去重后仍不足 target_count（极少数全片高度复读场景），按剩余分补齐
    if len(selected) < target_count and remaining:
        remaining.sort(key=lambda c: -c["base_score"])
        for cand in remaining:
            if len(selected) >= target_count:
                break
            selected.append(cand)

    selected.sort(key=lambda x: (x["t"], x["idx"]))
    return [x["rec"] for x in selected]


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="固定弹幕轨语义过滤（规则 + Gemini 混合去噪）")
    ap.add_argument("--input", type=Path, required=True, help="输入 W4 固定弹幕轨 JSONL")
    ap.add_argument("-o", "--output", type=Path, required=True, help="过滤后保留的 JSONL")
    ap.add_argument("--dropped", type=Path, help="被滤除条目及原因 JSONL")
    ap.add_argument("--report-json", type=Path, help="完整统计与抽样 JSON 报告")
    ap.add_argument("--report-md", type=Path, help="可读 Markdown 报告")
    ap.add_argument("--story", type=Path, help="可选剧情台词库 JSONL（给语义模型提供台词上下文）")
    ap.add_argument(
        "--mode",
        choices=["rules", "hybrid"],
        default="hybrid",
        help="过滤模式：rules（纯规则离线）或 hybrid（规则+Gemini语义精筛）",
    )
    ap.add_argument(
        "--up-alias",
        action="append",
        default=[],
        help="按来源指定 UP 主别名，格式 SOURCE_PREFIX=名1,名2（可多次传入）",
    )
    ap.add_argument(
        "--up-name",
        action="append",
        default=[],
        help="全局 UP 主名/昵称（逗号分隔或多次传入）",
    )
    ap.add_argument(
        "--source-desc",
        default="",
        help="给 Gemini 的来源背景说明（如哪些来源是直播解说、哪些是纯录播）",
    )
    ap.add_argument("--gemini-model", default="gemini-3.5-flash")
    ap.add_argument("--key-file", type=Path, help="Gemini API key 文件路径")
    ap.add_argument("--batch-size", type=int, default=100)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--sample-size", type=int, default=30)
    ap.add_argument("--seed", type=int, default=20261204)
    ap.add_argument(
        "--density",
        type=float,
        help="可选：过滤后按热度与独立性降密度保留比例（0.0..1.0，不均匀抽样）",
    )
    ap.add_argument(
        "--max-count",
        type=int,
        help="可选：过滤后按热度与独立性保留最多 N 条（不均匀抽样）",
    )
    args = ap.parse_args(argv)

    records: list[dict] = []
    with args.input.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line or line.startswith("#") or line.startswith("//"):
                continue
            records.append(json.loads(line))

    global_names, per_source = parse_up_aliases(args.up_alias, args.up_name)
    story_ctx = load_story_context(args.story)
    api_key = load_api_key(args.key_file) if args.mode == "hybrid" else None

    kept, dropped, stats = filter_danmaku_records(
        records,
        mode=args.mode,
        global_up_names=global_names,
        per_source_aliases=per_source,
        story_context=story_ctx,
        source_description=args.source_desc,
        gemini_model=args.gemini_model,
        api_key=api_key,
        batch_size=args.batch_size,
        workers=args.workers,
    )

    if args.density is not None or args.max_count is not None:
        target = len(kept)
        if args.density is not None:
            target = min(target, max(1, int(round(len(kept) * max(0.0, min(1.0, args.density))))))
        if args.max_count is not None:
            target = min(target, max(0, args.max_count))
        if target < len(kept):
            kept = select_danmaku_by_heat_and_independence(
                kept,
                target,
                time_key="source_progress_ms" if kept and "source_progress_ms" in kept[0] else "offset_ms",
            )
            stats["density_selected_after"] = len(kept)

    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("w", encoding="utf-8") as fh:
        for rec in kept:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")

    if args.dropped is not None:
        args.dropped.parent.mkdir(parents=True, exist_ok=True)
        with args.dropped.open("w", encoding="utf-8") as fh:
            for rec in dropped:
                fh.write(json.dumps(rec, ensure_ascii=False) + "\n")

    md_text, samples = build_report_markdown(
        stats, dropped, kept, sample_size=args.sample_size, seed=args.seed
    )
    full_report = dict(stats)
    full_report["samples"] = samples

    if args.report_json is not None:
        args.report_json.parent.mkdir(parents=True, exist_ok=True)
        args.report_json.write_text(
            json.dumps(full_report, ensure_ascii=False, indent=2), encoding="utf-8"
        )
    if args.report_md is not None:
        args.report_md.parent.mkdir(parents=True, exist_ok=True)
        args.report_md.write_text(md_text, encoding="utf-8")

    print(json.dumps(stats, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
