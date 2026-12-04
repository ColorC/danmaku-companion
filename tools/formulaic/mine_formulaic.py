"""统计哪些弹幕是「公式化」的：跨视频反复出现、而且由不同观众在同一时刻集中刷出。

公式化的判据（三个都看）：
1. 跨视频复现：同一模板出现在多少个不同视频里（df）。
2. 事件驱动：在一个视频里，6 秒内有 >=3 个不同观众发同一模板 -> 记一次"齐刷"（burst）。
   只在全片均匀散布、从不齐刷的是"氛围话"（如「来了」「前排」），不是对画面事件的反应。
3. 模板化：干员名/别名 -> <干员>，数字 -> <数>，重复字压缩（哈哈哈哈 -> 哈哈），全角半角统一。

用法：
  python tools/formulaic/mine_formulaic.py --corpus data/corpus --aliases data/entity_pools/arknights_entity_aliases.json \
      --out data/formulaic_mining
产出：templates.json（每个模板的 df / 齐刷次数 / 游戏分布 / 齐刷时刻样例）、report.md（人看的前若干名）。
"""
from __future__ import annotations

import argparse
import json
import re
import unicodedata
from collections import Counter, defaultdict
from pathlib import Path

GAME_RULES = [
    ("arknights_endfield", re.compile(r"终末地|Endfield", re.I)),
    ("zzz", re.compile(r"绝区零|零号空洞|尼尼微|虚狩")),
    ("hsr", re.compile(r"星穹铁道|货币战争|崩坏")),
    ("limbus", re.compile(r"边狱|镜牢|LCE|迷迭箱|Limbus", re.I)),
    ("sts", re.compile(r"尖塔")),
    ("arknights", re.compile(r"明日方舟|方舟|肉鸽|危机合约|合约|JT8|H15|突袭|干员|主线|作战|首杀|水无月|菈玛莲")),
]
STORY_RE = re.compile(r"剧情|实况|配音|主题曲|合集")

WINDOW = 6.0      # 齐刷窗口（秒）
BURST_USERS = 3   # 窗口内不同观众数下限


def game_of(title: str) -> str:
    for g, rx in GAME_RULES:
        if rx.search(title or ""):
            return g
    return "other"


def load_aliases(path: Path | None) -> list[str]:
    if not path or not path.exists():
        return []
    d = json.loads(path.read_text(encoding="utf-8"))
    names = set()
    for name, op in (d.get("operators") or {}).items():
        for a in [name, op.get("appellation"), *(op.get("aliases") or [])]:
            if a and len(a) >= 2:
                names.add(a)
    # 长名优先替换，避免「阿米娅」被「阿米」截断之类
    return sorted(names, key=len, reverse=True)


def build_alias_re(names: list[str]):
    if not names:
        return None
    return re.compile("|".join(re.escape(n) for n in names))


_REPEAT = re.compile(r"(.)\1{2,}")
_PUNCT = re.compile(r"[\s,，。.、~～…·!！?？]+$")


def normalize(text: str, alias_re) -> str:
    t = unicodedata.normalize("NFKC", text or "").strip().lower()
    if alias_re is not None:
        t = alias_re.sub("<干员>", t)
    t = re.sub(r"(?<![<\w])\d+(\.\d+)?(?![\w>])", lambda m: m.group(0) if set(m.group(0)) <= {"6", "2", "3", "8"} and len(set(m.group(0))) <= 2 else "<数>", t)
    t = _REPEAT.sub(lambda m: m.group(1) * 2, t)  # 哈哈哈哈 -> 哈哈；66666 -> 66
    t = re.sub(r"([!?！？])\1+", r"\1", t)
    t = _PUNCT.sub("", t)
    return t.strip()


def iter_videos(corpus: Path, exclude: set[str] | None = None):
    exclude = exclude or set()
    for vdir in sorted(p for p in corpus.iterdir() if p.is_dir()):
        if vdir.name in exclude:
            continue
        title = ""
        for info in list(vdir.glob("info*.json")) + list(vdir.glob("meta*.json")):
            try:
                d = json.loads(info.read_text(encoding="utf-8"))
                title = d.get("title") or (d.get("data") or {}).get("title") or title
            except Exception:
                pass
        for f in sorted(vdir.glob("p*.danmaku.jsonl")):
            rows = []
            for line in f.read_text(encoding="utf-8").splitlines():
                try:
                    d = json.loads(line)
                except Exception:
                    continue
                if d.get("mode", 1) in (7, 8, 9):  # 高级/代码弹幕不算
                    continue
                rows.append((d.get("progress_ms", 0) / 1000.0, d.get("mid_hash", ""), d.get("content", "")))
            yield f"{vdir.name}/{f.name.split('.')[0]}", title, rows


def find_bursts(occ: list[tuple[float, str]]) -> list[tuple[float, int]]:
    """occ: (t, user) 已按时间排序。返回不重叠的齐刷 [(起点 t, 不同观众数)]。"""
    out, i, n = [], 0, len(occ)
    while i < n:
        j, users = i, set()
        while j < n and occ[j][0] - occ[i][0] <= WINDOW:
            users.add(occ[j][1]); j += 1
        if len(users) >= BURST_USERS:
            out.append((occ[i][0], len(users)))
            i = j  # 跳过这一簇
        else:
            i += 1
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", type=Path, action="append", required=True,
                    help="语料目录，可重复（R2：普通玩家实打语料 data/corpus_casual 与原语料并列）")
    ap.add_argument("--exclude", action="append", default=[], help="排除的 BV 号（留出视频），可重复")
    ap.add_argument("--aliases", type=Path)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--max-len", type=int, default=24)
    ap.add_argument("--top", type=int, default=150)
    a = ap.parse_args()

    alias_re = build_alias_re(load_aliases(a.aliases))
    videos = {}
    per_tpl = defaultdict(lambda: {"count": 0, "videos": Counter(), "games": Counter(), "raw": Counter(),
                                   "corpora": Counter(), "occ": defaultdict(list)})
    total = 0
    total_by_corpus: Counter = Counter()
    exclude = set(a.exclude)
    for corpus in a.corpus:
        for vid, title, rows in iter_videos(corpus, exclude):
            g = game_of(title)
            videos[vid] = {"title": title, "game": g, "story": bool(STORY_RE.search(title or "")), "n": len(rows),
                           "dur": max((r[0] for r in rows), default=0), "corpus": corpus.name}
            for t, user, text in rows:
                tpl = normalize(text, alias_re)
                if not tpl or len(tpl) > a.max_len:
                    continue
                total += 1
                total_by_corpus[corpus.name] += 1
                e = per_tpl[tpl]
                e["count"] += 1; e["videos"][vid] += 1; e["games"][g] += 1; e["raw"][text] += 1
                e["corpora"][corpus.name] += 1
                e["occ"][vid].append((t, user))

    out = []
    for tpl, e in per_tpl.items():
        df = len(e["videos"])
        if df < 2 and e["count"] < 5:
            continue
        bursts = []
        for vid, occ in e["occ"].items():
            occ.sort()
            for t0, nu in find_bursts(occ):
                bursts.append({"video": vid, "t": round(t0, 1), "users": nu})
        burst_videos = len({b["video"] for b in bursts})
        out.append({
            "template": tpl, "count": e["count"], "df": df, "bursts": len(bursts), "burst_videos": burst_videos,
            "burst_share": round(sum(b["users"] for b in bursts) / e["count"], 3) if e["count"] else 0,
            "games": dict(e["games"]), "corpora": dict(e["corpora"]),
            "df_by_corpus": dict(Counter(videos[v]["corpus"] for v in e["videos"])), "raw_top": [r for r, _ in e["raw"].most_common(5)],
            "burst_samples": sorted(bursts, key=lambda b: -b["users"])[:12],
        })

    # 公式化分：跨视频复现 × 事件驱动（齐刷视频数），兼顾总量
    for o in out:
        o["score"] = round(o["df"] * (1 + o["burst_videos"]) * (o["count"] ** 0.25), 2)
    out.sort(key=lambda o: -o["score"])

    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "templates.json").write_text(json.dumps({"videos": videos, "total": total, "total_by_corpus": dict(total_by_corpus),
                                                       "excluded": sorted(exclude), "templates": out}, ensure_ascii=False, indent=1), encoding="utf-8")
    lines = [f"# 公式化弹幕统计\n\n语料 {len(videos)} 个视频分 P、{total} 条短弹幕；齐刷 = {WINDOW:.0f} 秒内 ≥{BURST_USERS} 个不同观众发同一模板。\n",
             "| # | 模板 | 总数 | 视频数 | 齐刷次数 / 齐刷视频数 | 游戏分布 | 原文样例 |", "|---|---|---:|---:|---:|---|---|"]
    for i, o in enumerate(out[: a.top], 1):
        gs = " ".join(f"{k}:{v}" for k, v in sorted(o["games"].items(), key=lambda x: -x[1])[:3])
        lines.append(f"| {i} | {o['template']} | {o['count']} | {o['df']} | {o['bursts']} / {o['burst_videos']} | {gs} | {' / '.join(o['raw_top'][:3])} |")
    (a.out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"videos={len(videos)} short_danmaku={total} templates={len(out)} -> {a.out}")


if __name__ == "__main__":
    main()
