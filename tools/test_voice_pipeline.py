#!/usr/bin/env python3
"""tools/voice_pipeline.py 离线纯数值单元测试（不依赖 GPU / 大模型权重）。"""
from __future__ import annotations

import math
import sys
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import voice_pipeline as vp  # noqa: E402


class VoicePipelineTest(unittest.TestCase):
    def test_char_similarity_and_sensevoice_tag_stripping(self):
        ref = "没有！大家对我都很好，功课也很顺利。"
        asr = "<|zh|><|NEUTRAL|><|Speech|>没有大家对我都很好功课也很顺利"
        self.assertEqual(vp.char_similarity(ref, asr), 1.0)
        self.assertLess(vp.char_similarity(ref, "完全不相干的一句话"), 0.25)

    def test_min_energy_cut_finds_silence_valley_between_sentences(self):
        sr = 16000
        t = np.arange(sr * 2, dtype=np.float32) / sr
        sig = 0.5 * np.sin(2.0 * math.pi * 300.0 * t)
        # Carve a 120ms quiet breath valley centered around 1080ms
        sig[int(1.02 * sr) : int(1.14 * sr)] *= 0.01
        cut_ms = vp.find_min_energy_cut_ms(sig, sr, center_ms=1000, search_half_ms=300)
        self.assertGreaterEqual(cut_ms, 1000)
        self.assertLessEqual(cut_ms, 1160)

    def test_tighten_speech_bounds_and_silent_rejection(self):
        sr = 16000
        buf = np.zeros(sr * 5, dtype=np.float32)
        # Put speech tone at [1200ms, 2400ms]
        s0, s1 = int(1.2 * sr), int(2.4 * sr)
        tt = np.arange(s1 - s0, dtype=np.float32) / sr
        buf[s0:s1] = 0.35 * np.sin(2.0 * math.pi * 440.0 * tt)

        res = vp.tighten_speech_bounds(
            buf,
            sr,
            win_start_ms=800,
            win_end_ms=3200,
            vad_segments=[(1180, 2420)],
            lead_pad_ms=50,
            tail_pad_ms=80,
        )
        self.assertIsNotNone(res)
        cs, ce, method = res  # type: ignore[misc]
        self.assertEqual(method, "vad+rms")
        self.assertGreaterEqual(cs, 1100)
        self.assertLessEqual(cs, 1210)
        self.assertGreaterEqual(ce, 2430)
        self.assertLessEqual(ce, 2550)

        # Silent window [3500ms, 4800ms] must return None
        silent = vp.tighten_speech_bounds(
            buf, sr, win_start_ms=3500, win_end_ms=4800, vad_segments=[(1180, 2420)]
        )
        self.assertIsNone(silent)

    def test_normalize_and_fade_smooths_edges(self):
        sr = 16000
        raw = np.full(sr // 2, 0.2, dtype=np.float32)
        proc = vp.normalize_and_fade(raw, sr, fade_in_ms=15.0, fade_out_ms=25.0)
        self.assertAlmostEqual(float(proc[0]), 0.0, places=4)
        self.assertAlmostEqual(float(proc[-1]), 0.0, places=4)
        self.assertLessEqual(float(np.max(np.abs(proc))), 10.0 ** (-1.0 / 20.0) + 1e-4)


if __name__ == "__main__":
    unittest.main()
