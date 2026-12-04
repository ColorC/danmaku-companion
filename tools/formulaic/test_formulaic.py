#!/usr/bin/env python3
"""Unit tests for tools/formulaic offline pipeline modules."""
from __future__ import annotations

import unittest

from tools.formulaic.battle_ocr import HudStateTracker, assign_ocr_to_rois, enrich_hud_events, GAME_ROIS
from tools.formulaic.eval_holdout import score_triggers_against_peaks
from tools.formulaic.peaks import (
    cluster_danmaku_texts,
    detect_peaks,
    is_meta_noise,
    is_pool_eligible,
    normalize_danmaku,
)


class FormulaicPeaksTests(unittest.TestCase):
    def test_normalize_and_meta_filter(self):
        self.assertEqual(normalize_danmaku("哈哈哈哈哈！！"), "哈哈!")
        self.assertEqual(normalize_danmaku("66666666"), "666")
        self.assertEqual(normalize_danmaku("？？？？"), "?")
        self.assertTrue(is_meta_noise("求BGM是什么歌"))
        self.assertTrue(is_meta_noise("一键三连支持一下"))
        self.assertTrue(is_meta_noise("杨颜怎么又暂停了", owner_name="杨颜同学"))
        self.assertFalse(is_meta_noise("卧槽这一刀直接秒了"))
        self.assertFalse(is_pool_eligible("感谢大佬辛苦了"))
        self.assertTrue(is_pool_eligible("漏了漏了放生流"))

    def test_detect_peaks_and_cluster_memes(self):
        # 构造 120s 时间线：基线每秒 1 条，在 t=45s 处制造“漏怪/寄了”爆点，t=95s 制造“过啦”爆点
        items = []
        for s in range(120):
            items.append({"progress_ms": s * 1000 + 200, "content": f"正常看戏{s}"})
        for i in range(18):
            items.append({
                "progress_ms": (44 + (i % 4)) * 1000 + i * 30,
                "content": ["漏怪了！", "进蓝门了哈哈", "放生流", "寄了寄了", "一键三连"][i % 5],
            })
        for i in range(16):
            items.append({
                "progress_ms": (94 + (i % 4)) * 1000 + i * 30,
                "content": ["过啦！！", "稳了稳了", "通关撒花", "666666"][i % 4],
            })

        res = detect_peaks(items, duration_s=120, window_s=6, min_distance_s=12, min_z=1.5, min_count=10)
        self.assertEqual(res["peak_count"], 2)
        p1, p2 = res["peaks"][0], res["peaks"][1]
        self.assertLessEqual(abs(p1["t_peak_s"] - 45.0), 3.0)
        self.assertLessEqual(abs(p2["t_peak_s"] - 95.0), 3.0)

        p1_labels = [c["label"] for c in p1["clusters"]]
        self.assertTrue(any("漏怪" in lb or "翻车" in lb for lb in p1_labels))
        # 确保三连元信息被过滤
        for c in p1["clusters"]:
            for sample in c["samples"]:
                self.assertNotIn("三连", sample)

    def test_cluster_dynamic_specific_meme(self):
        clusters = cluster_danmaku_texts(
            ["缪缪天下第一", "缪缪天下第一！", "缪缪太强了", "真银斩开起来", "火山蒸发"],
            owner_name="黑蓑影卫",
        )
        labels = [c.label for c in clusters]
        self.assertTrue(any("核爆" in lb for lb in labels))
        self.assertTrue(any("缪缪" in lb for lb in labels))


class BattleOcrHudTests(unittest.TestCase):
    def test_arknights_hud_tracker_and_glitch_rejection(self):
        tracker = HudStateTracker("arknights")
        # 正常初始帧
        f1 = tracker.extract_hud_fields({
            "top_hud": ["10/45", "3"],
            "bottom_right": ["可部署单位：8", "24"],
        })
        self.assertEqual(f1["enemy_defeated"], 10)
        self.assertEqual(f1["enemy_total"], 45)
        self.assertEqual(f1["life_points"], 3)
        self.assertEqual(f1["deploy_limit"], 8)
        self.assertEqual(f1["dp_cost"], 24)

        # 单帧 OCR 异常跳变（life_points 错读成 39，击杀数倒退成 1）应被过滤
        f2 = tracker.extract_hud_fields({
            "top_hud": ["1/45", "39"],
            "bottom_right": ["26"],
        })
        self.assertNotIn("life_points", f2)
        self.assertNotIn("enemy_defeated", f2)
        self.assertEqual(f2["dp_cost"], 26)

        # 正常漏怪掉 1 血且击杀前进，且识别国服“剩余可放置角色”与再部署倒计时个数
        f3 = tracker.extract_hud_fields({
            "top_hud": ["16/45", "2"],
            "bottom_right": ["剩余可放置角色：6", "59.2"],
            "bottom_bar": ["30.3", "18.7"],
        })
        self.assertEqual(f3["enemy_defeated"], 16)
        self.assertEqual(f3["life_points"], 2)
        self.assertEqual(f3["deploy_limit"], 6)
        self.assertEqual(f3["redeploy_cd_count"], 3)

    def test_hsr_damage_meter_and_enrich_hud_events(self):
        raw_events = [
            {
                "source": "capture_ocr",
                "game": "starrail",
                "kind": "ocr_hit",
                "fields": {"roi_name": "right_panel", "text": "伤害 167945.9万 1128.5万", "lines": ["伤害", "167945.9万", "1128.5万"]},
                "t": 12.0,
            }
        ]
        enriched = enrich_hud_events(raw_events, "starrail")
        hud = [e for e in enriched if e["kind"] == "ocr_hud"]
        self.assertEqual(len(hud), 1)
        self.assertAlmostEqual(hud[0]["fields"]["max_damage_wan"], 167945.9)

    def test_assign_ocr_to_rois(self):
        # 模拟 1000x500 帧上的两个 OCR 检测框：顶部中心与中部横幅
        fake_ocr = [
            ([[450, 10], [540, 10], [540, 40], [450, 40]], "22/45", 0.95),
            ([[400, 220], [600, 220], [600, 270], [400, 270]], "行动完成", 0.98),
        ]
        by_roi = assign_ocr_to_rois(fake_ocr, GAME_ROIS["arknights"], 1000, 500)
        self.assertIn("top_hud", by_roi)
        self.assertEqual(by_roi["top_hud"][0], ["22/45"])
        self.assertIn("center_banner", by_roi)
        self.assertEqual(by_roi["center_banner"][0], ["行动完成"])


class HoldoutScoringTests(unittest.TestCase):
    def test_score_triggers_against_peaks(self):
        peaks_data = {
            "bvid": "BV1TEST",
            "title": "Test",
            "peaks": [
                {"peak_id": "P01", "t_peak_s": 50.0, "danmaku_count": 30, "clusters": [{"label": "漏怪", "samples": ["漏了"]}]},
                {"peak_id": "P02", "t_peak_s": 120.0, "danmaku_count": 40, "clusters": [{"label": "通关", "samples": ["过啦"]}]},
            ],
        }
        triggers = [
            # 领先 3 秒触发 P01（符合观众打字延迟）
            {"t_trigger": 47.0, "fire_at": 47.0, "event": "arknights/ocr_hud", "rule_id": "ak_leak", "sample_text": "漏了！"},
            # 误报：在无爆点的 t=80s 触发
            {"t_trigger": 80.0, "fire_at": 80.0, "event": "arknights/roi_change", "rule_id": "ak_flash", "sample_text": "好闪"},
        ]
        report = score_triggers_against_peaks(triggers, peaks_data, tol_before_s=10.0, tol_after_s=5.0)
        self.assertEqual(report["matched_peaks_count"], 1)
        self.assertAlmostEqual(report["peak_recall"], 0.5)
        self.assertAlmostEqual(report["trigger_precision"], 0.5)
        self.assertAlmostEqual(report["false_positive_rate"], 0.5)
        self.assertAlmostEqual(report["timing_offset_s"]["median_signed"], 3.0)


class EntityAwarenessTests(unittest.TestCase):
    def test_entity_matcher_operator_panel_and_stage_code(self):
        from tools.formulaic.entity_catalog import EntityMatcher

        catalog = {
            "operators": {
                "麦哲伦": {"aliases": ["麦哲伦", "小企鹅", "麦麦"]},
                "伊内丝": {"aliases": ["伊内丝"]},
                "山": {"aliases": ["山", "山哥"]},
            },
            "skill_to_operator": {
                "高效制冷模块": "麦哲伦",
                "阴影哨兵": "伊内丝",
            },
            "stages": {
                "H15-4": {"aliases": ["H15-4"]},
                "JT8-3": {"aliases": ["JT8-3"]},
                "1-7": {"aliases": ["1-7"]},
                "CC-荒废工厂": {"aliases": ["荒废工厂", "利刃行动"]},
            },
        }
        m = EntityMatcher(catalog)
        self.assertEqual(m.match_operator_panel(["麦哲伦", "LV 90", "攻击 291"]), "麦哲伦")
        self.assertEqual(m.match_operator_panel(["山", "LV 90", "阻挡 2"]), "山")
        # 1-edit OCR typo tolerance on >=3 char names
        self.assertEqual(m.match_operator_panel(["麦哲论", "攻击 291", "防御 0"]), "麦哲伦")
        # Skill reverse lookup when operator name is missing
        self.assertEqual(m.match_operator_panel(["高效制冷模块", "手动触发"]), "麦哲伦")
        # Rejects non-panel chatter
        self.assertIsNone(m.match_operator_panel(["山", "风景不错"]))

        # Stage code matching + noise filtering
        self.assertEqual(m.match_stage_code(["JT8-3", "PAUSE"], "center_banner"), "JT8-3")
        self.assertEqual(m.match_stage_code(["荒废工厂 危机等级30"], "top_left"), "CC-荒废工厂")
        self.assertIsNone(m.match_stage_code(["1-7"], "top_hud"))
        self.assertEqual(m.match_stage_code(["1-7", "开始行动"], "center_banner"), "1-7")
        self.assertIsNone(m.match_stage_code(["JT8-3"], "bottom_bar"))

        # Integration with HudStateTracker
        tracker = HudStateTracker("arknights", entity_matcher=m)
        f = tracker.extract_hud_fields({
            "operator_panel": ["麦哲伦", "LV 90", "攻击 291", "高效制冷模块"],
            "center_banner": ["JT8-3", "PAUSE"],
        })
        self.assertEqual(f.get("selected_operator"), "麦哲伦")
        self.assertEqual(f.get("stage_code"), "JT8-3")

    def test_entity_pool_extraction_strict_verbatim_and_min_threshold(self):
        from tools.formulaic.build_entity_pools import extract_entity_pools

        catalog = {
            "game": "arknights",
            "operators": {
                "麦哲伦": {"aliases": ["麦哲伦", "麦麦", "小企鹅"]},
                "伊内丝": {"aliases": ["伊内丝"]},
                "石英": {"aliases": ["石英"]},
            },
            "stages": {"JT8-3": {"aliases": ["JT8-3"]}},
        }
        corpus = [
            {"bvid": "BV1TEST00001", "text": "她是麦麦！"},
            {"bvid": "BV1TEST00001", "text": "她是小企鹅！"},
            {"bvid": "BV1TEST00001", "text": "麦哲伦总是在奇妙的时刻发挥奇妙的作用"},
            # Cross-operator line must be excluded from single-operator pool
            {"bvid": "BV1TEST00001", "text": "麦哲伦配伊内丝无敌"},
            # Insufficient corpus operator (< 3 lines) must be skipped
            {"bvid": "BV1TEST00001", "text": "石英上场了"},
            # Meta noise must be dropped
            {"bvid": "BV1TEST00001", "text": "一键三连支持麦哲伦"},
        ]
        res = extract_entity_pools(catalog, corpus, min_pool_size=3, use_gemini_filter=False)
        op_pools = res["pools"]["operator"]
        self.assertIn("麦哲伦", op_pools)
        self.assertEqual(len(op_pools["麦哲伦"]), 3)
        self.assertNotIn("石英", op_pools)
        self.assertNotIn("伊内丝", op_pools)
        for entry in op_pools["麦哲伦"]:
            self.assertNotIn("伊内丝", entry["text"])
            self.assertNotIn("三连", entry["text"])

    def test_compute_frame_darkness(self):
        import numpy as np
        from tools.formulaic.battle_ocr import compute_frame_darkness

        black = np.zeros((100, 100, 3), dtype=np.uint8)
        bright = np.full((100, 100, 3), 180, dtype=np.uint8)
        l_b, r_b = compute_frame_darkness(black)
        l_w, r_w = compute_frame_darkness(bright)
        self.assertLessEqual(l_b, 1.0)
        self.assertGreaterEqual(r_b, 0.99)
        self.assertGreaterEqual(l_w, 170.0)
        self.assertLessEqual(r_w, 0.01)

    def test_w13_load_gamedata_filters_chinese_faction_stage_codes(self):
        import json
        import tempfile
        from pathlib import Path
        from tools.formulaic.entity_catalog import is_valid_stage_code, load_arknights_gamedata

        self.assertTrue(is_valid_stage_code("JT8-3"))
        self.assertTrue(is_valid_stage_code("4-10"))
        self.assertTrue(is_valid_stage_code("CC-荒废工厂"))
        self.assertFalse(is_valid_stage_code("乌萨斯"))
        self.assertFalse(is_valid_stage_code("维多利亚"))
        self.assertFalse(is_valid_stage_code("新手模式"))
        self.assertFalse(is_valid_stage_code("???"))

        with tempfile.TemporaryDirectory() as td:
            gd = Path(td)
            (gd / "character_table.json").write_text("{}", encoding="utf-8")
            (gd / "skill_table.json").write_text("{}", encoding="utf-8")
            (gd / "stage_table.json").write_text(
                json.dumps(
                    {
                        "stages": {
                            "main_04-10": {"code": "4-10", "name": "灯火将熄", "stageType": "MAIN"},
                            "main_08-17": {"code": "JT8-3", "name": "昂首，足践烈焰", "stageType": "MAIN"},
                            "camp_01": {"code": "乌萨斯", "name": "切尔诺伯格", "stageType": "CAMPAIGN"},
                            "camp_r_09": {"code": "维多利亚", "name": "小丘郡郊野", "stageType": "CAMPAIGN"},
                            "act1vautochess_m01": {"code": "新手模式", "name": "AC-TR-1", "stageType": "ACTIVITY"},
                            "guide_01": {"code": "???", "name": None, "stageType": "GUIDE"},
                        }
                    },
                    ensure_ascii=False,
                ),
                encoding="utf-8",
            )
            _, _, stages = load_arknights_gamedata(gd)
            self.assertIn("4-10", stages)
            self.assertIn("JT8-3", stages)
            self.assertIn("CC-荒废工厂", stages)
            for bad in ("乌萨斯", "维多利亚", "新手模式", "???"):
                self.assertNotIn(bad, stages)

    def test_w13_entity_matcher_rejects_factions_and_restricts_numeric_stage_codes(self):
        from tools.formulaic.entity_catalog import EntityMatcher

        noisy_catalog = {
            "operators": {"齐尔查克": {"aliases": ["齐尔查克"]}},
            "skill_to_operator": {},
            "stages": {
                "JT8-3": {"aliases": ["JT8-3"]},
                "4-10": {"aliases": ["4-10"]},
                "1-7": {"aliases": ["1-7"]},
                "乌萨斯": {"aliases": ["乌萨斯", "切尔诺伯格"]},
                "维多利亚": {"aliases": ["维多利亚", "小丘郡郊野"]},
                "CC-荒废工厂": {"aliases": ["CC-荒废工厂", "荒废工厂", "利刃行动"]},
            },
        }
        m = EntityMatcher(noisy_catalog)

        # Negative: pure Chinese faction entries stripped at load time
        self.assertIsNone(m.match_stage_code(["无数次死去也不曾自乌萨斯土地"], "center_banner"))
        self.assertIsNone(m.match_stage_code(["OPERATION 维多利亚 浸血焦土"], "center_banner"))
        # Positive: "切尔诺伯格 荒废工厂" resolves directly to CC-荒废工厂 instead of 乌萨斯
        self.assertEqual(m.match_stage_code(["OPERATION 切尔诺伯格 荒废工厂"], "center_banner"), "CC-荒废工厂")

        # Positive: pure numeric-hyphen codes accepted on opening banner & stage-select screens
        self.assertEqual(m.match_stage_code(["OPERATION", "4-10", "灯火将熄"], "center_banner"), "4-10")
        self.assertEqual(
            m.match_stage_code(["推荐平均等级LV.50", "4-10", "敌方情报", "报酬"], "center_banner"),
            "4-10",
        )
        self.assertEqual(m.match_stage_code(["OPERATION", "1-7", "暴君"], "center_banner"), "1-7")

        # Negative: Chilchuck skill text + PAUSE (BV1kjAUeTELS t=17) must NOT match 4-10
        self.assertIsNone(
            m.match_stage_code(
                [
                    "拖回中心区域取消",
                    "特性",
                    "生命",
                    "天赋",
                    "792/792",
                    "PAUSE",
                    "---暂停中----",
                    "自动触发3秒",
                    "停止攻击，技能结束后随机获得4-10点部署费用",
                ],
                "center_banner",
            )
        )
        self.assertIsNone(m.match_stage_code(["4-10", "PAUSE"], "center_banner"))
        # Negative: settlement top_left or settlement banner or in-battle frame must NOT match 4-10
        self.assertIsNone(m.match_stage_code(["OPERATION 4-10"], "top_left"))
        self.assertIsNone(m.match_stage_code(["OPERATION 4-10", "行动结束", "MISSIONRESULTS"], "center_banner"))
        self.assertIsNone(m.match_stage_code(["OPERATION", "4-10"], "center_banner", in_battle=True))

        # Integration with HudStateTracker: in-battle frame suppresses numeric stage code; opening frame accepts it
        tracker = HudStateTracker("arknights", entity_matcher=m)
        f_battle = tracker.extract_hud_fields({
            "top_hud": ["10/45", "3"],
            "center_banner": ["PAUSE", "4-10", "停止攻击，技能结束后随机获得4-10点部署费用"],
        })
        self.assertNotIn("stage_code", f_battle)
        f_open = tracker.extract_hud_fields({
            "center_banner": ["OPERATION", "4-10", "灯火将熄"],
        })
        self.assertEqual(f_open.get("stage_code"), "4-10")


if __name__ == "__main__":
    unittest.main()
