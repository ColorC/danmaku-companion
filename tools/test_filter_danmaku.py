#!/usr/bin/env python3
"""tools/filter_danmaku.py 离线单元测试。"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import filter_danmaku as fd  # noqa: E402


class FilterDanmakuTest(unittest.TestCase):
    def test_rules_drop_up_and_meta_but_keep_story_reactions(self):
        records = [
            # Should drop (source-specific UP alias)
            {"story_id": "level_st_14-01", "line_index": 10, "text": "杨颜:释怀地笑了", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 11, "text": "老杨这波分析绝了", "source_id": "BV1eT421X7Nc#p1"},
            # Should drop (livestream / playback / spoiler / clock meta)
            {"story_id": "level_st_14-01", "line_index": 12, "text": "昨天在直播间看过这段", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 13, "text": "主播快点下一页啊", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 14, "text": "求BGM名字！", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 15, "text": "二倍速过剧情真爽", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 16, "text": "前面别剧透了求求", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 17, "text": "2024.5.1打卡", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 18, "text": "鼠标移开挡字幕了", "source_id": "BV1eT421X7Nc#p1"},
            # Should keep (genuine Arknights story reactions & traps that must NOT be false-positived)
            {"story_id": "level_st_14-01", "line_index": 20, "text": "阿米娅竖耳朵了好可爱", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 21, "text": "卡兹戴尔的历史太沉重了", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 22, "text": "大小特告别直接泪目", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 23, "text": "W不愧是祖宗发射器哈哈哈", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 24, "text": "PULL UP! 坠机警告", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 25, "text": "有logos缓冲，应该还好", "source_id": "BV1eT421X7Nc#p1"},
            {"story_id": "level_st_14-01", "line_index": 26, "text": "真正的U酱主播单推人 赫德雷", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 27, "text": "时间上来讲这其实是第一次", "source_id": "BV1Zp421S739#p1"},
            {"story_id": "level_st_14-01", "line_index": 28, "text": "鹰角你没有心😭", "source_id": "BV1eT421X7Nc#p1"},
        ]

        global_names, per_source = fd.parse_up_aliases(
            ["BV1eT421X7Nc=杨颜,杨颜同学,颜子,老杨"], []
        )
        kept, dropped, stats = fd.filter_danmaku_records(
            records,
            mode="rules",
            global_up_names=global_names,
            per_source_aliases=per_source,
        )
        self.assertEqual(stats["total_before"], 18)
        self.assertEqual(len(dropped), 9)
        self.assertEqual(len(kept), 9)
        kept_texts = [r["text"] for r in kept]
        self.assertIn("卡兹戴尔的历史太沉重了", kept_texts)
        self.assertIn("PULL UP! 坠机警告", kept_texts)
        self.assertIn("有logos缓冲，应该还好", kept_texts)
        self.assertIn("真正的U酱主播单推人 赫德雷", kept_texts)
        self.assertIn("时间上来讲这其实是第一次", kept_texts)

    def test_pronunciation_correction_filter_catches_pinyin_without_false_positives(self):
        records = [
            # Should drop: bracketed pinyin / standalone pinyin / homophone correction
            {"story_id": "s1", "line_index": 1, "text": "桂棹（zhao）兮兰桨", "source_id": "up1"},
            {"story_id": "s1", "line_index": 2, "text": "zhao吧", "source_id": "up1"},
            {"story_id": "s1", "line_index": 3, "text": "音同照", "source_id": "up1"},
            {"story_id": "s1", "line_index": 4, "text": "高亢（kang）", "source_id": "up1"},
            {"story_id": "s1", "line_index": 5, "text": "棹读作照", "source_id": "up1"},
            {"story_id": "s1", "line_index": 6, "text": "这个字念zhào", "source_id": "up1"},
            {"story_id": "s1", "line_index": 7, "text": "棹读照", "source_id": "up1"},
            # Should keep: meme brackets & normal words containing 念/读
            {"story_id": "s1", "line_index": 10, "text": "坍缩体（bushi）", "source_id": "up1"},
            {"story_id": "s1", "line_index": 11, "text": "太吓人了，再看一眼（doge)", "source_id": "up1"},
            {"story_id": "s1", "line_index": 12, "text": "你说是，那便是（dogo）", "source_id": "up1"},
            {"story_id": "s1", "line_index": 13, "text": "何大雷：大学不是白念的！", "source_id": "up1"},
            {"story_id": "s1", "line_index": 14, "text": "天天念叨过去的老登", "source_id": "up1"},
            {"story_id": "s1", "line_index": 15, "text": "AUGHHHHH", "source_id": "up1"},
        ]
        kept, dropped, stats = fd.filter_danmaku_records(records, mode="rules")
        self.assertEqual(len(dropped), 7)
        self.assertEqual(stats["dropped_by_category"].get("pronunciation_correction"), 7)
        self.assertEqual(len(kept), 6)
        kept_texts = [r["text"] for r in kept]
        self.assertIn("坍缩体（bushi）", kept_texts)
        self.assertIn("太吓人了，再看一眼（doge)", kept_texts)
        self.assertIn("何大雷：大学不是白念的！", kept_texts)

    def test_heat_and_independence_density_selection_prefers_consensus_and_drops_fragments(self):
        records = [
            # Context-dependent fragment & bare ASCII sound effect & pronunciation leak (should lose)
            {"t_sec": 3.0, "text": "是一直都小", "weight": 8, "merged_count": 1},
            {"t_sec": 6.0, "text": "hughhhhhhh", "weight": 9, "merged_count": 1},
            {"t_sec": 10.0, "text": "打个哈欠怎么还地震了", "weight": 8, "merged_count": 1},
            {"t_sec": 12.0, "text": "桂棹（zhao）兮兰桨", "weight": 11, "merged_count": 2},
            # Strong consensus cluster + high weight standalone reactions (should win!)
            {"t_sec": 8.0, "text": "小特:现场编好累啊", "weight": 11, "merged_count": 1},
            {"t_sec": 15.0, "text": "会赢的（并不）", "weight": 11, "merged_count": 2},
            {"t_sec": 16.0, "text": "会赢的", "weight": 10, "merged_count": 1},
            {"t_sec": 28.0, "text": "全是暗喻啊", "weight": 11, "merged_count": 1},
            {"t_sec": 42.0, "text": "阿米娅竖耳朵好可爱！", "weight": 11, "merged_count": 2},
        ]
        picked = fd.select_danmaku_by_heat_and_independence(records, target_count=4)
        picked_texts = [r["text"] for r in picked]
        self.assertEqual(len(picked_texts), 4)
        self.assertNotIn("是一直都小", picked_texts)
        self.assertNotIn("hughhhhhhh", picked_texts)
        self.assertNotIn("桂棹（zhao）兮兰桨", picked_texts)
        self.assertNotIn("打个哈欠怎么还地震了", picked_texts)
        # Should not pick both "会赢的（并不）" and "会赢的"
        self.assertLessEqual(sum(1 for t in picked_texts if "会赢的" in t), 1)
        self.assertIn("小特:现场编好累啊", picked_texts)
        self.assertIn("阿米娅竖耳朵好可爱！", picked_texts)
        # Chronological order preserved
        self.assertEqual([r["t_sec"] for r in picked], sorted(r["t_sec"] for r in picked))


if __name__ == "__main__":
    unittest.main()
