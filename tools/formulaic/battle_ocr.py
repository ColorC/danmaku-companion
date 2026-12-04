#!/usr/bin/env python3
"""战斗/肉鸽多 ROI 帧差 + 同源 RapidOCR → 运行时兼容事件流（JSONL）。

设计原则（严格对齐 W3 信号层能力）：
- 只产出运行时 WGC + PP-OCR / 区域帧差真的能拿到的字段：
  1. `roi_change`: 画面关键区域帧差（`roi_name`, `diff_ratio`, `diff_mad`）
  2. `ocr_hit`: 指定 ROI 内 OCR 识别到的文字与文本行（`roi_name`, `text`, `lines`, `conf`）
  3. `ocr_hud`: 仅从对应 HUD ROI 的 OCR 文本里用确定性正则解析出的可见数值
     （如方舟敌人数 `enemy_defeated`/`enemy_total`、目标生命 `life_points`、部署费 `dp_cost`、
     可部署数 `deploy_limit`、肉鸽源石锭/希望；崩铁货币战争金币/人口/回合；终末地失衡/技力提示）。
- 绝不注入任何运行时画面上看不到的隐藏字段。
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

import numpy as np


@dataclass(frozen=True)
class RoiDef:
    name: str
    x: float
    y: float
    w: float
    h: float

    def contains(self, nx: float, ny: float) -> bool:
        return (self.x <= nx <= self.x + self.w) and (self.y <= ny <= self.y + self.h)


GAME_ROIS: dict[str, list[RoiDef]] = {
    "arknights": [
        RoiDef("top_left", 0.00, 0.00, 0.30, 0.16),
        RoiDef("top_hud", 0.30, 0.00, 0.42, 0.14),
        RoiDef("top_right", 0.72, 0.00, 0.28, 0.16),
        RoiDef("operator_panel", 0.00, 0.22, 0.30, 0.52),
        RoiDef("center_banner", 0.14, 0.22, 0.72, 0.52),
        RoiDef("bottom_bar", 0.00, 0.74, 0.76, 0.26),
        RoiDef("bottom_right", 0.76, 0.66, 0.24, 0.34),
    ],
    "starrail": [
        RoiDef("top_bar", 0.00, 0.00, 1.00, 0.16),
        RoiDef("left_panel", 0.00, 0.16, 0.26, 0.64),
        RoiDef("center_banner", 0.18, 0.18, 0.64, 0.56),
        RoiDef("right_panel", 0.74, 0.16, 0.26, 0.58),
        RoiDef("bottom_shop", 0.00, 0.74, 1.00, 0.26),
    ],
    "endfield": [
        RoiDef("top_boss", 0.18, 0.00, 0.64, 0.18),
        RoiDef("top_left", 0.00, 0.00, 0.22, 0.22),
        RoiDef("center_action", 0.16, 0.20, 0.68, 0.54),
        RoiDef("right_squad", 0.76, 0.18, 0.24, 0.62),
        RoiDef("bottom_hud", 0.16, 0.74, 0.68, 0.26),
    ],
}

# 画面核心战区 ROI（用于计算 roi_change 剧烈变动信号）
BATTLEFIELD_ROI: dict[str, tuple[float, float, float, float]] = {
    "arknights": (0.08, 0.12, 0.84, 0.64),
    "starrail": (0.12, 0.14, 0.76, 0.62),
    "endfield": (0.10, 0.12, 0.80, 0.66),
}


def find_ffmpeg(explicit: str | None = None) -> str:
    if explicit:
        return explicit
    w = shutil.which("ffmpeg")
    if w:
        return w
    for cand in [
        r"C:\ffmpeg\bin\ffmpeg.exe",
    ]:
        if Path(cand).exists():
            return cand
    raise FileNotFoundError("ffmpeg not found; pass --ffmpeg explicitly")


def probe_video_duration(ffmpeg: str, video: Path) -> float:
    proc = subprocess.run(
        [ffmpeg, "-hide_banner", "-i", str(video)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    m = re.search(r"Duration:\s*(\d+):(\d+):(\d+(?:\.\d+)?)", proc.stderr)
    if not m:
        return 0.0
    return int(m.group(1)) * 3600 + int(m.group(2)) * 60 + float(m.group(3))


def compute_roi_diff(
    prev_rgb: np.ndarray,
    curr_rgb: np.ndarray,
    roi_norm: tuple[float, float, float, float],
    pixel_delta: int = 16,
) -> tuple[float, float]:
    """计算指定归一化区域的像素变动比例 (diff_ratio) 与平均绝对色差 (diff_mad)。"""
    h, w, _ = curr_rgb.shape
    x0 = max(0, int(w * roi_norm[0]))
    y0 = max(0, int(h * roi_norm[1]))
    x1 = min(w, int(w * (roi_norm[0] + roi_norm[2])))
    y1 = min(h, int(h * (roi_norm[1] + roi_norm[3])))
    # 降采样 2x 与 W3 dmc-capture 的 sample_stride=2 保持一致
    a = prev_rgb[y0:y1:2, x0:x1:2].astype(np.int16)
    b = curr_rgb[y0:y1:2, x0:x1:2].astype(np.int16)
    if a.size == 0:
        return 0.0, 0.0
    diff = np.abs(a - b)
    per_px = diff.mean(axis=2)
    diff_ratio = float((per_px >= pixel_delta).mean())
    diff_mad = float(diff.mean())
    return round(diff_ratio, 4), round(diff_mad, 2)


def compute_frame_darkness(curr_rgb: np.ndarray, dark_px_thresh: int = 18) -> tuple[float, float]:
    """计算全帧降采样平均亮度 (mean_luma) 与暗像素占比 (dark_ratio)，用于黑屏渐隐截断检测。"""
    sample = curr_rgb[::4, ::4].astype(np.float32)
    if sample.size == 0:
        return 255.0, 0.0
    luma = sample.mean(axis=2)
    mean_luma = float(luma.mean())
    dark_ratio = float((luma < dark_px_thresh).mean())
    return round(mean_luma, 2), round(dark_ratio, 4)


class HudStateTracker:
    """对 HUD OCR 解析出的数字与实体（选中干员/关卡号）做轻量级抗单帧误识滤波（纯因果，运行时可直接复用）。"""

    def __init__(self, game: str, entity_matcher=None):
        self.game = game
        self.entity_matcher = entity_matcher
        self.last_enemy_defeated: int | None = None
        self.last_enemy_total: int | None = None
        self.last_life: int | None = None
        self.pending_life: tuple[int, int] | None = None  # (val, consecutive_hits)
        self.last_dp: int | None = None
        self.last_deploy_limit: int | None = None
        self.last_coins: int | None = None
        self.last_hope: int | None = None
        self.last_redeploy_cd: int | None = None
        self.last_max_dmg_wan: float | None = None
        self.last_selected_operator: str | None = None
        self.last_stage_code: str | None = None

    def extract_hud_fields(self, roi_texts: dict[str, list[str]]) -> dict:
        if self.game == "arknights":
            return self._extract_arknights(roi_texts)
        if self.game == "starrail":
            return self._extract_starrail(roi_texts)
        if self.game == "endfield":
            return self._extract_endfield(roi_texts)
        return {}

    def _extract_arknights(self, roi_texts: dict[str, list[str]]) -> dict:
        fields: dict = {}
        top_lines = roi_texts.get("top_hud", [])
        top_joined = " ".join(top_lines)

        # 1. 敌人数：形如 "24/45" 或 "24 / 45"
        m_enemy = re.search(r"\b(\d{1,3})\s*/\s*(\d{1,3})\b", top_joined)
        if m_enemy:
            defeated = int(m_enemy.group(1))
            total = int(m_enemy.group(2))
            if 1 <= total <= 300 and 0 <= defeated <= total:
                # 同一局内击杀数不应大幅倒退；若 total 改变则视为切图重置
                if self.last_enemy_total is not None and total != self.last_enemy_total:
                    self.last_enemy_defeated = None
                    self.last_life = None
                    self.pending_life = None
                if self.last_enemy_defeated is None or defeated >= self.last_enemy_defeated:
                    if self.last_enemy_defeated is None or (defeated - self.last_enemy_defeated) <= 25:
                        self.last_enemy_defeated = defeated
                        self.last_enemy_total = total
                        fields["enemy_defeated"] = defeated
                        fields["enemy_total"] = total
                        fields["enemy_remaining"] = total - defeated
                        fields["enemy_progress"] = round(defeated / float(total), 4)

            # 2. 目标生命值：通常紧跟在 "X/Y" 后面的独立小整数（1..50）
            after_enemy = top_joined[m_enemy.end() :]
            m_life = re.search(r"\b(\d{1,2})\b", after_enemy)
            if m_life:
                cand_life = int(m_life.group(1))
                if 0 <= cand_life <= 50:
                    if self.last_life is None:
                        self.last_life = cand_life
                        fields["life_points"] = cand_life
                    elif cand_life == self.last_life:
                        self.pending_life = None
                    elif 0 <= (self.last_life - cand_life) <= 5:
                        # 掉血 1..5 立即确认（或在下降幅度较大时要求连续 2 帧，防 OCR 单帧把 3 错读成 1）
                        if (self.last_life - cand_life) <= 2:
                            self.last_life = cand_life
                            self.pending_life = None
                            fields["life_points"] = cand_life
                        else:
                            if self.pending_life and self.pending_life[0] == cand_life:
                                self.last_life = cand_life
                                self.pending_life = None
                                fields["life_points"] = cand_life
                            else:
                                self.pending_life = (cand_life, 1)
                    elif 0 < (cand_life - self.last_life) <= 15:
                        # 肉鸽护盾/回血或切图：连续 2 帧确认
                        if self.pending_life and self.pending_life[0] == cand_life:
                            self.last_life = cand_life
                            self.pending_life = None
                            fields["life_points"] = cand_life
                        else:
                            self.pending_life = (cand_life, 1)

        # 3. 底部右侧：可部署人数（国服实战文案为“剩余可放置角色：N”，亦兼容“可部署单位：N”）与费用（DP）
        br_joined = " ".join(roi_texts.get("bottom_right", []))
        m_dep = re.search(r"(?:剩余可放置角色|可部署(?:单位)?)[：:\s]*(\d{1,2})", br_joined)
        if m_dep:
            dep = int(m_dep.group(1))
            if 0 <= dep <= 20:
                if self.last_deploy_limit != dep:
                    self.last_deploy_limit = dep
                    fields["deploy_limit"] = dep

        # 3b. 底部编队栏再部署倒计时个数（形如 59.2 / 30.3 / 18.7，代表当前处于倒计时撤退/击倒态的干员数）
        cd_text = " ".join(roi_texts.get("bottom_bar", []) + roi_texts.get("bottom_right", []))
        cd_matches = [float(x) for x in re.findall(r"\b(\d{1,2}\.\d)\b", cd_text) if 1.0 <= float(x) <= 95.0]
        cd_cnt = len(cd_matches)
        if cd_cnt != self.last_redeploy_cd and (cd_cnt > 0 or self.last_redeploy_cd is not None):
            self.last_redeploy_cd = cd_cnt
            fields["redeploy_cd_count"] = cd_cnt

        # DP 费用通常在 bottom_right 作为 0..99 独立数字出现（排除刚解析过的 deploy_limit）
        for line in roi_texts.get("bottom_right", []):
            if re.fullmatch(r"\d{1,2}", line.strip()):
                dp = int(line.strip())
                if 0 <= dp <= 99 and dp != self.last_deploy_limit:
                    if self.last_dp is None or abs(dp - self.last_dp) <= 45:
                        self.last_dp = dp
                        fields["dp_cost"] = dp
                        break

        # 4. 集成战略顶栏：源石锭 / 希望（出现在非战斗选点/商店/整备界面）
        all_top = " ".join(
            roi_texts.get("top_left", []) + top_lines + roi_texts.get("top_right", [])
        )
        m_ingot = re.search(r"源石锭\s*[:：]?\s*(\d{1,4})", all_top)
        if m_ingot:
            coins = int(m_ingot.group(1))
            if 0 <= coins <= 9999 and coins != self.last_coins:
                self.last_coins = coins
                fields["ingots"] = coins
        m_hope = re.search(r"希望\s*[:：]?\s*(\d{1,3})", all_top)
        if m_hope:
            hope = int(m_hope.group(1))
            if 0 <= hope <= 200 and hope != self.last_hope:
                self.last_hope = hope
                fields["hope"] = hope

        # 5. 运行时实体感知：左侧干员详情面板 -> selected_operator；开局/暂停界面 -> stage_code
        if self.entity_matcher is not None:
            panel_lines = roi_texts.get("operator_panel") or []
            op_name = self.entity_matcher.match_operator_panel(panel_lines, require_anchor=True) if panel_lines else None
            if op_name is None and roi_texts.get("center_banner"):
                op_name = self.entity_matcher.match_operator_panel(roi_texts["center_banner"], require_anchor=True)
            if op_name:
                self.last_selected_operator = op_name
                fields["selected_operator"] = op_name

            in_battle_frame = m_enemy is not None
            for rname in ("top_left", "center_banner", "top_hud"):
                rlines = roi_texts.get(rname) or []
                if not rlines:
                    continue
                st_code = self.entity_matcher.match_stage_code(rlines, roi_name=rname, in_battle=in_battle_frame)
                if st_code:
                    if st_code != self.last_stage_code:
                        self.last_stage_code = st_code
                        fields["stage_code"] = st_code
                    break

        return fields

    def _extract_starrail(self, roi_texts: dict[str, list[str]]) -> dict:
        fields: dict = {}
        shop = " ".join(roi_texts.get("bottom_shop", []))
        top = " ".join(roi_texts.get("top_bar", []))

        # 货币战争：金币/刷新/人口/回合
        m_coin = re.search(r"(?:金币|货币)\s*[:：]?\s*(\d{1,4})", shop + " " + top)
        if m_coin:
            c = int(m_coin.group(1))
            if 0 <= c <= 9999 and c != self.last_coins:
                self.last_coins = c
                fields["coins"] = c
        m_round = re.search(r"(\d)\s*[-—]\s*(\d{1,2})", top)
        if m_round:
            fields["stage_round"] = f"{m_round.group(1)}-{m_round.group(2)}"

        # 货币战争右侧伤害统计栏（如 "167945.9万"、"30000000.0万"、"10亿"），统一折算为万
        right_txt = " ".join(roi_texts.get("right_panel", []))
        dmg_vals: list[float] = []
        for m in re.finditer(r"(\d+(?:\.\d+)?)\s*万", right_txt):
            dmg_vals.append(float(m.group(1)))
        for m in re.finditer(r"(\d+(?:\.\d+)?)\s*亿", right_txt):
            dmg_vals.append(float(m.group(1)) * 10000.0)
        if dmg_vals:
            peak_wan = round(max(dmg_vals), 1)
            if self.last_max_dmg_wan is None or peak_wan != self.last_max_dmg_wan:
                self.last_max_dmg_wan = peak_wan
                fields["max_damage_wan"] = peak_wan
        return fields

    def _extract_endfield(self, roi_texts: dict[str, list[str]]) -> dict:
        fields: dict = {}
        top_boss = " ".join(roi_texts.get("top_boss", []))
        m_lv = re.search(r"Lv\.?\s*(\d{1,3})", top_boss, re.IGNORECASE)
        if m_lv:
            fields["boss_level"] = int(m_lv.group(1))
        return fields


def assign_ocr_to_rois(
    ocr_result: list | None,
    rois: list[RoiDef],
    frame_w: int,
    frame_h: int,
    min_conf: float = 0.42,
) -> dict[str, tuple[list[str], float]]:
    """把整帧 RapidOCR 检测框按中心坐标分派到各命名 ROI。"""
    buckets: dict[str, list[tuple[float, float, str, float]]] = {r.name: [] for r in rois}
    if not ocr_result:
        return {}

    for entry in ocr_result:
        box, txt, score = entry[0], str(entry[1]).strip(), float(entry[2])
        if not txt or score < min_conf:
            continue
        xs = [p[0] for p in box]
        ys = [p[1] for p in box]
        cx = (min(xs) + max(xs)) * 0.5 / float(frame_w)
        cy = (min(ys) + max(ys)) * 0.5 / float(frame_h)
        for roi in rois:
            if roi.contains(cx, cy):
                buckets[roi.name].append((cy, cx, txt, score))

    out: dict[str, tuple[list[str], float]] = {}
    for rname, items in buckets.items():
        if not items:
            continue
        items.sort(key=lambda it: (round(it[0] * 24.0), it[1]))
        lines = [it[2] for it in items]
        avg_conf = round(sum(it[3] for it in items) / len(items), 4)
        out[rname] = (lines, avg_conf)
    return out


def run_battle_ocr(
    video: Path,
    output: Path,
    *,
    game: str = "arknights",
    stats_path: Path | None = None,
    ffmpeg: str | None = None,
    fps: float = 1.0,
    ocr_interval_s: float = 1.5,
    scale_w: int = 960,
    scale_h: int = 540,
    roi_change_threshold: float = 0.14,
    ocr_diff_trigger: float = 0.025,
    min_conf: float = 0.42,
    max_duration_s: float | None = None,
    threads: int = 2,
    entity_catalog: Path | None = None,
) -> dict:
    from rapidocr_onnxruntime import RapidOCR

    entity_matcher = None
    if entity_catalog is not None and entity_catalog.exists():
        from tools.formulaic.entity_catalog import EntityMatcher
        entity_matcher = EntityMatcher.from_file(entity_catalog)

    t0 = time.time()
    ffmpeg_bin = find_ffmpeg(ffmpeg)
    duration_s = probe_video_duration(ffmpeg_bin, video)
    rois = GAME_ROIS[game]
    bf_roi = BATTLEFIELD_ROI[game]

    try:
        engine = RapidOCR(use_cls=False, intra_op_num_threads=threads, inter_op_num_threads=1)
    except TypeError:
        engine = RapidOCR(use_cls=False)

    vf = f"fps={fps},scale={scale_w}:{scale_h}:flags=fast_bilinear"
    cmd = [ffmpeg_bin, "-hide_banner", "-loglevel", "error", "-threads", "2", "-i", str(video)]
    if max_duration_s is not None:
        cmd += ["-t", str(max_duration_s)]
    cmd += ["-vf", vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]

    output.parent.mkdir(parents=True, exist_ok=True)
    frame_bytes = scale_w * scale_h * 3
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert proc.stdout is not None

    tracker = HudStateTracker(game, entity_matcher=entity_matcher)
    prev_rgb: np.ndarray | None = None
    last_ocr_t = -999.0
    last_roi_text: dict[str, str] = {}
    saw_bright_screen = False
    screen_is_black = False

    frames_decoded = 0
    ocr_runs = 0
    events_written = 0
    roi_change_events = 0
    ocr_hit_events = 0
    ocr_hud_events = 0
    screen_state_events = 0

    with output.open("w", encoding="utf-8") as fh:
        def emit(kind: str, fields: dict, t_s: float):
            nonlocal events_written
            ev = {
                "source": "capture_ocr",
                "game": game,
                "kind": kind,
                "fields": fields,
                "t": round(t_s, 3),
            }
            fh.write(json.dumps(ev, ensure_ascii=False) + "\n")
            events_written += 1

        while True:
            buf = proc.stdout.read(frame_bytes)
            if len(buf) < frame_bytes:
                break
            fidx = frames_decoded
            frames_decoded += 1
            t_s = fidx / float(fps)
            rgb = np.frombuffer(buf, dtype=np.uint8).reshape((scale_h, scale_w, 3))

            mean_luma, dark_ratio = compute_frame_darkness(rgb)
            if mean_luma >= 28.0:
                saw_bright_screen = True
                if screen_is_black:
                    screen_is_black = False
                    emit("screen_state", {"is_black": False, "mean_luma": mean_luma, "dark_ratio": dark_ratio}, t_s)
                    screen_state_events += 1
            elif saw_bright_screen and not screen_is_black and mean_luma <= 16.0 and dark_ratio >= 0.85:
                screen_is_black = True
                emit("screen_state", {"is_black": True, "mean_luma": mean_luma, "dark_ratio": dark_ratio}, t_s)
                screen_state_events += 1

            diff_ratio = 1.0
            diff_mad = 0.0
            if prev_rgb is not None:
                diff_ratio, diff_mad = compute_roi_diff(prev_rgb, rgb, bf_roi)
                if not screen_is_black and diff_ratio >= roi_change_threshold:
                    emit(
                        "roi_change",
                        {
                            "roi_name": "battlefield",
                            "diff_ratio": diff_ratio,
                            "diff_mad": diff_mad,
                        },
                        t_s,
                    )
                    roi_change_events += 1

            # 何时触发一次 OCR：距上次超过 ocr_interval_s 且画面有变化，或出现剧烈转场/横幅切换
            should_ocr = (
                prev_rgb is None
                or (t_s - last_ocr_t >= ocr_interval_s and diff_ratio >= ocr_diff_trigger)
                or (t_s - last_ocr_t >= 0.95 and diff_ratio >= roi_change_threshold)
                or (t_s - last_ocr_t >= max(ocr_interval_s * 3.0, 4.0))
            )
            prev_rgb = rgb.copy()
            if not should_ocr:
                continue

            bgr = rgb[:, :, ::-1]
            res, _ = engine(bgr, use_det=True, use_cls=False, use_rec=True)
            ocr_runs += 1
            last_ocr_t = t_s

            by_roi = assign_ocr_to_rois(res, rois, scale_w, scale_h, min_conf=min_conf)
            # 若方舟左侧干员面板已出现锚词但未匹配到干员名，对 operator_panel 局部 1.5x 补跑一次精识
            if game == "arknights" and entity_matcher is not None:
                op_lines_prelim = by_roi.get("operator_panel", ([], 0.0))[0]
                cb_lines_prelim = by_roi.get("center_banner", ([], 0.0))[0]
                prelim_joined = " ".join(op_lines_prelim + cb_lines_prelim)
                if any(k in prelim_joined for k in ("攻击", "防御", "技能", "特性", "自动回复", "手动触发", "攻击范围")):
                    if entity_matcher.match_operator_panel(op_lines_prelim, require_anchor=True) is None:
                        px1 = int(scale_w * 0.30)
                        py0 = int(scale_h * 0.22)
                        py1 = int(scale_h * 0.74)
                        crop_bgr = bgr[py0:py1, 0:px1]
                        if crop_bgr.size > 0:
                            crop_res, _ = engine(crop_bgr, use_det=True, use_cls=False, use_rec=True)
                            if crop_res:
                                crop_lines = [str(e[1]).strip() for e in crop_res if str(e[1]).strip() and float(e[2]) >= min_conf]
                                if crop_lines:
                                    merged_op = list(dict.fromkeys(crop_lines + op_lines_prelim))
                                    avg_c = round(sum(float(e[2]) for e in crop_res if float(e[2]) >= min_conf) / max(1, len(crop_lines)), 4)
                                    by_roi["operator_panel"] = (merged_op, avg_c)

            roi_lines_map: dict[str, list[str]] = {}
            for rname, (lines, conf) in by_roi.items():
                roi_lines_map[rname] = lines
                joined = " ".join(lines)
                if joined and joined != last_roi_text.get(rname):
                    last_roi_text[rname] = joined
                    emit(
                        "ocr_hit",
                        {
                            "roi_name": rname,
                            "text": joined,
                            "lines": lines,
                            "conf": conf,
                            "diff_ratio": diff_ratio,
                        },
                        t_s,
                    )
                    ocr_hit_events += 1

            hud_fields = tracker.extract_hud_fields(roi_lines_map)
            if hud_fields:
                emit("ocr_hud", hud_fields, t_s)
                ocr_hud_events += 1

            if ocr_runs % 30 == 0:
                fh.flush()

    stderr_txt = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    rc = proc.wait()
    if rc != 0:
        raise RuntimeError(f"ffmpeg exited with {rc}: {stderr_txt[:500]}")

    stats = {
        "video": str(video),
        "output": str(output),
        "game": game,
        "duration_s": round(duration_s, 2),
        "fps": fps,
        "ocr_interval_s": ocr_interval_s,
        "scale": [scale_w, scale_h],
        "frames_decoded": frames_decoded,
        "ocr_runs": ocr_runs,
        "events_written": events_written,
        "roi_change_events": roi_change_events,
        "ocr_hit_events": ocr_hit_events,
        "ocr_hud_events": ocr_hud_events,
        "screen_state_events": screen_state_events,
        "elapsed_s": round(time.time() - t0, 2),
    }
    if stats_path is not None:
        stats_path.parent.mkdir(parents=True, exist_ok=True)
        stats_path.write_text(json.dumps(stats, ensure_ascii=False, indent=2), encoding="utf-8")
    return stats


def enrich_hud_events(events: list[dict], game: str, entity_matcher=None) -> list[dict]:
    """用最新 HudStateTracker 对已有 `ocr_hit` 事件流做纯因果重解析，补齐/刷新 `ocr_hud` 字段。

    仅读取同一时间戳 `t` 下已识别的 `ocr_hit.fields.lines`，与实时 `run_battle_ocr` 产出完全同源。
    """
    tracker = HudStateTracker(game, entity_matcher=entity_matcher)
    out: list[dict] = []
    # 按时间戳分组，保持原有相对顺序
    idx = 0
    n = len(events)
    while idx < n:
        t = events[idx]["t"]
        batch: list[dict] = []
        while idx < n and events[idx]["t"] == t:
            batch.append(events[idx])
            idx += 1

        roi_lines: dict[str, list[str]] = {}
        existing_hud: dict = {}
        for ev in batch:
            k = ev.get("kind")
            if k == "ocr_hit":
                f = ev.get("fields") or {}
                rname = str(f.get("roi_name") or "")
                lines = f.get("lines") or ([f["text"]] if f.get("text") else [])
                if rname:
                    roi_lines[rname] = [str(x) for x in lines]
                out.append(ev)
            elif k == "ocr_hud":
                existing_hud.update(ev.get("fields") or {})
            else:
                out.append(ev)

        if roi_lines:
            parsed = tracker.extract_hud_fields(roi_lines)
            merged = {**existing_hud, **parsed}
            if merged:
                out.append({
                    "source": "capture_ocr",
                    "game": game,
                    "kind": "ocr_hud",
                    "fields": merged,
                    "t": t,
                })
        elif existing_hud:
            out.append({
                "source": "capture_ocr",
                "game": game,
                "kind": "ocr_hud",
                "fields": existing_hud,
                "t": t,
            })
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="战斗/肉鸽多 ROI 帧差 + 同源 RapidOCR → 运行时事件流")
    ap.add_argument("--video", type=Path, required=True)
    ap.add_argument("-o", "--output", type=Path, required=True)
    ap.add_argument("--game", default="arknights", choices=sorted(GAME_ROIS.keys()))
    ap.add_argument("--stats", type=Path)
    ap.add_argument("--ffmpeg", help="ffmpeg 路径")
    ap.add_argument("--fps", type=float, default=1.0)
    ap.add_argument("--ocr-interval", type=float, default=1.5)
    ap.add_argument("--width", type=int, default=960)
    ap.add_argument("--height", type=int, default=540)
    ap.add_argument("--roi-change-threshold", type=float, default=0.14)
    ap.add_argument("--min-conf", type=float, default=0.42)
    ap.add_argument("--max-duration", type=float)
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--entity-catalog", type=Path, help="实体词表 JSON（用于解析 selected_operator 与 stage_code）")
    args = ap.parse_args(argv)

    stats = run_battle_ocr(
        args.video,
        args.output,
        game=args.game,
        stats_path=args.stats,
        ffmpeg=args.ffmpeg,
        fps=args.fps,
        ocr_interval_s=args.ocr_interval,
        scale_w=args.width,
        scale_h=args.height,
        roi_change_threshold=args.roi_change_threshold,
        min_conf=args.min_conf,
        max_duration_s=args.max_duration,
        threads=args.threads,
        entity_catalog=args.entity_catalog,
    )
    print(json.dumps(stats, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
