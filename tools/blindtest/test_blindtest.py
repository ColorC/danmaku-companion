#!/usr/bin/env python3
"""W7a 盲测工具链离线单元测试（无需联网、无需视频、无需测试机）。"""
from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from tools.blindtest.ass_renderer import DanmakuItem, RenderConfig, render_danmaku_to_ass
from tools.blindtest.build_blindtest import (
    build_pair_assignments,
    make_random_control_items,
    parse_dmc_dry_run_stdout,
    project_fixed_danmaku_window,
    select_danmaku_items_by_heat,
)
from tools.blindtest.build_html import build_blindtest_html
from tools.blindtest.gemini_judge import aggregate_blindtest_results


class TestBlindtestPipeline(unittest.TestCase):
    def test_ass_renderer_uniform_and_non_overlapping(self) -> None:
        items = [
            DanmakuItem(t_sec=2.0, text="第一条测试弹幕", mode="scroll", color_rgb=0xFF0000),
            DanmakuItem(t_sec=2.1, text="第二条{含特殊字符}\\测试", mode="scroll", color_rgb=0x00FF00),
            DanmakuItem(t_sec=2.2, text="顶部固定弹幕", mode="top", color_rgb=0xFFD700),
            DanmakuItem(t_sec=2.3, text="底部固定弹幕", mode="bottom", color_rgb=0x66F0FF),
        ]
        cfg = RenderConfig(preserve_color=False)
        ass, stats = render_danmaku_to_ass(items, clip_duration_s=30.0, cfg=cfg)
        self.assertEqual(stats["placed_count"], 4)
        self.assertEqual(stats["dropped_count"], 0)
        # 盲测默认统一白字，不应出现自定义 \c&H 颜色标签
        self.assertNotIn("\\c&H", ass)
        # 特殊大括号与反斜杠必须被转义
        self.assertIn("第二条｛含特殊字符｝＼测试", ass)
        # 同刻两条滚动弹幕必须分到不同 Y 坐标泳道
        self.assertIn(",24,", ass)
        self.assertIn(",60,", ass)

    def test_project_fixed_danmaku_to_anchors(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td)
            anchors = p / "anchors.jsonl"
            fixed = p / "fixed.jsonl"
            anchors.write_text(
                "\n".join([
                    json.dumps({"story_id": "level_st_14-01", "line_index": 10, "t_start_ms": 100000, "t_end_ms": 105000}),
                    json.dumps({"story_id": "level_st_14-01", "line_index": 11, "t_start_ms": 106000, "t_end_ms": 112000}),
                ]),
                encoding="utf-8",
            )
            fixed.write_text(
                "\n".join([
                    json.dumps({"story_id": "level_st_14-01", "line_index": 10, "offset_ms": 1200, "text": "兔兔可爱", "mode": 1}),
                    json.dumps({"story_id": "level_st_14-01", "line_index": 11, "offset_ms": 2500, "text": "笑死我了", "mode": 5}),
                    json.dumps({"story_id": "level_st_14-01", "line_index": 99, "offset_ms": 500, "text": "不在锚点表", "mode": 1}),
                ]),
                encoding="utf-8",
            )
            items, meta = project_fixed_danmaku_window(anchors, fixed, 95.0, 120.0)
            self.assertEqual(len(items), 2)
            self.assertAlmostEqual(items[0].t_sec, 6.2, places=2)
            self.assertAlmostEqual(items[1].t_sec, 13.5, places=2)
            self.assertEqual(items[1].mode, "top")
            self.assertEqual(meta["anchors_in_window"], 2)

    def test_parse_dmc_dry_run_and_random_control_c(self) -> None:
        sample = """[t= 283.000s] EVENT arknights/ocr_hit -> 3 action(s)
   +@283.000s [ak_battle_mission_clear] DANMAKU(Scroll) "帅！！这把稳稳拿下！"
   +@283.300s [ak_battle_mission_clear] DANMAKU(Top) "过啦！！牛逼啊啊啊"
   +@283.600s [ak_battle_mission_clear] DANMAKU(Bottom) "已成艺术，太强了"
"""
        acts = parse_dmc_dry_run_stdout(sample)
        self.assertEqual(len(acts), 3)
        self.assertEqual(acts[1]["mode"], "top")
        b_items = [DanmakuItem(t_sec=a["fire_at"] - 250.0, text=a["text"], mode=a["mode"]) for a in acts]
        c_items = make_random_control_items(b_items, clip_duration_s=45.0, seed=42)
        # C 版必须保持完全相同的文本集合与数量，但时间戳处于合法片段内
        self.assertEqual(sorted(x.text for x in b_items), sorted(x.text for x in c_items))
        for x in c_items:
            self.assertGreaterEqual(x.t_sec, 1.5)
            self.assertLessEqual(x.t_sec, 41.0)

    def test_pair_assignment_balanced_and_opaque(self) -> None:
        segs = [
            {
                "seg_id": f"S{i}",
                "group": "story_fixed" if i < 6 else "formulaic_battle",
                "label": f"seg {i}",
                "source_bvid": "BV1TEST",
                "start_s": 10.0,
                "end_s": 55.0,
                "alt_version": "B",
                "counts": {"A": 20, "B": 25},
            }
            for i in range(12)
        ]
        blind, key = build_pair_assignments(segs, seed=123)
        self.assertEqual(len(blind), 12)
        a_left = sum(1 for k in key if k["left_version"] == "A")
        self.assertEqual(a_left, 6)
        # 匿名清单不含真实标签字段
        for bp in blind:
            self.assertNotIn("left_version", bp)
            self.assertNotIn("source_bvid", bp)
            self.assertRegex(bp["left_file"], r"^clip_[0-9a-f]{8}\.mp4$")

    def test_gemini_aggregation_with_order_swap(self) -> None:
        answer_key = {
            "pairs": [
                {
                    "pair_id": "P01",
                    "group": "story_fixed",
                    "label": "S1",
                    "source_bvid": "BV1X",
                    "clip_range_s": [10, 55],
                    "left_clip_id": "cL",
                    "left_version": "A",
                    "right_clip_id": "cR",
                    "right_version": "B",
                },
                {
                    "pair_id": "P02",
                    "group": "formulaic_control_c",
                    "label": "C1",
                    "source_bvid": "BV1Y",
                    "clip_range_s": [100, 150],
                    "left_clip_id": "cL2",
                    "left_version": "C",
                    "right_clip_id": "cR2",
                    "right_version": "A",
                },
            ]
        }
        trials = [
            # P01 正序 (A, B) 选 video_1 -> 正确
            {
                "pair_id": "P01", "trial_index": 1, "ok": True,
                "video_1_clip_id": "cL", "video_2_clip_id": "cR",
                "result": {
                    "which_is_real": "video_1", "confidence": 2,
                    "video_1_timing_score": 4, "video_1_content_score": 4,
                    "video_2_timing_score": 4, "video_2_content_score": 5,
                    "video_1_awkward_examples": [], "video_2_awkward_examples": [],
                },
            },
            # P01 反序 (B, A) 选 video_1 -> 选了 B（误判，50% 理想）
            {
                "pair_id": "P01", "trial_index": 2, "ok": True,
                "video_1_clip_id": "cR", "video_2_clip_id": "cL",
                "result": {
                    "which_is_real": "video_1", "confidence": 2,
                    "video_1_timing_score": 5, "video_1_content_score": 4,
                    "video_2_timing_score": 4, "video_2_content_score": 4,
                    "video_1_awkward_examples": [], "video_2_awkward_examples": [],
                },
            },
            # P02 正序 (C, A) 选 video_2 -> 正确识破 C
            {
                "pair_id": "P02", "trial_index": 1, "ok": True,
                "video_1_clip_id": "cL2", "video_2_clip_id": "cR2",
                "result": {
                    "which_is_real": "video_2", "confidence": 5,
                    "video_1_timing_score": 1, "video_1_content_score": 2,
                    "video_2_timing_score": 5, "video_2_content_score": 5,
                    "video_1_awkward_examples": [{"time_s": "8s", "text": "过啦！！", "reason": "刚开局就喊通关"}],
                    "video_2_awkward_examples": [],
                },
            },
        ]
        agg = aggregate_blindtest_results(trials, answer_key)
        self.assertAlmostEqual(agg["group_summary"]["story_fixed"]["identification_accuracy"], 0.5)
        self.assertAlmostEqual(agg["group_summary"]["story_fixed"]["scores_by_version"]["B"]["timing_avg"], 4.5)
        self.assertAlmostEqual(agg["group_summary"]["formulaic_control_c"]["identification_accuracy"], 1.0)
        self.assertEqual(len(agg["awkward_examples_by_version"]["C"]), 1)

    def test_html_hides_answers_before_submit(self) -> None:
        manifest = {
            "pairs": [
                {
                    "pair_id": "P01",
                    "duration_s": 45.0,
                    "left_clip_id": "clip_1111aaaa",
                    "left_file": "clip_1111aaaa.mp4",
                    "right_clip_id": "clip_2222bbbb",
                    "right_file": "clip_2222bbbb.mp4",
                }
            ]
        }
        key = {
            "pairs": [
                {
                    "pair_id": "P01",
                    "group": "story_fixed",
                    "label": "SECRET_LABEL_XYZ",
                    "source_bvid": "BV1SECRET999",
                    "clip_range_s": [10, 55],
                    "left_clip_id": "clip_1111aaaa",
                    "left_version": "A",
                    "left_dm_count": 10,
                    "right_clip_id": "clip_2222bbbb",
                    "right_version": "B",
                    "right_dm_count": 20,
                }
            ]
        }
        html = build_blindtest_html(manifest, key)
        # 明文 DOM/JS 中不得直接暴露真实 BV 号或明文标签（答案经 Base64 封存，提交后才解码）
        self.assertNotIn("BV1SECRET999", html)
        self.assertNotIn("SECRET_LABEL_XYZ", html)
        self.assertIn("clip_1111aaaa.mp4", html)
        self.assertIn("SEALED_B64", html)

    def test_select_danmaku_items_by_heat_deduplicates_and_filters(self) -> None:
        items = [
            DanmakuItem(t_sec=5.0, text="是一直都小", weight=5, merged_count=1),
            DanmakuItem(t_sec=10.0, text="hughhhhhhh", weight=10, merged_count=1),
            DanmakuItem(t_sec=12.0, text="桂棹（zhao）兮兰桨", weight=11, merged_count=2),
            DanmakuItem(t_sec=15.0, text="会赢的（并不）", weight=11, merged_count=2),
            DanmakuItem(t_sec=16.5, text="会赢的", weight=10, merged_count=1),
            DanmakuItem(t_sec=25.0, text="阿米娅太可爱了！", weight=11, merged_count=1),
            DanmakuItem(t_sec=38.0, text="大小特告别直接泪目", weight=11, merged_count=2),
        ]
        chosen = select_danmaku_items_by_heat(items, target_count=3)
        texts = [x.text for x in chosen]
        self.assertEqual(len(texts), 3)
        self.assertIn("阿米娅太可爱了！", texts)
        self.assertIn("大小特告别直接泪目", texts)
        self.assertNotIn("是一直都小", texts)
        self.assertNotIn("hughhhhhhh", texts)
        self.assertNotIn("桂棹（zhao）兮兰桨", texts)

    def test_html_multi_round_preserves_original_and_hides_answers(self) -> None:
        r1_m = {
            "pairs": [
                {
                    "pair_id": "P01", "duration_s": 45.0,
                    "left_clip_id": "clip_1111aaaa", "left_file": "clip_1111aaaa.mp4",
                    "right_clip_id": "clip_2222bbbb", "right_file": "clip_2222bbbb.mp4",
                }
            ]
        }
        r1_k = {
            "pairs": [
                {
                    "pair_id": "P01", "group": "formulaic_battle", "label": "OLD_SECRET",
                    "source_bvid": "BV1OLDSECRET", "clip_range_s": [10, 55],
                    "left_clip_id": "clip_1111aaaa", "left_version": "A", "left_dm_count": 40,
                    "right_clip_id": "clip_2222bbbb", "right_version": "B", "right_dm_count": 5,
                }
            ]
        }
        r2_m = {
            "pairs": [
                {
                    "pair_id": "W01", "duration_s": 45.0,
                    "left_clip_id": "clip_3333cccc", "left_file": "clip_3333cccc.mp4",
                    "right_clip_id": "clip_1111aaaa", "right_file": "clip_1111aaaa.mp4",
                }
            ]
        }
        r2_k = {
            "pairs": [
                {
                    "pair_id": "W01", "w7a_ref_pair_id": "P01", "group": "w10_formulaic_battle",
                    "label": "NEW_SECRET", "source_bvid": "BV1NEWSECRET", "clip_range_s": [10, 55],
                    "left_clip_id": "clip_3333cccc", "left_version": "B", "left_dm_count": 38,
                    "right_clip_id": "clip_1111aaaa", "right_version": "A", "right_dm_count": 40,
                }
            ]
        }
        html = build_blindtest_html(
            r1_m,
            r1_k,
            rounds=[
                {"id": "w7a", "label": "第一轮 · W7a 改前", "manifest": r1_m, "answer_key": r1_k},
                {"id": "w10", "label": "第二轮 · W10 改后", "manifest": r2_m, "answer_key": r2_k},
            ],
        )
        self.assertIn("clip_1111aaaa.mp4", html)
        self.assertIn("clip_2222bbbb.mp4", html)
        self.assertIn("clip_3333cccc.mp4", html)
        self.assertIn("第一轮 · W7a 改前", html)
        self.assertIn("第二轮 · W10 改后", html)
        self.assertNotIn("BV1OLDSECRET", html)
        self.assertNotIn("BV1NEWSECRET", html)
        self.assertNotIn("OLD_SECRET", html)
        self.assertNotIn("NEW_SECRET", html)


if __name__ == "__main__":
    unittest.main()
