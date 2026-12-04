#!/usr/bin/env python3
"""可扩展的剧情文本库构建工具。

把各游戏公开解包/本地化数据仓里的剧情脚本统一抽成有序台词表（JSONL），
每行对应一条台词锚点 `(story_id, line_index, speaker, text)`，供 `dmc-align`
离线对齐与运行时锚点检索共用。

支持的游戏适配器：
- `arknights`：支持 `arknights_story_json`（050644zf/ArknightsStoryJson，默认）
  与 `arknights_gamedata`（Kengxxiao/ArknightsGameData 原始 .txt 脚本），
  也可直接指定 `--local-repo` 读取本地克隆仓。
- `limbus`：支持边狱巴士 `LLC_zh-CN/StoryData/*.json`（本地目录，自动解析罪人韩文 model 名为中文）。
- `starrail`：支持崩坏：星穹铁道（Dimbreath/turnbasedgamedata 或 gffice/StarRailData：`MainMission` + `Performance*` + `Act*.json` + `TalkSentenceConfig` JOIN `TextMapCHS`）。
- `endfield`：支持明日方舟：终末地（rmxlinux/EndfieldData：`TableCfg/DialogTextTable.json` JOIN `TableCfg/I18nTextTable_CN.json`）。
- `zzz`：支持绝区零（malu-no996/ZenlessData / Dimbreath/ZenlessData：`TextMap/TextMapTemplateTb.json` + `TextMapOverwriteTemplateTb.json` JOIN `FileCfg/ChapterConfigTemplateTb.json` / `PerformTemplateTb.json` / `SubtitleConfigTemplateTb.json`）。

扩展新游戏：继承 `StoryAdapter`，实现 `list_chapters` 和 `extract_chapter`，
并在 `ADAPTERS` 注册即可。
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from abc import ABC, abstractmethod
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable, Iterator

UA = "danmaku-companion-story-index/0.1"

# 清理 Unity / 米哈游 / 鹰角富文本标签（如 <color=#ffffff>...</color>、<i/>、<p=1>...</>、<unbreak>23</unbreak>、<@qu.key>...</>），保留 {@nickname} 占位符供对齐器特殊处理
_RICH_TAG_RE = re.compile(
    r"</?(?:color(?:=[^>]*)?|size(?:=[^>]*)?|unbreak|nobr|sprite(?:=[^>]*)?|align(?:=[^>]*)?|i|b|u|s|p(?:=[^>]*)?|@[^>]*|/?)>",
    re.IGNORECASE,
)
_RUBY_TAG_RE = re.compile(r"\{RUBY_B#[^}]*\}|\{RUBY_E#\}")
_GENDER_PAIR_RE = re.compile(r"\{([MF])#([^}]*)\}\s*\{([MF])#([^}]*)\}")
_GENDER_SINGLE_RE = re.compile(r"\{[MF]#([^}]*)\}")
_SPEAKER_META_RE = re.compile(r"\{(?!@nickname\})[^}]*\}", re.IGNORECASE)
_NICKNAME_ALIAS_RE = re.compile(r"\{NICKNAME\}", re.IGNORECASE)
_WS_RE = re.compile(r"\s+")


def _natural_sort_key(text: str) -> tuple:
    parts = re.split(r"(\d+)", text)
    return tuple((0, int(p)) if p.isdigit() else (1, p.lower()) for p in parts if p)


@dataclass
class StoryLine:
    game: str
    chapter_id: str
    chapter_name: str
    story_id: str
    story_code: str
    story_name: str
    avg_tag: str
    line_index: int
    speaker: str
    text: str
    kind: str  # dialogue | narration | subtitle | sticker | decision
    raw_id: int | str | None = None

    def to_json(self) -> str:
        return json.dumps(asdict(self), ensure_ascii=False)


def clean_text(raw: str, *, prefer_gender: str = "M") -> str:
    if not raw:
        return ""
    s = raw.replace("\\n", " ").replace("\r", " ").replace("\n", " ")
    s = _NICKNAME_ALIAS_RE.sub("{@nickname}", s)
    s = _RUBY_TAG_RE.sub("", s)

    def _pick_gender(m: re.Match[str]) -> str:
        g1, t1, g2, t2 = m.group(1), m.group(2), m.group(3), m.group(4)
        if g1.upper() == prefer_gender.upper():
            return t1
        if g2.upper() == prefer_gender.upper():
            return t2
        return t1

    s = _GENDER_PAIR_RE.sub(_pick_gender, s)
    s = _GENDER_SINGLE_RE.sub(r"\1", s)
    s = _RICH_TAG_RE.sub("", s)
    s = _WS_RE.sub(" ", s).strip()
    return s


def clean_speaker(raw: str) -> str:
    if not raw:
        return ""
    s = _SPEAKER_META_RE.sub("", raw)
    return clean_text(s)


def fetch_cached(url: str, cache_path: Path | None = None, timeout: int = 30) -> bytes:
    if cache_path is not None and cache_path.exists() and cache_path.stat().st_size > 0:
        return cache_path.read_bytes()
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    last_err: Exception | None = None
    for _ in range(3):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                data = resp.read()
            if cache_path is not None:
                cache_path.parent.mkdir(parents=True, exist_ok=True)
                cache_path.write_bytes(data)
            return data
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            last_err = exc
    raise RuntimeError(f"failed to fetch {url}: {last_err}")


class StoryAdapter(ABC):
    game: str = ""

    def __init__(self, *, local_repo: Path | None = None, cache_dir: Path | None = None, lang: str = "zh_CN"):
        self.local_repo = local_repo
        self.cache_dir = cache_dir
        self.lang = lang

    @abstractmethod
    def list_chapters(self) -> list[dict]:
        """返回章节元数据列表：[{chapter_id, chapter_name, story_count, entry_type}]。"""

    @abstractmethod
    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        """按演出顺序产出一章（或指定 story_ids）的全部台词。"""


class ArknightsBaseAdapter(StoryAdapter):
    game = "arknights"

    def _read_rel(self, base_url: str, rel_path: str) -> bytes:
        rel_norm = rel_path.lstrip("/")
        if self.local_repo is not None:
            p = self.local_repo / rel_norm
            if p.exists():
                return p.read_bytes()
            raise FileNotFoundError(f"local file not found: {p}")
        cache_path = (self.cache_dir / self.__class__.__name__ / rel_norm) if self.cache_dir else None
        url = f"{base_url.rstrip('/')}/{urllib.parse.quote(rel_norm, safe='/')}"
        return fetch_cached(url, cache_path=cache_path)

    def _review_table_base_url(self) -> str:
        return "https://raw.githubusercontent.com/050644zf/ArknightsStoryJson/main"

    def _load_review_table(self) -> dict:
        raw = self._read_rel(
            self._review_table_base_url(),
            f"{self.lang}/gamedata/excel/story_review_table.json",
        )
        return json.loads(raw.decode("utf-8"))

    def list_chapters(self) -> list[dict]:
        table = self._load_review_table()
        out = []
        for cid, entry in table.items():
            out.append({
                "chapter_id": cid,
                "chapter_name": entry.get("name", ""),
                "entry_type": entry.get("entryType", ""),
                "story_count": len(entry.get("infoUnlockDatas") or []),
            })
        out.sort(key=lambda x: (0 if x["chapter_id"].startswith("main_") else 1, x["chapter_id"]))
        return out

    def _resolve_chapter_stories(self, chapter_id: str, story_ids: list[str] | None) -> tuple[str, list[dict]]:
        table = self._load_review_table()
        if chapter_id not in table:
            raise KeyError(f"unknown chapter_id={chapter_id!r}; use --list-chapters to inspect")
        entry = table[chapter_id]
        chapter_name = entry.get("name", chapter_id)
        stories = entry.get("infoUnlockDatas") or []
        if story_ids:
            wanted = set(story_ids)
            stories = [
                s for s in stories
                if Path(s.get("storyTxt", "")).stem in wanted
                or s.get("storyId") in wanted
                or s.get("storyCode") in wanted
            ]
        return chapter_name, stories


class ArknightsStoryJsonAdapter(ArknightsBaseAdapter):
    """读取 050644zf/ArknightsStoryJson 的结构化 JSON。"""

    BASE_URL = "https://raw.githubusercontent.com/050644zf/ArknightsStoryJson/main"

    def _review_table_base_url(self) -> str:
        return self.BASE_URL

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        chapter_name, stories = self._resolve_chapter_stories(chapter_id, story_ids)
        for meta in stories:
            story_txt = meta.get("storyTxt", "")
            if not story_txt:
                continue
            story_id = Path(story_txt).stem
            rel = f"{self.lang}/gamedata/story/{story_txt}.json"
            data = json.loads(self._read_rel(self.BASE_URL, rel).decode("utf-8"))
            story_code = str(data.get("storyCode") or meta.get("storyCode") or "")
            story_name = str(data.get("storyName") or meta.get("storyName") or "")
            avg_tag = str(data.get("avgTag") or meta.get("avgTag") or "")

            line_idx = 0
            ml_speaker: str | None = None
            ml_parts: list[str] = []
            ml_raw_id: int | None = None

            def flush_multiline() -> StoryLine | None:
                nonlocal line_idx, ml_speaker, ml_parts, ml_raw_id
                if not ml_parts:
                    return None
                merged = clean_text("".join(ml_parts))
                spk = clean_text(ml_speaker or "")
                rid = ml_raw_id
                ml_speaker = None
                ml_parts = []
                ml_raw_id = None
                if not merged:
                    return None
                rec = StoryLine(
                    game=self.game,
                    chapter_id=chapter_id,
                    chapter_name=chapter_name,
                    story_id=story_id,
                    story_code=story_code,
                    story_name=story_name,
                    avg_tag=avg_tag,
                    line_index=line_idx,
                    speaker=spk,
                    text=merged,
                    kind="dialogue" if spk else "narration",
                    raw_id=rid,
                )
                line_idx += 1
                return rec

            for item in data.get("storyList") or []:
                prop = str(item.get("prop") or "")
                prop_l = prop.lower()
                attrs = item.get("attributes") or {}
                raw_id = item.get("id")

                if prop_l == "multiline":
                    chunk = str(attrs.get("content") or "")
                    spk = str(attrs.get("name") or "")
                    if ml_parts and spk != (ml_speaker or ""):
                        rec = flush_multiline()
                        if rec:
                            yield rec
                    if not ml_parts:
                        ml_speaker = spk
                        ml_raw_id = raw_id
                    ml_parts.append(chunk)
                    end_flag = str(attrs.get("end") or "").lower() == "true"
                    if end_flag:
                        rec = flush_multiline()
                        if rec:
                            yield rec
                    continue

                if ml_parts:
                    rec = flush_multiline()
                    if rec:
                        yield rec

                if prop_l == "name":
                    text = clean_text(str(attrs.get("content") or ""))
                    if not text:
                        continue
                    speaker = clean_text(str(attrs.get("name") or ""))
                    yield StoryLine(
                        game=self.game,
                        chapter_id=chapter_id,
                        chapter_name=chapter_name,
                        story_id=story_id,
                        story_code=story_code,
                        story_name=story_name,
                        avg_tag=avg_tag,
                        line_index=line_idx,
                        speaker=speaker,
                        text=text,
                        kind="dialogue" if speaker else "narration",
                        raw_id=raw_id,
                    )
                    line_idx += 1
                elif include_non_box and prop_l in ("subtitle", "sticker"):
                    text = clean_text(str(attrs.get("text") or attrs.get("content") or ""))
                    if not text:
                        continue
                    yield StoryLine(
                        game=self.game,
                        chapter_id=chapter_id,
                        chapter_name=chapter_name,
                        story_id=story_id,
                        story_code=story_code,
                        story_name=story_name,
                        avg_tag=avg_tag,
                        line_index=line_idx,
                        speaker="",
                        text=text,
                        kind=prop_l,
                        raw_id=raw_id,
                    )
                    line_idx += 1
                elif include_non_box and prop_l == "decision":
                    opts = str(attrs.get("options") or "")
                    parts = [clean_text(p) for p in opts.split(";") if clean_text(p)]
                    if not parts:
                        continue
                    yield StoryLine(
                        game=self.game,
                        chapter_id=chapter_id,
                        chapter_name=chapter_name,
                        story_id=story_id,
                        story_code=story_code,
                        story_name=story_name,
                        avg_tag=avg_tag,
                        line_index=line_idx,
                        speaker="博士选项",
                        text=" / ".join(parts),
                        kind="decision",
                        raw_id=raw_id,
                    )
                    line_idx += 1

            if ml_parts:
                rec = flush_multiline()
                if rec:
                    yield rec


class ArknightsGameDataAdapter(ArknightsBaseAdapter):
    """直接解析 Kengxxiao/ArknightsGameData 的原始 AVG .txt 脚本。"""

    BASE_URL = "https://raw.githubusercontent.com/Kengxxiao/ArknightsGameData/master"
    _NAME_RE = re.compile(r'^\[name="([^"]*)"\]\s*(.+)$', re.IGNORECASE)
    _MULTILINE_RE = re.compile(r'^\[multiline\(([^)]*)\)\]\s*(.*)$', re.IGNORECASE)
    _SUBTITLE_RE = re.compile(r'^\[(subtitle|sticker)\(([^)]*)\)\]\s*$', re.IGNORECASE)
    _DECISION_RE = re.compile(r'^\[decision\(([^)]*)\)\]\s*$', re.IGNORECASE)
    _KV_RE = re.compile(r'(\w+)\s*=\s*"([^"]*)"|(\w+)\s*=\s*([^,\s)]+)')

    def _review_table_base_url(self) -> str:
        return self.BASE_URL

    @classmethod
    def _parse_attrs(cls, raw: str) -> dict[str, str]:
        out: dict[str, str] = {}
        for m in cls._KV_RE.finditer(raw):
            if m.group(1):
                out[m.group(1).lower()] = m.group(2)
            else:
                out[m.group(3).lower()] = m.group(4)
        return out

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        chapter_name, stories = self._resolve_chapter_stories(chapter_id, story_ids)
        for meta in stories:
            story_txt = meta.get("storyTxt", "")
            if not story_txt:
                continue
            story_id = Path(story_txt).stem
            rel = f"{self.lang}/gamedata/story/{story_txt}.txt"
            raw_text = self._read_rel(self.BASE_URL, rel).decode("utf-8-sig")
            story_code = str(meta.get("storyCode") or "")
            story_name = str(meta.get("storyName") or "")
            avg_tag = str(meta.get("avgTag") or "")

            line_idx = 0
            ml_speaker: str | None = None
            ml_parts: list[str] = []
            ml_raw_id: int | None = None

            def flush_ml() -> StoryLine | None:
                nonlocal line_idx, ml_speaker, ml_parts, ml_raw_id
                if not ml_parts:
                    return None
                merged = clean_text("".join(ml_parts))
                spk = clean_text(ml_speaker or "")
                rid = ml_raw_id
                ml_speaker, ml_parts, ml_raw_id = None, [], None
                if not merged:
                    return None
                rec = StoryLine(
                    game=self.game,
                    chapter_id=chapter_id,
                    chapter_name=chapter_name,
                    story_id=story_id,
                    story_code=story_code,
                    story_name=story_name,
                    avg_tag=avg_tag,
                    line_index=line_idx,
                    speaker=spk,
                    text=merged,
                    kind="dialogue" if spk else "narration",
                    raw_id=rid,
                )
                line_idx += 1
                return rec

            for lineno, raw_line in enumerate(raw_text.splitlines(), start=1):
                line = raw_line.strip()
                if not line or line.startswith("//"):
                    continue

                m_ml = self._MULTILINE_RE.match(line)
                if m_ml:
                    attrs = self._parse_attrs(m_ml.group(1))
                    spk = attrs.get("name", "")
                    if ml_parts and spk != (ml_speaker or ""):
                        rec = flush_ml()
                        if rec:
                            yield rec
                    if not ml_parts:
                        ml_speaker = spk
                        ml_raw_id = lineno
                    ml_parts.append(m_ml.group(2))
                    if attrs.get("end", "").lower() == "true":
                        rec = flush_ml()
                        if rec:
                            yield rec
                    continue

                if ml_parts:
                    rec = flush_ml()
                    if rec:
                        yield rec

                m_name = self._NAME_RE.match(line)
                if m_name:
                    spk = clean_text(m_name.group(1))
                    txt = clean_text(m_name.group(2))
                    if txt:
                        yield StoryLine(
                            game=self.game,
                            chapter_id=chapter_id,
                            chapter_name=chapter_name,
                            story_id=story_id,
                            story_code=story_code,
                            story_name=story_name,
                            avg_tag=avg_tag,
                            line_index=line_idx,
                            speaker=spk,
                            text=txt,
                            kind="dialogue" if spk else "narration",
                            raw_id=lineno,
                        )
                        line_idx += 1
                    continue

                if line.startswith("["):
                    if include_non_box:
                        m_sub = self._SUBTITLE_RE.match(line)
                        if m_sub:
                            kind = m_sub.group(1).lower()
                            attrs = self._parse_attrs(m_sub.group(2))
                            txt = clean_text(attrs.get("text", ""))
                            if txt:
                                yield StoryLine(
                                    game=self.game,
                                    chapter_id=chapter_id,
                                    chapter_name=chapter_name,
                                    story_id=story_id,
                                    story_code=story_code,
                                    story_name=story_name,
                                    avg_tag=avg_tag,
                                    line_index=line_idx,
                                    speaker="",
                                    text=txt,
                                    kind=kind,
                                    raw_id=lineno,
                                )
                                line_idx += 1
                            continue
                        m_dec = self._DECISION_RE.match(line)
                        if m_dec:
                            attrs = self._parse_attrs(m_dec.group(1))
                            opts = [clean_text(p) for p in attrs.get("options", "").split(";") if clean_text(p)]
                            if opts:
                                yield StoryLine(
                                    game=self.game,
                                    chapter_id=chapter_id,
                                    chapter_name=chapter_name,
                                    story_id=story_id,
                                    story_code=story_code,
                                    story_name=story_name,
                                    avg_tag=avg_tag,
                                    line_index=line_idx,
                                    speaker="博士选项",
                                    text=" / ".join(opts),
                                    kind="decision",
                                    raw_id=lineno,
                                )
                                line_idx += 1
                    continue

                # 不以 '[' 开头且非空的行：明日方舟 AVG 底部旁白
                txt = clean_text(line)
                if txt:
                    yield StoryLine(
                        game=self.game,
                        chapter_id=chapter_id,
                        chapter_name=chapter_name,
                        story_id=story_id,
                        story_code=story_code,
                        story_name=story_name,
                        avg_tag=avg_tag,
                        line_index=line_idx,
                        speaker="",
                        text=txt,
                        kind="narration",
                        raw_id=lineno,
                    )
                    line_idx += 1

            if ml_parts:
                rec = flush_ml()
                if rec:
                    yield rec


class LimbusCompanyAdapter(StoryAdapter):
    """边狱巴士 LocalizeLimbusCompany (`LLC_zh-CN/StoryData/*.json`) 适配器。

    需通过 `--local-repo` 指向包含 `StoryData/` 的语言目录（如本机 `LimbusCompany_Data/Lang/LLC_zh-CN`）。
    自动解析 `Characters.json`（若存在）与内置十二罪人/常见角色韩文 model 名为中文说话人。
    """

    game = "limbus"

    DEFAULT_MODEL_NAMES: dict[str, str] = {
        "이상": "李箱",
        "파우스트": "浮士德",
        "돈키호테": "堂吉诃德",
        "료슈": "良秀",
        "뫼르소": "默尔索",
        "홍루": "鸿璐",
        "히스클리프": "希斯克利夫",
        "이스마엘": "以实玛利",
        "로쟈": "罗佳",
        "싱클레어": "辛克莱",
        "오티스": "奥提斯",
        "그레고르": "格里高尔",
        "단테": "但丁",
        "단테2": "但丁",
        "베르길리우스": "维吉里乌斯",
        "카론": "卡戎",
        "유리": "尤莉",
        "홉킨스": "霍普金斯",
        "아야": "阿雅",
        "헤르만": "赫尔曼",
        "데미안": "德米安",
        "크로머": "克罗默",
        "동랑": "东朗",
        "동백": "冬柏",
        "에이해브": "亚哈",
        "캐서린": "凯瑟琳",
        "산초": "桑丘",
    }

    def _story_dir(self) -> Path:
        if self.local_repo is None:
            raise ValueError("limbus adapter requires --local-repo pointing to LLC_zh-CN directory")
        sd = self.local_repo / "StoryData"
        return sd if sd.is_dir() else self.local_repo

    def _load_model_map(self) -> dict[str, str]:
        mapping = dict(self.DEFAULT_MODEL_NAMES)
        if self.local_repo is None:
            return mapping
        # 可选读取 Characters.json（含 id / name / nickName）或 StoryData_Personalities 映射
        chars_file = self.local_repo / "Characters.json"
        if chars_file.is_file():
            try:
                data = json.loads(chars_file.read_text(encoding="utf-8-sig"))
                for item in data.get("dataList") or []:
                    name = clean_speaker(str(item.get("name") or ""))
                    if name and item.get("id") is not None:
                        mapping[str(item["id"])] = name
            except Exception:
                pass
        return mapping

    def _resolve_speaker(self, item: dict, model_map: dict[str, str]) -> str:
        teller = clean_speaker(str(item.get("teller") or ""))
        if teller:
            return teller
        model = str(item.get("model") or "").strip()
        if not model:
            return ""
        if model in model_map:
            return model_map[model]
        # 去掉模型变体后缀（如 "그레고르다침" / "단테_2"）尝试前缀命中
        base = re.split(r"[_\-\s(（]", model)[0]
        if base in model_map:
            return model_map[base]
        for k, v in model_map.items():
            if len(k) >= 2 and model.startswith(k):
                return v
        return clean_speaker(model)

    def list_chapters(self) -> list[dict]:
        sd = self._story_dir()
        groups: dict[str, int] = {}
        for p in sorted(sd.glob("*.json"), key=lambda x: _natural_sort_key(x.stem)):
            m_main = re.match(r"^(S\d)\d{2}", p.stem)
            m_dung = re.match(r"^(\d+D)\d+", p.stem)
            m_ev = re.match(r"^(E\d)\d+", p.stem)
            if m_main:
                prefix = m_main.group(1)
            elif m_dung:
                prefix = m_dung.group(1)
            elif m_ev:
                prefix = m_ev.group(1)
            else:
                m = re.match(r"^([A-Za-z]*\d+)", p.stem)
                prefix = m.group(1) if m else "misc"
            groups[prefix] = groups.get(prefix, 0) + 1
        return [
            {"chapter_id": k, "chapter_name": k, "entry_type": "STORY", "story_count": v}
            for k, v in sorted(groups.items(), key=lambda kv: _natural_sort_key(kv[0]))
        ]

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        sd = self._story_dir()
        model_map = self._load_model_map()
        files = sorted(sd.glob(f"{chapter_id}*.json"), key=lambda x: _natural_sort_key(x.stem))
        if story_ids:
            wanted = set(story_ids)
            files = [p for p in files if p.stem in wanted]
        for path in files:
            data = json.loads(path.read_text(encoding="utf-8-sig"))
            line_idx = 0
            cur_place = ""
            for item in data.get("dataList") or []:
                if item.get("place"):
                    cur_place = clean_text(str(item["place"]))
                txt = clean_text(str(item.get("content") or ""))
                if not txt:
                    continue
                speaker = self._resolve_speaker(item, model_map)
                yield StoryLine(
                    game=self.game,
                    chapter_id=chapter_id,
                    chapter_name=chapter_id,
                    story_id=path.stem,
                    story_code=path.stem,
                    story_name=cur_place,
                    avg_tag="",
                    line_index=line_idx,
                    speaker=speaker,
                    text=txt,
                    kind="dialogue" if speaker else "narration",
                    raw_id=item.get("id"),
                )
                line_idx += 1


class RemoteTableAdapter(StoryAdapter):
    """通用只读远程/本地 JSON 表读取辅助基类。"""

    BASE_URL: str = ""

    def _read_rel(self, rel_path: str, *, optional: bool = False) -> bytes | None:
        rel_norm = rel_path.lstrip("/")
        if self.local_repo is not None:
            p = self.local_repo / rel_norm
            if p.exists():
                return p.read_bytes()
            if optional:
                return None
            raise FileNotFoundError(f"local file not found: {p}")
        cache_path = (self.cache_dir / self.__class__.__name__ / rel_norm) if self.cache_dir else None
        url = f"{self.BASE_URL.rstrip('/')}/{urllib.parse.quote(rel_norm, safe='/')}"
        try:
            return fetch_cached(url, cache_path=cache_path, timeout=90)
        except Exception:
            if optional:
                return None
            raise

    def _read_json(self, rel_path: str, *, optional: bool = False):
        raw = self._read_rel(rel_path, optional=optional)
        if raw is None:
            return None
        return json.loads(raw.decode("utf-8-sig"))


class StarRailAdapter(RemoteTableAdapter):
    """崩坏：星穹铁道（gffice/StarRailData 与 Dimbreath/turnbasedgamedata 兼容）适配器。

    通过 `ExcelOutput/MainMission.json` + `Performance{A,C,D,E}.json` + `Config/Level/Mission/<mid>/Act/*.json`
    获取演出顺序的 `TalkSentenceID`，再与 `ExcelOutput/TalkSentenceConfig.json` 和 `TextMap/TextMapCHS.json`
    做 JOIN，产出有序 `(story_id, line_index, speaker, text)`。
    """

    game = "starrail"
    # GitHub raw CDN 无 GitLab 429 限流，同时完整兼容 Dimbreath 列表结构与 gffice 字典结构
    BASE_URL = "https://raw.githubusercontent.com/gffice/StarRailData/master"
    FALLBACK_BASE_URL = "https://gitlab.com/Dimbreath/turnbasedgamedata/-/raw/main"

    def _read_rel(self, rel_path: str, *, optional: bool = False) -> bytes | None:
        res = super()._read_rel(rel_path, optional=True)
        if res is not None:
            return res
        if self.local_repo is None and self.FALLBACK_BASE_URL:
            rel_norm = rel_path.lstrip("/")
            cache_path = (self.cache_dir / f"{self.__class__.__name__}_fallback" / rel_norm) if self.cache_dir else None
            url = f"{self.FALLBACK_BASE_URL.rstrip('/')}/{urllib.parse.quote(rel_norm, safe='/')}"
            try:
                return fetch_cached(url, cache_path=cache_path, timeout=90)
            except Exception:
                pass
        if optional:
            return None
        raise FileNotFoundError(f"starrail resource not found: {rel_path}")

    def _iter_table(self, raw) -> list[dict]:
        if raw is None:
            return []
        if isinstance(raw, list):
            return [x for x in raw if isinstance(x, dict)]
        if isinstance(raw, dict):
            return [x for x in raw.values() if isinstance(x, dict)]
        return []

    def _load_textmap(self) -> dict[str, str]:
        lang_map = {"zh_CN": "CHS", "zh_TW": "CHT", "en_US": "EN", "ja_JP": "JP", "ko_KR": "KR"}
        code = lang_map.get(self.lang, self.lang.upper())
        data = self._read_json(f"TextMap/TextMap{code}.json")
        return {str(k): str(v) for k, v in data.items()}

    def _resolve_hash(self, tm: dict[str, str], field) -> str:
        if field is None:
            return ""
        if isinstance(field, dict):
            h = field.get("Hash")
            return tm.get(str(h), "") if h is not None else ""
        return tm.get(str(field), "")

    def _load_missions(self) -> list[dict]:
        raw = self._read_json("ExcelOutput/MainMission.json")
        rows = self._iter_table(raw)
        rows.sort(key=lambda m: (int(m.get("DisplayPriority") or 0), int(m.get("MainMissionID") or 0)))
        return rows

    def _load_talk_sentences(self) -> dict[int, dict]:
        raw = self._read_json("ExcelOutput/TalkSentenceConfig.json")
        out: dict[int, dict] = {}
        for row in self._iter_table(raw):
            tid = row.get("TalkSentenceID")
            if tid is not None:
                out[int(tid)] = row
        return out

    def _load_performances_for_missions(self, mission_ids: set[int]) -> dict[int, list[tuple[int, str]]]:
        """从 PerformanceD/E/C/A 读取每个主线任务关联的 Act/Story 演出脚本路径（按 PerformanceID 排序）。"""
        by_mission: dict[int, list[tuple[int, str]]] = {mid: [] for mid in mission_ids}
        seen_paths: set[tuple[int, str]] = set()
        for tbl in ("PerformanceD.json", "PerformanceE.json", "PerformanceC.json", "PerformanceA.json"):
            raw = self._read_json(f"ExcelOutput/{tbl}", optional=True)
            for row in self._iter_table(raw):
                perf_id = row.get("PerformanceID")
                path = str(row.get("PerformancePath") or "").strip()
                if not path or perf_id is None:
                    continue
                m = re.search(r"Mission/(\d+)/", path)
                if not m:
                    continue
                mid = int(m.group(1))
                if mid in by_mission and (mid, path) not in seen_paths:
                    seen_paths.add((mid, path))
                    by_mission[mid].append((int(perf_id), path))
        for mid in by_mission:
            by_mission[mid].sort(key=lambda x: (x[0], _natural_sort_key(x[1])))
        return by_mission

    @classmethod
    def _walk_act_dialogues(cls, node, out: list[tuple[int, str]], *, include_options: bool) -> None:
        """按演出树先序遍历提取 `(TalkSentenceID, kind)`，兼容 SimpleTalk / OptionTalk / Subtitle。"""
        if isinstance(node, list):
            for item in node:
                cls._walk_act_dialogues(item, out, include_options=include_options)
            return
        if not isinstance(node, dict):
            return

        # 1. PlayOptionTalk 里的 OptionList
        if "OptionList" in node and isinstance(node["OptionList"], list):
            if include_options:
                for opt in node["OptionList"]:
                    if isinstance(opt, dict) and opt.get("TalkSentenceID") is not None:
                        out.append((int(opt["TalkSentenceID"]), "decision"))
            for k, v in node.items():
                if k != "OptionList":
                    cls._walk_act_dialogues(v, out, include_options=include_options)
            return

        # 2. 直接携带 TalkSentenceID 的对白节点
        if node.get("TalkSentenceID") is not None:
            out.append((int(node["TalkSentenceID"]), "dialogue"))

        for k, v in node.items():
            if k == "TalkSentenceID":
                continue
            cls._walk_act_dialogues(v, out, include_options=include_options)

    def list_chapters(self) -> list[dict]:
        tm = self._load_textmap()
        missions = self._load_missions()
        by_ch: dict[str, dict] = {}
        for m in missions:
            cid = m.get("ChapterID")
            if cid is None:
                continue
            cid_s = str(cid)
            mtype = str(m.get("Type") or "")
            if cid_s not in by_ch:
                name = clean_text(self._resolve_hash(tm, m.get("Name")))
                by_ch[cid_s] = {
                    "chapter_id": cid_s,
                    "chapter_name": name or cid_s,
                    "entry_type": mtype or "MISSION",
                    "story_count": 0,
                }
            by_ch[cid_s]["story_count"] += 1
        return sorted(by_ch.values(), key=lambda x: _natural_sort_key(x["chapter_id"]))

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        tm = self._load_textmap()
        missions = self._load_missions()
        talk_map = self._load_talk_sentences()

        # 允许 chapter_id 传 ChapterID（如 100001 / 103001）或直接传单个 MainMissionID（如 1000101）
        selected = [m for m in missions if str(m.get("ChapterID")) == str(chapter_id)]
        if not selected:
            selected = [m for m in missions if str(m.get("MainMissionID")) == str(chapter_id)]
        if not selected:
            raise KeyError(f"unknown starrail chapter_id/mission_id={chapter_id!r}")

        wanted_stories = set(story_ids) if story_ids else None
        mission_ids = {int(m["MainMissionID"]) for m in selected if m.get("MainMissionID") is not None}
        perfs_by_mission = self._load_performances_for_missions(mission_ids)

        ch_name = clean_text(self._resolve_hash(tm, selected[0].get("Name"))) or str(chapter_id)

        for m in selected:
            mid = int(m["MainMissionID"])
            m_name = clean_text(self._resolve_hash(tm, m.get("Name"))) or str(mid)
            perf_list = perfs_by_mission.get(mid) or []
            emitted_any_from_act = False
            emitted_tids_for_mission: set[int] = set()

            for perf_id, rel_path in perf_list:
                stem = Path(rel_path).stem
                sid = f"{mid}_{stem}"
                if wanted_stories and sid not in wanted_stories and stem not in wanted_stories and str(mid) not in wanted_stories:
                    continue
                act_data = self._read_json(rel_path, optional=True)
                if act_data is None:
                    continue
                seq: list[tuple[int, str]] = []
                self._walk_act_dialogues(act_data, seq, include_options=include_non_box)
                if not seq:
                    continue
                emitted_any_from_act = True
                line_idx = 0
                prev_tid: int | None = None
                for tid, kind in seq:
                    if tid == prev_tid:
                        continue
                    prev_tid = tid
                    cfg = talk_map.get(tid)
                    if not cfg:
                        continue
                    txt = clean_text(self._resolve_hash(tm, cfg.get("TalkSentenceText")))
                    if not txt:
                        continue
                    spk = clean_speaker(self._resolve_hash(tm, cfg.get("TextmapTalkSentenceName")))
                    eff_kind = kind if kind == "decision" else ("dialogue" if spk else "narration")
                    emitted_tids_for_mission.add(tid)
                    yield StoryLine(
                        game=self.game,
                        chapter_id=str(chapter_id),
                        chapter_name=ch_name,
                        story_id=sid,
                        story_code=str(mid),
                        story_name=m_name,
                        avg_tag=str(perf_id),
                        line_index=line_idx,
                        speaker=spk,
                        text=txt,
                        kind=eff_kind,
                        raw_id=tid,
                    )
                    line_idx += 1

            # 补充同一场景（同 5 位前缀区间内）的跑图语音/过场对白（如 LevelOutput/Group 内的连续 TalkSentenceID）
            if emitted_any_from_act and emitted_tids_for_mission and not wanted_stories:
                by_p5: dict[int, list[int]] = {}
                for tid in emitted_tids_for_mission:
                    if tid >= 100_000_000:
                        by_p5.setdefault(tid // 10_000, []).append(tid)
                for p5, tids in sorted(by_p5.items()):
                    g7s = {t // 100 for t in tids}
                    lo, hi = min(tids), max(tids)
                    if len(g7s) >= 2 and (hi - lo) <= 5_000:
                        extra_by_g7: dict[int, list[int]] = {}
                        for tid in talk_map:
                            if lo <= tid <= hi + 200 and (tid // 10_000) == p5 and tid not in emitted_tids_for_mission:
                                extra_by_g7.setdefault(tid // 100, []).append(tid)
                        for g7 in sorted(extra_by_g7.keys()):
                            line_idx = 0
                            for tid in sorted(extra_by_g7[g7]):
                                cfg = talk_map[tid]
                                txt = clean_text(self._resolve_hash(tm, cfg.get("TalkSentenceText")))
                                if not txt:
                                    continue
                                spk = clean_speaker(self._resolve_hash(tm, cfg.get("TextmapTalkSentenceName")))
                                emitted_tids_for_mission.add(tid)
                                yield StoryLine(
                                    game=self.game,
                                    chapter_id=str(chapter_id),
                                    chapter_name=ch_name,
                                    story_id=f"{mid}_walk_{g7}",
                                    story_code=str(mid),
                                    story_name=m_name,
                                    avg_tag="walk_supplement",
                                    line_index=line_idx,
                                    speaker=spk,
                                    text=txt,
                                    kind="dialogue" if spk else "narration",
                                    raw_id=tid,
                                )
                                line_idx += 1

            # 兜底：若任务无 Act 文件（或最小离线数据仅有 TalkSentenceConfig），按 MainMissionID 数值前缀有序抽取
            if not emitted_any_from_act:
                sid = f"mission_{mid}"
                if wanted_stories and sid not in wanted_stories and str(mid) not in wanted_stories:
                    continue
                prefix = str(mid)
                matched_tids = sorted(tid for tid in talk_map if str(tid).startswith(prefix))
                line_idx = 0
                for tid in matched_tids:
                    cfg = talk_map[tid]
                    txt = clean_text(self._resolve_hash(tm, cfg.get("TalkSentenceText")))
                    if not txt:
                        continue
                    spk = clean_speaker(self._resolve_hash(tm, cfg.get("TextmapTalkSentenceName")))
                    yield StoryLine(
                        game=self.game,
                        chapter_id=str(chapter_id),
                        chapter_name=ch_name,
                        story_id=sid,
                        story_code=str(mid),
                        story_name=m_name,
                        avg_tag="prefix_fallback",
                        line_index=line_idx,
                        speaker=spk,
                        text=txt,
                        kind="dialogue" if spk else "narration",
                        raw_id=tid,
                    )
                    line_idx += 1


class EndfieldAdapter(RemoteTableAdapter):
    """明日方舟：终末地（rmxlinux/EndfieldData）适配器。

    JOIN `TableCfg/DialogTextTable.json` 与 `TableCfg/I18nTextTable_CN.json`，
    按 `dlg_<chapter>m<mission>_<scene>_<seq>` 拆章并按自然数字序排序。
    """

    game = "endfield"
    BASE_URL = "https://raw.githubusercontent.com/rmxlinux/EndfieldData/main"
    _KEY_RE = re.compile(r"^(dlg_[A-Za-z0-9]+(?:_[A-Za-z0-9]+)*?)_(\d+[A-Za-z]?)$")
    _CHAPTER_RE = re.compile(r"^dlg_([A-Za-z]+\d+)")

    def _load_tables(self) -> tuple[dict, dict[str, str]]:
        lang_map = {"zh_CN": "CN", "zh_TW": "TC", "en_US": "EN", "ja_JP": "JP", "ko_KR": "KR"}
        code = lang_map.get(self.lang, self.lang.upper())
        dlg = self._read_json("TableCfg/DialogTextTable.json")
        i18n = self._read_json(f"TableCfg/I18nTextTable_{code}.json")
        return dlg, {str(k): str(v) for k, v in i18n.items()}

    @classmethod
    def _parse_key(cls, key: str) -> tuple[str, str, str]:
        """返回 (chapter_group, story_id, seq_token)。"""
        m = cls._KEY_RE.match(key)
        if m:
            story_id, seq = m.group(1), m.group(2)
        else:
            story_id, seq = key, "0"
        mc = cls._CHAPTER_RE.match(story_id)
        chapter = mc.group(1) if mc else (story_id.split("_")[1] if "_" in story_id else "misc")
        return chapter, story_id, seq

    def _resolve_i18n(self, i18n: dict[str, str], obj) -> str:
        if not isinstance(obj, dict):
            return ""
        tid = obj.get("id")
        if tid is not None and str(tid) in i18n:
            return i18n[str(tid)]
        return str(obj.get("text") or "")

    def list_chapters(self) -> list[dict]:
        dlg, _ = self._load_tables()
        stories_by_ch: dict[str, set[str]] = {}
        for k in dlg.keys():
            ch, sid, _ = self._parse_key(k)
            stories_by_ch.setdefault(ch, set()).add(sid)
        return [
            {
                "chapter_id": ch,
                "chapter_name": ch,
                "entry_type": "DIALOG",
                "story_count": len(sids),
            }
            for ch, sids in sorted(stories_by_ch.items(), key=lambda kv: _natural_sort_key(kv[0]))
        ]

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        dlg, i18n = self._load_tables()
        wanted_stories = set(story_ids) if story_ids else None
        grouped: dict[str, list[tuple[str, str, dict]]] = {}

        # 支持 chapter_id 为整章前缀（如 e0、e1、a1）或具体任务前缀（如 e1m1、e0m0）
        exact_prefix = f"dlg_{chapter_id}_"
        mission_prefix = f"dlg_{chapter_id}"

        for k, entry in dlg.items():
            if not isinstance(entry, dict):
                continue
            ch, sid, seq = self._parse_key(k)
            match_ch = (
                ch == chapter_id
                or sid == chapter_id
                or sid.startswith(exact_prefix)
                or (re.match(r"^[A-Za-z]+\d+m\d+", chapter_id) and (sid == mission_prefix or sid.startswith(mission_prefix + "_")))
            )
            if not match_ch:
                continue
            if wanted_stories and sid not in wanted_stories:
                continue
            grouped.setdefault(sid, []).append((seq, k, entry))

        if not grouped:
            raise KeyError(f"unknown endfield chapter_id={chapter_id!r}")

        for sid in sorted(grouped.keys(), key=_natural_sort_key):
            rows = sorted(grouped[sid], key=lambda item: (_natural_sort_key(item[0]), item[1]))
            line_idx = 0
            for _seq, raw_key, entry in rows:
                txt = clean_text(self._resolve_i18n(i18n, entry.get("dialogText")))
                if not txt:
                    continue
                spk = clean_speaker(self._resolve_i18n(i18n, entry.get("actorName")))
                yield StoryLine(
                    game=self.game,
                    chapter_id=chapter_id,
                    chapter_name=chapter_id,
                    story_id=sid,
                    story_code=sid.removeprefix("dlg_"),
                    story_name=sid,
                    avg_tag=str(entry.get("audioOverride") or ""),
                    line_index=line_idx,
                    speaker=spk,
                    text=txt,
                    kind="dialogue" if spk else "narration",
                    raw_id=raw_key,
                )
                line_idx += 1


class ZenlessAdapter(RemoteTableAdapter):
    """绝区零（malu-no996/ZenlessData / Dimbreath/ZenlessData）适配器。

    合并 `TextMap/TextMapTemplateTb.json` 与 `TextMap/TextMapOverwriteTemplateTb.json`，
    结合 `FileCfg/ChapterConfigTemplateTb.json`、`SubtitleConfigTemplateTb.json`
    按章节与场景抽取有序对白（`Main_GalGame_*` / `GalGame_*` / `Main_Chat_*` / `MainChat_*` / `Subtitle`），
    并自动关联配对的 `*_Name_<seq>` 说话人键。
    """

    game = "zzz"
    BASE_URL = "https://raw.githubusercontent.com/malu-no996/ZenlessData/master"
    # 例：Main_GalGame_Chapter000_1000003_001、GalGame_Chapter050_010_001、MainChat_Chapter000_0001_01、Main_Chat_Chapter00_30000006_01
    _STORY_KEY_RE = re.compile(
        r"^(?:(?P<cat>Main|Side|Companion|Activity|InLevel)_)?(?P<kind>GalGame|Chat|MainChat)_?(?P<chap>Chapter[A-Za-z0-9]+)_(?P<scene>[A-Za-z0-9\-]+)_(?P<tail>.+)$"
    )
    _NAME_TAIL_RE = re.compile(r"^Name_(.+)$", re.IGNORECASE)

    # 章节别名归一（如 Chapter00/Chapter000 同属序章、Chapter05/Chapter050 同属第五章）
    CHAPTER_DISPLAY: dict[str, str] = {
        "Chapter00": "序章",
        "Chapter000": "序章",
        "Chapter01": "第一章",
        "Chapter010": "第一章",
        "Chapter02": "第二章",
        "Chapter025": "第二章间章",
        "Chapter03": "第三章",
        "Chapter030": "第三章",
        "Chapter04": "第四章",
        "Chapter040": "第四章",
        "Chapter05": "第五章",
        "Chapter050": "第五章",
        "Chapter060": "第一季·尾音上",
        "Chapter070": "第一季·尾音下",
    }

    def _load_textmap(self) -> dict[str, str]:
        lang_suffix = {"zh_CN": "", "zh_TW": "_CHT", "en_US": "_EN", "ja_JP": "_JA", "ko_KR": "_KO"}.get(self.lang, "")
        base = self._read_json(f"TextMap/TextMap{lang_suffix}TemplateTb.json")
        out = {str(k): str(v) for k, v in base.items()}
        over = self._read_json(f"TextMap/TextMap{lang_suffix}OverwriteTemplateTb.json", optional=True)
        if isinstance(over, dict):
            for k, v in over.items():
                out[str(k)] = str(v)
        return out

    @classmethod
    def _canonical_chapter(cls, raw_chap: str) -> str:
        # 保留 Chapter110/Chapter210 等三位数新季章节，仅将 000..050 与 00..05 对应合并时通过显式前缀支持
        return raw_chap

    @classmethod
    def _parse_story_key(cls, key: str) -> tuple[str, str, str, str, bool] | None:
        """返回 (chapter_id, story_id, seq_key, scene_token, is_name_key)。"""
        m = cls._STORY_KEY_RE.match(key)
        if not m:
            return None
        cat = m.group("cat") or ""
        kind = m.group("kind")
        chap = cls._canonical_chapter(m.group("chap"))
        scene = m.group("scene")
        tail = m.group("tail")
        is_name = False
        m_name = cls._NAME_TAIL_RE.match(tail)
        if m_name:
            is_name = True
            seq_key = m_name.group(1)
        else:
            # 跳过纯非序号键（如 _Title / _Desc）
            if not re.search(r"\d", tail):
                return None
            seq_key = tail
        prefix = f"{cat}_" if cat else ""
        story_id = f"{prefix}{kind}_{chap}_{scene}"
        return chap, story_id, seq_key, scene, is_name

    def _collect_subtitle_groups(self, tm: dict[str, str]) -> dict[str, list[tuple[int, str, str]]]:
        """从 FileCfg/SubtitleConfigTemplateTb.json 抽取有序过场/线索字幕组。"""
        sub_tb = self._read_json("FileCfg/SubtitleConfigTemplateTb.json", optional=True)
        if not isinstance(sub_tb, dict) or not sub_tb:
            return {}
        rows = next((v for v in sub_tb.values() if isinstance(v, list)), [])
        lang_tag = {"zh_CN": "Chinese(PRC)", "zh_TW": "Chinese(Taiwan)", "en_US": "English", "ja_JP": "Japanese"}.get(
            self.lang, "Chinese(PRC)"
        )
        groups: dict[str, list[tuple[int, str, str]]] = {}
        for idx, row in enumerate(rows):
            if not isinstance(row, dict):
                continue
            vals = list(row.values())
            if lang_tag not in vals:
                continue
            group_name = ""
            tm_key = ""
            seq_no = idx
            for v in vals:
                if isinstance(v, int) and seq_no == idx:
                    seq_no = v
                elif isinstance(v, str):
                    if "/" in v and not group_name:
                        group_name = v
                    elif v in tm and not tm_key:
                        tm_key = v
            if group_name and tm_key:
                groups.setdefault(group_name, []).append((seq_no, tm_key, tm[tm_key]))
        return groups

    def list_chapters(self) -> list[dict]:
        tm = self._load_textmap()
        stories_by_ch: dict[str, set[str]] = {}
        for k in tm.keys():
            parsed = self._parse_story_key(k)
            if not parsed or parsed[4]:
                continue
            chap, sid, _seq, _scene, _ = parsed
            stories_by_ch.setdefault(chap, set()).add(sid)
        out = [
            {
                "chapter_id": ch,
                "chapter_name": self.CHAPTER_DISPLAY.get(ch, ch),
                "entry_type": "STORY",
                "story_count": len(sids),
            }
            for ch, sids in sorted(stories_by_ch.items(), key=lambda kv: _natural_sort_key(kv[0]))
        ]
        sub_groups = self._collect_subtitle_groups(tm)
        if sub_groups:
            out.append({
                "chapter_id": "Subtitle",
                "chapter_name": "过场与线索字幕",
                "entry_type": "SUBTITLE",
                "story_count": len(sub_groups),
            })
        return out

    def extract_chapter(
        self,
        chapter_id: str,
        *,
        story_ids: list[str] | None = None,
        include_non_box: bool = True,
    ) -> Iterator[StoryLine]:
        tm = self._load_textmap()
        wanted_stories = set(story_ids) if story_ids else None

        if chapter_id.lower() == "subtitle":
            sub_groups = self._collect_subtitle_groups(tm)
            for gname in sorted(sub_groups.keys(), key=_natural_sort_key):
                sid = gname.replace("/", "_")
                if wanted_stories and sid not in wanted_stories and gname not in wanted_stories:
                    continue
                rows = sorted(sub_groups[gname], key=lambda x: x[0])
                line_idx = 0
                for seq_no, tm_key, raw_txt in rows:
                    txt = clean_text(raw_txt)
                    if not txt:
                        continue
                    yield StoryLine(
                        game=self.game,
                        chapter_id="Subtitle",
                        chapter_name="过场与线索字幕",
                        story_id=sid,
                        story_code=gname,
                        story_name=gname,
                        avg_tag="subtitle",
                        line_index=line_idx,
                        speaker="",
                        text=txt,
                        kind="subtitle",
                        raw_id=tm_key,
                    )
                    line_idx += 1
            return

        # 兼容别名（如传 Chapter00 同时囊括 Chapter00 与 Chapter000，传 Chapter050 则精确命中 Chapter050）
        aliases = {chapter_id}
        if re.fullmatch(r"Chapter0[0-5]", chapter_id):
            aliases.add(chapter_id + "0")

        names_by_story_seq: dict[tuple[str, str], str] = {}
        lines_by_story: dict[str, list[tuple[str, str, str, str]]] = {}  # story_id -> [(seq, key, scene, raw_text)]

        for k, raw_val in tm.items():
            parsed = self._parse_story_key(k)
            if not parsed:
                continue
            chap, sid, seq_key, scene, is_name = parsed
            if chap not in aliases:
                continue
            if wanted_stories and sid not in wanted_stories:
                continue
            if is_name:
                names_by_story_seq[(sid, seq_key)] = clean_speaker(raw_val)
            else:
                lines_by_story.setdefault(sid, []).append((seq_key, k, scene, raw_val))

        if not lines_by_story:
            raise KeyError(f"unknown zzz chapter_id={chapter_id!r}")

        ch_name = self.CHAPTER_DISPLAY.get(chapter_id, chapter_id)
        for sid in sorted(lines_by_story.keys(), key=_natural_sort_key):
            rows = sorted(lines_by_story[sid], key=lambda item: (_natural_sort_key(item[0]), item[1]))
            line_idx = 0
            for seq_key, raw_key, scene, raw_val in rows:
                txt = clean_text(raw_val)
                if not txt:
                    continue
                spk = names_by_story_seq.get((sid, seq_key), "")
                # 若 PerformTemplateTb 的 Title_<scene> 存在则作为可读场景标题
                title = clean_text(tm.get(f"Title_{scene}", "")) or scene
                yield StoryLine(
                    game=self.game,
                    chapter_id=chapter_id,
                    chapter_name=ch_name,
                    story_id=sid,
                    story_code=scene,
                    story_name=title,
                    avg_tag="",
                    line_index=line_idx,
                    speaker=spk,
                    text=txt,
                    kind="dialogue",
                    raw_id=raw_key,
                )
                line_idx += 1


ADAPTERS: dict[str, type[StoryAdapter]] = {
    "arknights": ArknightsStoryJsonAdapter,
    "arknights_story_json": ArknightsStoryJsonAdapter,
    "arknights_gamedata": ArknightsGameDataAdapter,
    "limbus": LimbusCompanyAdapter,
    "starrail": StarRailAdapter,
    "hsr": StarRailAdapter,
    "endfield": EndfieldAdapter,
    "zzz": ZenlessAdapter,
    "zenless": ZenlessAdapter,
}


def write_jsonl(lines: Iterable[StoryLine], out_path: Path) -> dict:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    stories: list[str] = []
    seen_stories: set[str] = set()
    kinds: dict[str, int] = {}
    with out_path.open("w", encoding="utf-8") as fh:
        for rec in lines:
            fh.write(rec.to_json() + "\n")
            count += 1
            kinds[rec.kind] = kinds.get(rec.kind, 0) + 1
            if rec.story_id not in seen_stories:
                seen_stories.add(rec.story_id)
                stories.append(rec.story_id)
    return {
        "output": str(out_path),
        "total_lines": count,
        "story_count": len(stories),
        "stories": stories,
        "kinds": kinds,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="构建游戏剧情有序台词库 JSONL")
    ap.add_argument("--game", default="arknights", choices=sorted(ADAPTERS.keys()), help="游戏/数据源适配器")
    ap.add_argument("--chapter", help="章节 ID（如 main_0、main_8、main_15）")
    ap.add_argument("--stories", nargs="*", help="仅导出指定 story_id 或 storyCode")
    ap.add_argument("--list-chapters", action="store_true", help="列出可用章节")
    ap.add_argument("--local-repo", type=Path, help="本地数据仓路径（可选）")
    ap.add_argument("--cache-dir", type=Path, help="远端拉取本地缓存目录")
    ap.add_argument("--lang", default="zh_CN", help="语言目录（默认 zh_CN）")
    ap.add_argument("--box-only", action="store_true", help="仅保留底部对白框台词（过滤 subtitle/sticker/decision）")
    ap.add_argument("-o", "--output", type=Path, help="输出 JSONL 路径")
    args = ap.parse_args(argv)

    adapter = ADAPTERS[args.game](local_repo=args.local_repo, cache_dir=args.cache_dir, lang=args.lang)

    if args.list_chapters:
        for ch in adapter.list_chapters():
            print(f"{ch['chapter_id']:24s} | {ch['entry_type']:12s} | stories={ch['story_count']:3d} | {ch['chapter_name']}")
        return 0

    if not args.chapter or not args.output:
        ap.error("需要同时指定 --chapter 和 -o/--output（或使用 --list-chapters）")

    summary = write_jsonl(
        adapter.extract_chapter(args.chapter, story_ids=args.stories, include_non_box=not args.box_only),
        args.output,
    )
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
