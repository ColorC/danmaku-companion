#!/usr/bin/env python3
"""弹幕密度爆点检测与同义梗类聚类（W5a 公式化弹幕流水线）。

功能：
1. 读取 Edge 桥拉取的 `p*.danmaku.jsonl`（每行含 progress_ms / content / mode / color 等）。
2. 过滤指名 UP 主、B 站三连/打卡/求 BGM/直播间元信息等非玩法弹幕。
3. 以滑窗弹幕密度检测局部峰值（爆点），支持自适应阈值与最小峰距合并。
4. 对每个爆点附近的弹幕进行规范化、同义刷屏折叠与相似度聚类，产出结构化梗类及干净代表弹幕池。
"""
from __future__ import annotations

import argparse
import json
import math
import re
import sys
from collections import Counter, defaultdict
from dataclasses import asdict, dataclass
from difflib import SequenceMatcher
from pathlib import Path

# 明显的 B 站平台/直播间/UP 主元信息噪声（不进入公式化弹幕池，也不应驱动玩法爆点）
META_NOISE_PATTERNS = [
    r"(?:一键)?三连|投币|点赞|收藏|关注|充电|白嫖|下次一定",
    r"(?:up|UP|Up)主?|阿婆主|主播|直播间|录播|切片|剪辑|后期|字幕组|攻略组",
    r"封面|标题党|催更|更新了|热乎|前排|打卡|报到|签到|来了来了|到此一游|^第[一二三123][!！。\s]*$",
    r"(?:求|什么|问下)?\s*(?:bgm|BGM|歌名|配乐|曲名|什么歌)|听歌识曲",
    r"片头|片尾|空降|指路|感谢指路|进度条|广告|恰饭|水印|画质|清晰度|音画|卡顿|卡了",
    r"粉丝|点赞过|百万播放|考古|几年了|202\d年|201\d年|回来看",
    r"抄作业|借干员|助战|练度不够|专精|模组几级|没这个干员|缺.*怎么办",
]
META_NOISE_RE = re.compile("|".join(META_NOISE_PATTERNS), re.IGNORECASE)

# 仅在进入代表弹幕池时过滤（爆点检测阶段保留，因为本身能反映玩家情绪）
POOL_EXCLUDE_RE = re.compile(
    r"高能预警|前方高能|名场面|打卡|已阅|路过|感谢|辛苦了|加油|大佬|太强了大佬|膜拜大佬|牛逼大佬|作者",
    re.IGNORECASE,
)

# 同义刷屏梗类映射表（按优先顺序匹配）
CANONICAL_MEME_GROUPS: list[tuple[str, list[str]]] = [
    ("翻车/寄了/重开", [
        "寄", "gg", "翻车", "完蛋", "裂开", "没了", "重开", "重来", "演习",
        "红温", "破防", "玉玉", "完了", "全没了", "暴毙", "团灭", "团灭发动机",
        "失败", "行动失败", "作战失败", "再见", "拜拜", "晚安", "抬走", "下一位",
    ]),
    ("漏怪/掉血/蓝门", [
        "漏", "漏怪", "漏了", "放生", "进蓝门", "蓝门", "进门", "掉了", "掉血",
        "扣血", "吃我", "门卫", "守门", "放过去", "放了", "给过",
    ]),
    ("极限/丝血/惊险", [
        "极限", "丝血", "好险", "差点", "险些", "心脏", "心率", "心跳", "吓死",
        "救命", "救救", "卡帧", "卡点", "零点几", "一帧", "差一点", "救回",
        "活了", "活下来", "没死", "极限撤退", "卡费", "没费", "手忙脚乱", "来不及",
    ]),
    ("核爆/清屏/大招爆发", [
        "核爆", "秒了", "瞬秒", "蒸发", "融化", "清屏", "一刀", "一炮", "真银斩",
        "火山", "黄昏", "开大", "大招", "终结技", "连携", "爆发", "爆了", "炸了",
        "伤害", "数值", "破亿", "万亿", "上限", "数字", "暴击", "满屏", "处决", "失衡",
    ]),
    ("通关/胜利/拿下", [
        "过啦", "过了", "通关", "拿下", "稳了", "好耶", "赢了", "赢麻", "胜利",
        "完结", "撒花", "恭贺", "恭喜", "登顶", "首杀", "成功", "搞定", "结束了",
    ]),
    ("Boss登场/转阶段/机制", [
        "二阶段", "三阶段", "转阶段", "变身", "登场", "出场", "boss", "警告",
        "warning", "大招来了", "躲", "快躲", "机制", "全屏", "激光", "火球",
        "火雨", "飞天", "锁血", "无敌", "重生", "复活", "起立",
    ]),
    ("肉鸽/商店/经济/胡牌", [
        "藏品", "收藏品", "希望", "源石锭", "商店", "行商", "买买买", "抢劫",
        "打劫", "刷新", "d牌", "三星", "合成", "羁绊", "发财", "暴富", "天胡",
        "胡了", "出金", "非酋", "欧皇", "赌狗", "不期而遇", "树洞", "坍缩",
        "启示", "构想", "结局", "投资", "利息", "金币", "破产", "没钱", "穷",
    ]),
    ("刮痧/抛光/打不动", [
        "刮痧", "抛光", "打不动", "伤害呢", "不掉血", "回血", "回满了", "白打",
        "坐牢", "折磨", "永控", "控死", "罚站", "动不了",
    ]),
    ("神操作/惊叹/夸赞", [
        "666", "nb", "牛逼", "牛啊", "牛", "卧槽", "我靠", "我去", "我超",
        "离谱", "逆天", "神了", "神仙", "帅", "优雅", "艺术", "教科书",
        "好强", "好猛", "太猛", "绝了", "好活", "天花板", "含金量", "神操作",
        "无敌", "震撼", "恐怖", "吓人", "什么怪物",
    ]),
    ("爆笑/生草/绷不住", [
        "哈哈", "233", "笑死", "绷不住", "难绷", "草", "艹", "生草", "乐",
        "乐死", "哈哈哈哈", "笑惨", "喜剧", "整活", "节目效果", "小丑", "抽象",
    ]),
    ("问号/疑惑/震惊", [
        "?", "？", "啥", "什么鬼", "咋回事", "怎么回事", "这也能", "啊这",
        "啊?", "啊？", "不是", "凭什么", "为什么", "离大谱", "看不懂", "发生了什么",
    ]),
]


@dataclass
class MemeCluster:
    label: str
    count: int
    share: float
    samples: list[str]


@dataclass
class DanmakuPeak:
    peak_id: str
    t_peak_s: float
    t_start_s: float
    t_end_s: float
    danmaku_count: int
    density_per_sec: float
    z_score: float
    clusters: list[MemeCluster]


def fullwidth_to_halfwidth(text: str) -> str:
    out = []
    for ch in text:
        code = ord(ch)
        if code == 0x3000:
            out.append(" ")
        elif 0xFF01 <= code <= 0xFF5E:
            out.append(chr(code - 0xFEE0))
        else:
            out.append(ch)
    return "".join(out)


def normalize_danmaku(text: str) -> str:
    """将弹幕归一成用于同义折叠和聚类的标准形式。"""
    s = fullwidth_to_halfwidth(text).strip().lower()
    # 折叠拉长重复单字/双字，如 哈哈哈哈哈 -> 哈哈，666666 -> 666，？？？？ -> ?
    s = re.sub(r"([?？!！~～.。,，、])\1+", r"\1", s)
    s = re.sub(r"哈{2,}", "哈哈", s)
    s = re.sub(r"草{2,}", "草", s)
    s = re.sub(r"艹{2,}", "艹", s)
    s = re.sub(r"6{3,}", "666", s)
    s = re.sub(r"23{2,}", "233", s)
    s = re.sub(r"寄{2,}", "寄", s)
    s = re.sub(r"啊{2,}", "啊啊", s)
    s = re.sub(r"牛{2,}", "牛", s)
    s = re.sub(r"w{3,}", "www", s)
    s = re.sub(r"\s+", " ", s)
    return s


def is_meta_noise(text: str, owner_name: str | None = None) -> bool:
    t = text.strip()
    if not t:
        return True
    if META_NOISE_RE.search(t):
        return True
    if owner_name:
        clean_owner = re.sub(r"[_—\-\s]+", "", owner_name.strip())
        stem = re.sub(r"(?:同学|攻略组|实验组|解说|实况|官方|频道|工作室)$", "", clean_owner)
        for cand in (clean_owner, stem):
            if len(cand) >= 2 and cand.lower() in t.lower():
                return True
    return False


def is_pool_eligible(text: str, owner_name: str | None = None) -> bool:
    t = text.strip()
    if len(t) < 1 or len(t) > 28:
        return False
    if is_meta_noise(t, owner_name=owner_name):
        return False
    if POOL_EXCLUDE_RE.search(t):
        return False
    # 过滤纯时间点或纯网址/编号
    if re.fullmatch(r"[\d:：.\-\s]+", t):
        return False
    if "http" in t.lower() or "bv1" in t.lower():
        return False
    return True


def classify_canonical_meme(norm_text: str) -> str | None:
    if not norm_text:
        return None
    stripped = re.sub(r"[!！~～.。,，、\s]+", "", norm_text)
    if stripped and set(stripped) <= {"?", "？"}:
        return "问号/疑惑/震惊"
    for label, keywords in CANONICAL_MEME_GROUPS:
        for kw in keywords:
            if kw in norm_text:
                return label
    return None


def cluster_danmaku_texts(
    texts: list[str],
    *,
    owner_name: str | None = None,
    max_clusters: int = 5,
    max_samples_per_cluster: int = 8,
    sim_threshold: float = 0.58,
) -> list[MemeCluster]:
    """把一个峰值窗口内的弹幕按规范化梗类与文本相似度聚类。"""
    if not texts:
        return []

    grouped_raw: dict[str, list[str]] = defaultdict(list)
    unclassified: list[tuple[str, str]] = []  # (norm, raw)

    for raw in texts:
        raw_clean = raw.strip()
        if not raw_clean or is_meta_noise(raw_clean, owner_name=owner_name):
            continue
        norm = normalize_danmaku(raw_clean)
        if not norm:
            continue
        label = classify_canonical_meme(norm)
        if label is not None:
            grouped_raw[label].append(raw_clean)
        else:
            unclassified.append((norm, raw_clean))

    # 对未命中的具体梗（如干员名、Boss 名、特定招式词）做贪心文本聚类
    dynamic_clusters: list[tuple[str, list[str]]] = []  # (rep_norm, raws)
    for norm, raw_clean in unclassified:
        placed = False
        for rep_norm, raws in dynamic_clusters:
            if norm == rep_norm or (
                min(len(norm), len(rep_norm)) >= 2
                and (
                    norm in rep_norm
                    or rep_norm in norm
                    or SequenceMatcher(None, norm, rep_norm).ratio() >= sim_threshold
                )
            ):
                raws.append(raw_clean)
                placed = True
                break
        if not placed:
            dynamic_clusters.append((norm, [raw_clean]))

    for rep_norm, raws in dynamic_clusters:
        if len(raws) >= 2:
            # 用该簇里最高频的短句作标签
            top_phrase = Counter(raws).most_common(1)[0][0][:18]
            grouped_raw[f"高频梗:{top_phrase}"].extend(raws)
        else:
            grouped_raw["其他零散讨论"].extend(raws)

    total = sum(len(v) for v in grouped_raw.values())
    if total == 0:
        return []

    ranked = sorted(grouped_raw.items(), key=lambda kv: (kv[0] != "其他零散讨论", len(kv[1])), reverse=True)
    out: list[MemeCluster] = []
    for label, raws in ranked[:max_clusters]:
        # 优先挑选干净、符合代表弹幕池资格且出现频次高的短句
        eligible_counts = Counter(r for r in raws if is_pool_eligible(r, owner_name=owner_name))
        if not eligible_counts:
            eligible_counts = Counter(raws)
        samples: list[str] = []
        seen_norm: set[str] = set()
        for txt, _ in eligible_counts.most_common(max_samples_per_cluster * 4):
            n = normalize_danmaku(txt)
            if n in seen_norm:
                continue
            seen_norm.add(n)
            samples.append(txt)
            if len(samples) >= max_samples_per_cluster:
                break
        out.append(
            MemeCluster(
                label=label,
                count=len(raws),
                share=round(len(raws) / total, 4),
                samples=samples,
            )
        )
    return out


def load_danmaku_jsonl(path: Path) -> list[dict]:
    items = []
    with path.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            items.append(json.loads(line))
    items.sort(key=lambda e: int(e.get("progress_ms") or 0))
    return items


def detect_peaks(
    danmaku_items: list[dict],
    *,
    duration_s: float | None = None,
    owner_name: str | None = None,
    window_s: int = 6,
    min_distance_s: int = 12,
    min_z: float = 1.6,
    min_count: int = 8,
    ignore_head_s: float = 6.0,
    max_peaks: int = 25,
) -> dict:
    """按滑窗弹幕密度检测峰值时段，并输出每个峰值的梗类聚类结果。"""
    filtered: list[tuple[float, str]] = []
    max_t = 0.0
    for item in danmaku_items:
        t_s = float(item.get("progress_ms") or 0) / 1000.0
        txt = str(item.get("content") or "").strip()
        if t_s > max_t:
            max_t = t_s
        if not txt or is_meta_noise(txt, owner_name=owner_name):
            continue
        filtered.append((t_s, txt))

    total_sec = int(math.ceil(max(duration_s or 0.0, max_t, 1.0)))
    per_sec = [0] * (total_sec + 1)
    for t_s, _ in filtered:
        idx = min(total_sec, max(0, int(t_s)))
        per_sec[idx] += 1

    half_w = max(1, window_s // 2)
    win_counts = [0] * (total_sec + 1)
    running = 0
    for sec in range(total_sec + 1):
        lo = max(0, sec - half_w)
        hi = min(total_sec, sec + (window_s - half_w - 1))
        if sec == 0:
            running = sum(per_sec[lo : hi + 1])
        else:
            prev_lo = max(0, sec - 1 - half_w)
            prev_hi = min(total_sec, sec - 1 + (window_s - half_w - 1))
            if prev_lo < lo:
                running -= per_sec[prev_lo]
            if hi > prev_hi:
                running += per_sec[hi]
        win_counts[sec] = running

    # 计算稳健基线（中位数 + MAD 近似标准差，避免结尾超高能尖峰拉爆普通 std 导致中段爆点漏检）
    valid_bins = [win_counts[s] for s in range(int(ignore_head_s), total_sec + 1)]
    if not valid_bins:
        valid_bins = win_counts or [0]
    sorted_bins = sorted(valid_bins)
    median = sorted_bins[len(sorted_bins) // 2]
    abs_devs = sorted(abs(x - median) for x in valid_bins)
    mad = abs_devs[len(abs_devs) // 2]
    # 当大部分秒数弹幕接近常数导致 mad==0 时，回退到截尾(P90以内)标准差，防止单个超级爆点压制中段峰值
    if mad > 0:
        scale = max(1.4826 * mad, 1.0)
    else:
        trimmed = sorted_bins[: max(1, int(len(sorted_bins) * 0.90))]
        t_mean = sum(trimmed) / len(trimmed)
        t_std = math.sqrt(sum((x - t_mean) ** 2 for x in trimmed) / len(trimmed))
        scale = max(t_std, 1.0)

    # 局部极大值筛选 + 按高度降序做非极大值抑制（min_distance_s）
    candidates: list[tuple[float, int, int]] = []  # (z, count, sec)
    start_sec = int(math.ceil(ignore_head_s))
    for sec in range(start_sec, total_sec + 1):
        c = win_counts[sec]
        if c < min_count:
            continue
        left = win_counts[sec - 1] if sec > 0 else -1
        right = win_counts[sec + 1] if sec < total_sec else -1
        if c >= left and c >= right and (c > left or c > right or sec == start_sec):
            z = (c - median) / scale
            if z >= min_z:
                candidates.append((z, c, sec))

    candidates.sort(key=lambda x: (x[1], x[0]), reverse=True)
    selected: list[tuple[float, int, int]] = []
    for cand in candidates:
        z, c, sec = cand
        if all(abs(sec - s_sec) >= min_distance_s for _, _, s_sec in selected):
            selected.append(cand)
        if len(selected) >= max_peaks:
            break

    # 按时间排序并构造每个爆点的起止区间与梗类聚类
    selected.sort(key=lambda x: x[2])
    peaks: list[DanmakuPeak] = []
    for idx, (z, c, sec) in enumerate(selected, start=1):
        half_thresh = max(median + 0.5 * (c - median), min_count * 0.5)
        lo = sec
        while lo > 0 and win_counts[lo - 1] >= half_thresh and (sec - lo) < window_s * 2:
            lo -= 1
        hi = sec
        while hi < total_sec and win_counts[hi + 1] >= half_thresh and (hi - sec) < window_s * 2:
            hi += 1
        t_start = float(max(0, lo - 1))
        t_end = float(min(total_sec, hi + 1))

        win_texts = [txt for t_s, txt in filtered if t_start <= t_s <= t_end]
        clusters = cluster_danmaku_texts(win_texts, owner_name=owner_name)
        peaks.append(
            DanmakuPeak(
                peak_id=f"P{idx:02d}",
                t_peak_s=float(sec),
                t_start_s=t_start,
                t_end_s=t_end,
                danmaku_count=len(win_texts),
                density_per_sec=round(c / float(window_s), 2),
                z_score=round(z, 2),
                clusters=clusters,
            )
        )

    return {
        "total_raw_danmaku": len(danmaku_items),
        "total_clean_danmaku": len(filtered),
        "duration_s": total_sec,
        "window_s": window_s,
        "baseline_median": median,
        "baseline_scale": round(scale, 2),
        "peak_count": len(peaks),
        "peaks": [asdict(p) for p in peaks],
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="按弹幕密度检测爆点并聚类成梗类")
    ap.add_argument("--danmaku", type=Path, required=True, help="p1.danmaku.jsonl 路径")
    ap.add_argument("--info", type=Path, help="可选 info.json 路径（提取时长与 UP 主名过滤）")
    ap.add_argument("-o", "--output", type=Path, required=True, help="输出 peaks.json")
    ap.add_argument("--window", type=int, default=6)
    ap.add_argument("--min-distance", type=int, default=14)
    ap.add_argument("--min-z", type=float, default=1.5)
    ap.add_argument("--min-count", type=int, default=8)
    ap.add_argument("--max-peaks", type=int, default=20)
    args = ap.parse_args(argv)

    owner_name = None
    duration_s = None
    bvid = args.danmaku.parent.name
    title = ""
    if args.info and args.info.exists():
        info = json.loads(args.info.read_text(encoding="utf-8"))
        owner_name = info.get("owner")
        duration_s = float(info.get("duration") or 0.0) or None
        bvid = info.get("bvid") or bvid
        title = info.get("title") or ""

    items = load_danmaku_jsonl(args.danmaku)
    res = detect_peaks(
        items,
        duration_s=duration_s,
        owner_name=owner_name,
        window_s=args.window,
        min_distance_s=args.min_distance,
        min_z=args.min_z,
        min_count=args.min_count,
        max_peaks=args.max_peaks,
    )
    res["bvid"] = bvid
    res["title"] = title
    res["owner"] = owner_name
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(res, ensure_ascii=False, indent=2), encoding="utf-8")
    print(
        f"[{bvid}] raw={res['total_raw_danmaku']} clean={res['total_clean_danmaku']} "
        f"peaks={res['peak_count']} baseline={res['baseline_median']}/{res['window_s']}s"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
