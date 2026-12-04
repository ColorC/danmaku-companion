#!/usr/bin/env python3
"""tools/video_ocr.py 离线单元测试（无需 ffmpeg/ONNX）。"""
from __future__ import annotations

import unittest

import numpy as np

from video_ocr import PRESETS, bright_signature, split_speaker_and_text


class VideoOcrTest(unittest.TestCase):
    def test_bright_signature_no_int16_overflow_on_white_text(self):
        # 暗背景 + 纯白对白文字块
        img = np.full((64, 128, 3), 20, dtype=np.uint8)
        img[20:40, 40:100, :] = 255
        sig = bright_signature(img)
        self.assertGreater(int(sig.max()), 140)
        self.assertGreater(float(sig.mean()), 10.0)
        # 暗背景区域应全为 0
        self.assertEqual(int(sig[0, 0]), 0)

    def test_split_speaker_and_text_arknights_geometry(self):
        # 模拟 1920x1080 裁剪 ROI (x=96, y=864, w=1728, h=210)
        ocr_res = [
            ([[260, 40], [410, 40], [410, 80], [260, 80]], "特蕾西娅", 0.99),
            ([[470, 42], [1400, 42], [1400, 82], [470, 82]], "阿米娅，今天功课做得怎么样？", 0.98),
            ([[470, 96], [900, 96], [900, 136], [470, 136]], "凯尔希医生有没有夸你？", 0.97),
        ]
        spk, txt, conf = split_speaker_and_text(
            ocr_res,
            full_w=1920,
            crop_x=96,
            crop_h=210,
            speaker_max_x=0.285,
            speaker_max_rel_y=0.62,
            min_conf=0.40,
        )
        self.assertEqual(spk, "特蕾西娅")
        self.assertEqual(txt, "阿米娅，今天功课做得怎么样？凯尔希医生有没有夸你？")
        self.assertAlmostEqual(conf, 0.98, places=2)

    def test_split_narration_spanning_left_not_misclassified_as_speaker(self):
        ocr_res = [
            ([[180, 50], [1200, 50], [1200, 90], [180, 90]], "特蕾西娅俯下身去，轻轻抱了抱阿米娅。", 0.995),
        ]
        spk, txt, _ = split_speaker_and_text(
            ocr_res,
            full_w=1920,
            crop_x=96,
            crop_h=210,
            speaker_max_x=0.285,
            speaker_max_rel_y=0.62,
            min_conf=0.40,
        )
        self.assertEqual(spk, "")
        self.assertEqual(txt, "特蕾西娅俯下身去，轻轻抱了抱阿米娅。")

    def test_all_five_game_presets_registered(self):
        for g in ("arknights", "starrail", "zzz", "endfield", "limbus"):
            self.assertIn(g, PRESETS)

    def test_split_speaker_and_text_top_line_layout_endfield_and_starrail(self):
        # 模拟终末地/崩铁居中顶行说话人 + 底部对白（crop_h=205）
        ocr_res = [
            ([[610, 28], [720, 28], [720, 62], [610, 62]], "苏白易", 0.998),
            ([[360, 108], [980, 108], [980, 146], [360, 146]], "管理员，你来啦。嗯……货物没问题，这次也麻烦你啦。", 0.992),
        ]
        p = PRESETS["endfield"]
        spk, txt, conf = split_speaker_and_text(
            ocr_res,
            full_w=1920,
            crop_x=268,
            crop_h=205,
            speaker_max_x=p.speaker_max_x,
            speaker_max_rel_y=p.speaker_max_rel_y,
            min_conf=0.40,
            speaker_layout=p.speaker_layout,
        )
        self.assertEqual(spk, "苏白易")
        self.assertEqual(txt, "管理员，你来啦。嗯……货物没问题，这次也麻烦你啦。")
        self.assertGreater(conf, 0.99)

    def test_top_line_single_row_narration_never_becomes_speaker(self):
        ocr_res = [
            ([[420, 42], [900, 42], [900, 76], [420, 76]], "一段时间后，后门", 0.97),
        ]
        p = PRESETS["starrail"]
        spk, txt, _ = split_speaker_and_text(
            ocr_res,
            full_w=1920,
            crop_x=230,
            crop_h=226,
            speaker_max_x=p.speaker_max_x,
            speaker_max_rel_y=p.speaker_max_rel_y,
            min_conf=0.40,
            speaker_layout=p.speaker_layout,
        )
        self.assertEqual(spk, "")
        self.assertEqual(txt, "一段时间后，后门")

    def test_split_speaker_and_text_limbus_left_nameplate(self):
        # 模拟边狱巴士 1920x1080 裁剪 ROI (x=38, y=821, w=1766, h=226)
        ocr_res = [
            ([[130, 50], [240, 50], [240, 96], [130, 96]], "但丁", 0.99),
            ([[340, 88], [980, 88], [980, 128], [340, 128]], "<好啊，那就把这帮混蛋全杀了……>", 0.98),
        ]
        p = PRESETS["limbus"]
        spk, txt, _ = split_speaker_and_text(
            ocr_res,
            full_w=1920,
            crop_x=38,
            crop_h=226,
            speaker_max_x=p.speaker_max_x,
            speaker_max_rel_y=p.speaker_max_rel_y,
            min_conf=0.40,
            speaker_layout=p.speaker_layout,
        )
        self.assertEqual(spk, "但丁")
        self.assertEqual(txt, "<好啊，那就把这帮混蛋全杀了……>")


if __name__ == "__main__":
    unittest.main()
