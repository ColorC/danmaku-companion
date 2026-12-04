#!/usr/bin/env python3
"""tools/story_index.py 离线单元测试（无需联网）。"""
from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from story_index import (
    ArknightsGameDataAdapter,
    ArknightsStoryJsonAdapter,
    EndfieldAdapter,
    LimbusCompanyAdapter,
    StarRailAdapter,
    ZenlessAdapter,
    clean_speaker,
    clean_text,
)


class StoryIndexTest(unittest.TestCase):
    def test_clean_text_strips_rich_tags_keeps_nickname(self):
        raw = '<color=#ff0000>“Dr.{@nickname}，</color>准备好了吗？”\\n  <i>出发！</i>'
        self.assertEqual(clean_text(raw), "“Dr.{@nickname}，准备好了吗？” 出发！")

    def test_clean_text_mihoyo_and_endfield_tags(self):
        raw_hsr = "系统时间<unbreak>23</unbreak>时，{RUBY_B#星核猎手}艾利欧{RUBY_E#}说{NICKNAME}和{M#他}{F#她}来了。"
        self.assertEqual(clean_text(raw_hsr), "系统时间23时，艾利欧说{@nickname}和他来了。")
        raw_ef = "有个<@qu.key>锚点</>突然坠入了基地内部。"
        self.assertEqual(clean_text(raw_ef), "有个锚点突然坠入了基地内部。")
        self.assertEqual(clean_speaker("工团成员{e1m2_员工锤}"), "工团成员")

    def test_arknights_json_and_txt_adapters_consistent(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            excel_dir = root / "zh_CN" / "gamedata" / "excel"
            story_dir = root / "zh_CN" / "gamedata" / "story" / "obt" / "main"
            excel_dir.mkdir(parents=True)
            story_dir.mkdir(parents=True)

            review = {
                "main_99": {
                    "id": "main_99",
                    "name": "测试章节",
                    "entryType": "MAINLINE",
                    "infoUnlockDatas": [
                        {
                            "storyId": "main_99_01",
                            "storyCode": "99-1",
                            "storyName": "序幕",
                            "avgTag": "行动前",
                            "storyTxt": "obt/main/level_main_99-01_beg",
                        }
                    ],
                }
            }
            (excel_dir / "story_review_table.json").write_text(json.dumps(review), encoding="utf-8")

            json_story = {
                "storyCode": "99-1",
                "storyName": "序幕",
                "avgTag": "行动前",
                "storyList": [
                    {"id": 1, "prop": "name", "attributes": {"name": "阿米娅", "content": "  博士，醒醒！"}},
                    {"id": 2, "prop": "name", "attributes": {"content": "四周一片寂静。"}},
                    {"id": 3, "prop": "multiline", "attributes": {"name": "凯尔希", "content": "听好，"}},
                    {"id": 4, "prop": "multiline", "attributes": {"name": "凯尔希", "content": "一切才刚开始。", "end": "true"}},
                    {"id": 5, "prop": "Subtitle", "attributes": {"text": "<color=#fff>中央字幕</color>"}},
                    {"id": 6, "prop": "Decision", "attributes": {"options": "继续前进;原地观察", "values": "1;2"}},
                ],
            }
            (story_dir / "level_main_99-01_beg.json").write_text(json.dumps(json_story), encoding="utf-8")

            txt_story = "\n".join([
                '[HEADER(key="t")]',
                '[name="阿米娅"]  博士，醒醒！',
                '四周一片寂静。',
                '[multiline(name="凯尔希")]听好，',
                '[multiline(name="凯尔希",end=true)]一切才刚开始。',
                '[Subtitle(text="<color=#fff>中央字幕</color>", x=300)]',
                '[Decision(options="继续前进;原地观察", values="1;2")]',
            ])
            (story_dir / "level_main_99-01_beg.txt").write_text(txt_story, encoding="utf-8")

            j_lines = list(ArknightsStoryJsonAdapter(local_repo=root).extract_chapter("main_99"))
            t_lines = list(ArknightsGameDataAdapter(local_repo=root).extract_chapter("main_99"))

            self.assertEqual(len(j_lines), 5)
            self.assertEqual([(x.line_index, x.speaker, x.text, x.kind) for x in j_lines],
                             [(x.line_index, x.speaker, x.text, x.kind) for x in t_lines])
            self.assertEqual(j_lines[2].text, "听好，一切才刚开始。")
            self.assertEqual(j_lines[3].kind, "subtitle")
            self.assertEqual(j_lines[4].kind, "decision")

    def test_limbus_adapter(self):
        with tempfile.TemporaryDirectory() as td:
            sd = Path(td) / "StoryData"
            sd.mkdir(parents=True)
            (sd / "1D101A.json").write_text(
                json.dumps({
                    "dataList": [
                        {"id": 0, "place": "梅菲斯托费勒斯", "teller": "但丁", "content": "<color=#f00>嘀嗒嘀嗒……</color>"},
                        {"id": 1, "place": "梅菲斯托费勒斯", "teller": "", "content": "车厢里回荡着钟声。"},
                        {"id": 2, "model": "이스마엘", "content": "哪怕在其他安保公司就职，也比现在这样好吧……"},
                        {"id": 3, "model": "그레고르다침", "content": "啊……对不起。"},
                    ]
                }),
                encoding="utf-8",
            )
            adapter = LimbusCompanyAdapter(local_repo=Path(td))
            chapters = adapter.list_chapters()
            self.assertEqual(chapters[0]["chapter_id"], "1D")
            lines = list(adapter.extract_chapter("1D"))
            self.assertEqual(len(lines), 4)
            self.assertEqual(lines[0].speaker, "但丁")
            self.assertEqual(lines[0].text, "嘀嗒嘀嗒……")
            self.assertEqual(lines[1].kind, "narration")
            self.assertEqual(lines[2].speaker, "以实玛利")
            self.assertEqual(lines[3].speaker, "格里高尔")
            self.assertEqual(lines[3].story_name, "梅菲斯托费勒斯")

    def test_starrail_adapter_act_and_prefix_fallback(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "ExcelOutput").mkdir(parents=True)
            (root / "TextMap").mkdir(parents=True)
            (root / "Config" / "Level" / "Mission" / "1000101" / "Act").mkdir(parents=True)

            (root / "TextMap" / "TextMapCHS.json").write_text(
                json.dumps({
                    "10": "混乱行至深处",
                    "11": "星穹余韵",
                    "101": "卡芙卡",
                    "102": "{RUBY_B#星核猎手}艾利欧{RUBY_E#}看见的未来不会出错。",
                    "103": "银狼",
                    "104": "系统时间<unbreak>23</unbreak>时，该出发了，{NICKNAME}。",
                    "105": "选哪一个？",
                    "106": "前缀兜底台词。",
                }),
                encoding="utf-8",
            )
            (root / "ExcelOutput" / "MainMission.json").write_text(
                json.dumps([
                    {"MainMissionID": 1000101, "Type": "Main", "DisplayPriority": 1, "ChapterID": 100001, "Name": {"Hash": 10}},
                    {"MainMissionID": 1000102, "Type": "Main", "DisplayPriority": 2, "ChapterID": 100001, "Name": {"Hash": 11}},
                ]),
                encoding="utf-8",
            )
            (root / "ExcelOutput" / "TalkSentenceConfig.json").write_text(
                json.dumps([
                    {"TalkSentenceID": 200010201, "TextmapTalkSentenceName": {"Hash": 101}, "TalkSentenceText": {"Hash": 102}},
                    {"TalkSentenceID": 200010202, "TextmapTalkSentenceName": {"Hash": 103}, "TalkSentenceText": {"Hash": 104}},
                    {"TalkSentenceID": 200010203, "TalkSentenceText": {"Hash": 105}},
                    {"TalkSentenceID": 100010201, "TextmapTalkSentenceName": {"Hash": 101}, "TalkSentenceText": {"Hash": 106}},
                ]),
                encoding="utf-8",
            )
            (root / "ExcelOutput" / "PerformanceD.json").write_text(
                json.dumps([
                    {"PerformanceID": 100010104, "PerformancePath": "Config/Level/Mission/1000101/Act/Act100010104.json"}
                ]),
                encoding="utf-8",
            )
            (root / "Config" / "Level" / "Mission" / "1000101" / "Act" / "Act100010104.json").write_text(
                json.dumps({
                    "OnStartSequece": [
                        {
                            "TaskList": [
                                {"SimpleTalkList": [{"TalkSentenceID": 200010201}, {"TalkSentenceID": 200010202}]},
                                {"OptionList": [{"TalkSentenceID": 200010203}]},
                            ]
                        }
                    ]
                }),
                encoding="utf-8",
            )

            adapter = StarRailAdapter(local_repo=root)
            chapters = adapter.list_chapters()
            self.assertEqual(len(chapters), 1)
            self.assertEqual(chapters[0]["chapter_id"], "100001")
            self.assertEqual(chapters[0]["chapter_name"], "混乱行至深处")

            lines = list(adapter.extract_chapter("100001"))
            self.assertEqual(len(lines), 4)
            self.assertEqual([(l.story_id, l.line_index, l.speaker, l.kind) for l in lines], [
                ("1000101_Act100010104", 0, "卡芙卡", "dialogue"),
                ("1000101_Act100010104", 1, "银狼", "dialogue"),
                ("1000101_Act100010104", 2, "", "decision"),
                ("mission_1000102", 0, "卡芙卡", "dialogue"),
            ])
            self.assertEqual(lines[0].text, "艾利欧看见的未来不会出错。")
            self.assertEqual(lines[1].text, "系统时间23时，该出发了，{@nickname}。")

            box_only = list(adapter.extract_chapter("100001", include_non_box=False))
            self.assertEqual(len(box_only), 3)

    def test_endfield_adapter_natural_order_and_i18n_join(self):
        with tempfile.TemporaryDirectory() as td:
            tc = Path(td) / "TableCfg"
            tc.mkdir(parents=True)
            (tc / "I18nTextTable_CN.json").write_text(
                json.dumps({
                    "1": "佩丽卡",
                    "2": "工团成员{e1m2_员工锤}",
                    "101": "管理员！你还好吗？",
                    "102": "有个<@qu.key>锚点</>突然坠入基地。",
                    "110": "第十句应排在第二句之后。",
                    "201": "第二段对白。",
                }),
                encoding="utf-8",
            )
            (tc / "DialogTextTable.json").write_text(
                json.dumps({
                    "dlg_e1m1_1_010": {"actorName": {"id": 1}, "dialogText": {"id": 110}},
                    "dlg_e1m1_1_001": {"actorName": {"id": 1}, "dialogText": {"id": 101}},
                    "dlg_e1m1_1_002": {"actorName": {"id": 2}, "dialogText": {"id": 102}},
                    "dlg_e1m1_2_001": {"actorName": {"id": 0}, "dialogText": {"id": 201}},
                }),
                encoding="utf-8",
            )

            adapter = EndfieldAdapter(local_repo=Path(td))
            chs = adapter.list_chapters()
            self.assertEqual([c["chapter_id"] for c in chs], ["e1"])
            self.assertEqual(chs[0]["story_count"], 2)

            lines = list(adapter.extract_chapter("e1m1"))
            self.assertEqual([(l.story_id, l.line_index, l.speaker, l.text, l.kind) for l in lines], [
                ("dlg_e1m1_1", 0, "佩丽卡", "管理员！你还好吗？", "dialogue"),
                ("dlg_e1m1_1", 1, "工团成员", "有个锚点突然坠入基地。", "dialogue"),
                ("dlg_e1m1_1", 2, "佩丽卡", "第十句应排在第二句之后。", "dialogue"),
                ("dlg_e1m1_2", 0, "", "第二段对白。", "narration"),
            ])

    def test_zzz_adapter_textmap_overwrite_and_subtitles(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "TextMap").mkdir(parents=True)
            (root / "FileCfg").mkdir(parents=True)

            (root / "TextMap" / "TextMapTemplateTb.json").write_text(
                json.dumps({
                    "Title_1000003": "「稍事休息」",
                    "Main_GalGame_Chapter000_1000003_002": "{M#哲}{F#铃}，先休息一下吧。",
                    "Main_GalGame_Chapter000_1000003_001": "克里特空洞，旧地铁枢纽站某处。",
                    "Main_GalGame_Chapter000_1000003_010": "第十句自然排序。",
                    "Main_Chat_Chapter00_30000006_01": "去<color=#FFAF2C>HDD</color>接委托吧~",
                    "Main_Chat_Chapter00_30000006_Name_01": "铃",
                    "Clue_Limbo01_001_001": "过场字幕第一句。",
                }),
                encoding="utf-8",
            )
            (root / "TextMap" / "TextMapOverwriteTemplateTb.json").write_text(
                json.dumps({
                    "Main_GalGame_Chapter000_1000003_001": "克里特空洞，旧地铁枢纽站某处（修订）。",
                }),
                encoding="utf-8",
            )
            (root / "FileCfg" / "SubtitleConfigTemplateTb.json").write_text(
                json.dumps({
                    "ROWS": [
                        {"A": 1, "B": "VO_Clue/Limbo01/Clue_Limbo01_001", "C": "Chinese(PRC)", "D": "Clue_Limbo01_001_001"}
                    ]
                }),
                encoding="utf-8",
            )

            adapter = ZenlessAdapter(local_repo=root)
            ch_ids = [c["chapter_id"] for c in adapter.list_chapters()]
            self.assertIn("Chapter00", ch_ids)
            self.assertIn("Chapter000", ch_ids)
            self.assertIn("Subtitle", ch_ids)

            lines = list(adapter.extract_chapter("Chapter00"))
            self.assertEqual(len(lines), 4)
            # Chapter000 的 001/002/010 应按自然数排序且应用 Overwrite
            gal_lines = [l for l in lines if l.story_id == "Main_GalGame_Chapter000_1000003"]
            self.assertEqual([l.text for l in gal_lines], [
                "克里特空洞，旧地铁枢纽站某处（修订）。",
                "哲，先休息一下吧。",
                "第十句自然排序。",
            ])
            self.assertEqual(gal_lines[0].story_name, "「稍事休息」")

            chat_lines = [l for l in lines if l.story_id == "Main_Chat_Chapter00_30000006"]
            self.assertEqual(len(chat_lines), 1)
            self.assertEqual(chat_lines[0].speaker, "铃")
            self.assertEqual(chat_lines[0].text, "去HDD接委托吧~")

            sub_lines = list(adapter.extract_chapter("Subtitle"))
            self.assertEqual(len(sub_lines), 1)
            self.assertEqual(sub_lines[0].kind, "subtitle")
            self.assertEqual(sub_lines[0].text, "过场字幕第一句。")


if __name__ == "__main__":
    unittest.main()
