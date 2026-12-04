//! Online incremental story aligner for live gameplay (`dmc live`).
//!
//! Maintains the player's current position in a [`StoryIndex`], searches a tight local
//! window first (sub-millisecond per OCR frame) with typewriter fast-prefix recognition,
//! and falls back to 2-gram global candidate retrieval for arbitrary jumps and rewinds.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use rapidfuzz::fuzz;
use serde::{Deserialize, Serialize};

use crate::align::{partial_ratio, round4, AlignConfig, StoryIndex};
use crate::model::OcrFrame;
use crate::normalize::normalize_text;

/// Parameters for [`StreamingAligner`].
#[derive(Debug, Clone)]
pub struct StreamingAlignConfig {
    /// Underlying text scoring and candidate retrieval config.
    pub align: AlignConfig,
    /// Lines ahead of `current_pos` searched in the fast local window.
    pub local_lookahead: usize,
    /// Lines behind `current_pos` searched in the local rewind window.
    pub local_rewind: usize,
    /// Minimum normalized character count to lock on from cold start (avoids UI button noise).
    pub cold_start_min_chars: usize,
    /// Single-frame similarity threshold for immediate cold-start lock.
    pub cold_start_min_sim: f64,
    /// Two-frame consecutive similarity threshold for cold-start confirmation.
    pub cold_start_pair_sim: f64,
    /// Minimum similarity to treat an incoming frame as staying on the current line.
    pub stay_min_sim: f64,
    /// Minimum similarity to advance to `current_pos + 1`.
    pub next_min_sim: f64,
    /// Relaxed threshold for very short (`<=3` chars) `current_pos + 1` lines when speaker matches.
    pub next_short_min_sim: f64,
    /// Minimum similarity to skip ahead `2..=local_lookahead` lines.
    pub skip_min_sim: f64,
    /// Minimum similarity to accept a local backward rewind.
    pub rewind_min_sim: f64,
    /// Single-frame similarity threshold for immediate global jump or rewind.
    pub jump_immediate_sim: f64,
    /// Minimum normalized char length required for an immediate global jump/rewind.
    pub jump_immediate_min_chars: usize,
    /// Similarity threshold for a 2-frame confirmed global jump/rewind.
    pub jump_confirm_sim: f64,
    /// Maximum elapsed ms between the two frames confirming a pending jump/cold-start.
    pub jump_confirm_window_ms: u64,
    /// Minimum normalized chars before typewriter fast-prefix boost can trigger `current_pos + 1`.
    pub typewriter_prefix_min_chars: usize,
    /// Minimum prefix similarity for typewriter fast-prefix boost.
    pub typewriter_prefix_min_sim: f64,
    /// Score bonus for advancing sequentially (`cur + 1`).
    pub next_bonus: f64,
    /// Per-line penalty for small forward skips (`cur + 2 ..= cur + local_lookahead`).
    pub skip_penalty: f64,
    /// Penalty for local backward rewinds (`cur - local_rewind .. cur`).
    pub local_rewind_penalty: f64,
}

impl Default for StreamingAlignConfig {
    fn default() -> Self {
        Self {
            align: AlignConfig::default(),
            local_lookahead: 25,
            local_rewind: 3,
            cold_start_min_chars: 4,
            cold_start_min_sim: 0.72,
            cold_start_pair_sim: 0.56,
            stay_min_sim: 0.55,
            next_min_sim: 0.50,
            next_short_min_sim: 0.42,
            skip_min_sim: 0.62,
            rewind_min_sim: 0.74,
            jump_immediate_sim: 0.84,
            jump_immediate_min_chars: 7,
            jump_confirm_sim: 0.66,
            jump_confirm_window_ms: 12_000,
            typewriter_prefix_min_chars: 3,
            typewriter_prefix_min_sim: 0.86,
            next_bonus: 0.14,
            skip_penalty: 0.025,
            local_rewind_penalty: 0.12,
        }
    }
}

/// Anchor emitted immediately when the streaming aligner locks onto a new dialogue line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnlineAnchor {
    pub story_id: String,
    pub line_index: usize,
    pub global_line_idx: usize,
    pub visit_index: usize,
    pub t_ms: u64,
    pub similarity: f64,
    pub speaker: String,
    pub ref_text: String,
    pub ocr_text: String,
    pub transition: String,
    pub is_rewind: bool,
    pub eval_us: u64,
}

/// Runtime telemetry counters for [`StreamingAligner`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamingAlignStats {
    pub frames_processed: u64,
    pub frames_ignored: u64,
    pub anchors_emitted: u64,
    pub stays: u64,
    pub normal_steps: u64,
    pub forward_skips: u64,
    pub large_jumps: u64,
    pub rewinds: u64,
    pub last_eval_us: u64,
}

#[derive(Debug, Clone)]
struct PendingCandidate {
    global_line_idx: usize,
    t_ms: u64,
}

/// Incremental, stateful story line aligner designed for real-time OCR streams.
pub struct StreamingAligner {
    index: Arc<StoryIndex>,
    cfg: StreamingAlignConfig,
    story_filter: Option<String>,
    current_pos: Option<usize>,
    last_ocr_norm: Vec<char>,
    last_emit_ms: Option<u64>,
    visit_counts: HashMap<usize, usize>,
    pending: Option<PendingCandidate>,
    stats: StreamingAlignStats,
}

impl StreamingAligner {
    pub fn new(index: Arc<StoryIndex>, cfg: StreamingAlignConfig) -> Self {
        Self {
            index,
            cfg,
            story_filter: None,
            current_pos: None,
            last_ocr_norm: Vec::new(),
            last_emit_ms: None,
            visit_counts: HashMap::new(),
            pending: None,
            stats: StreamingAlignStats::default(),
        }
    }

    pub fn from_index(index: StoryIndex, cfg: StreamingAlignConfig) -> Self {
        Self::new(Arc::new(index), cfg)
    }

    /// Optional restriction to match only lines belonging to a single `story_id`.
    pub fn with_story_filter(mut self, story_id: Option<String>) -> Self {
        self.story_filter = story_id.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn current_position(&self) -> Option<usize> {
        self.current_pos
    }

    pub fn current_story_id(&self) -> Option<&str> {
        self.current_pos
            .map(|idx| self.index.line(idx).story_id.as_str())
    }

    pub fn stats(&self) -> &StreamingAlignStats {
        &self.stats
    }

    pub fn reset(&mut self) {
        self.current_pos = None;
        self.last_ocr_norm.clear();
        self.last_emit_ms = None;
        self.visit_counts.clear();
        self.pending = None;
    }

    fn allows_line(&self, global_idx: usize) -> bool {
        match &self.story_filter {
            Some(filter) => self.index.line(global_idx).story_id == *filter,
            None => true,
        }
    }

    /// Evaluate similarity including typewriter fast-prefix matching for the immediate next line.
    fn score_with_prefix_boost(
        &self,
        span_norm: &[char],
        span_spk_norm: &[char],
        line_idx: usize,
        allow_prefix_boost: bool,
    ) -> f64 {
        let base = self
            .index
            .score(span_norm, span_spk_norm, line_idx, &self.cfg.align);
        if !allow_prefix_boost || span_norm.len() < self.cfg.typewriter_prefix_min_chars {
            return base;
        }
        let indexed = self.index.indexed_line(line_idx);
        if indexed.norm.len() <= span_norm.len() {
            return base;
        }
        // Check speaker conflict before boosting a short typewriter prefix.
        if !span_spk_norm.is_empty() && !indexed.norm_speaker.is_empty() {
            let spk_sim = fuzz::ratio(
                span_spk_norm.iter().copied(),
                indexed.norm_speaker.iter().copied(),
            );
            if spk_sim < 0.35 && span_spk_norm.len() >= 2 && indexed.norm_speaker.len() >= 2 {
                return base;
            }
        }
        let prefix = &indexed.norm[..span_norm.len()];
        let prefix_sim = fuzz::ratio(span_norm.iter().copied(), prefix.iter().copied());
        if prefix_sim >= self.cfg.typewriter_prefix_min_sim {
            let mut boosted = prefix_sim * 0.94;
            if !span_spk_norm.is_empty() && !indexed.norm_speaker.is_empty() {
                let spk_sim = fuzz::ratio(
                    span_spk_norm.iter().copied(),
                    indexed.norm_speaker.iter().copied(),
                );
                if spk_sim >= 0.65 {
                    boosted = (boosted + 0.05).min(1.0);
                }
            }
            return base.max(boosted);
        }
        base
    }

    fn is_typewriter_continuation(&self, span_norm: &[char]) -> bool {
        if self.last_ocr_norm.is_empty() || span_norm.is_empty() {
            return false;
        }
        if span_norm == self.last_ocr_norm.as_slice() {
            return true;
        }
        let r = fuzz::ratio(
            self.last_ocr_norm.iter().copied(),
            span_norm.iter().copied(),
        );
        if r >= 0.82 {
            return true;
        }
        if span_norm.len() > self.last_ocr_norm.len() && self.last_ocr_norm.len() >= 2 {
            return partial_ratio(&self.last_ocr_norm, span_norm) >= 0.90;
        }
        if self.last_ocr_norm.len() > span_norm.len() && span_norm.len() >= 4 {
            let len_ratio = span_norm.len() as f64 / self.last_ocr_norm.len() as f64;
            return len_ratio >= 0.72 && partial_ratio(span_norm, &self.last_ocr_norm) >= 0.90;
        }
        false
    }

    fn speaker_strong_match(&self, span_spk_norm: &[char], line_idx: usize) -> bool {
        let ref_spk = &self.index.indexed_line(line_idx).norm_speaker;
        if span_spk_norm.is_empty() || ref_spk.is_empty() {
            return false;
        }
        fuzz::ratio(span_spk_norm.iter().copied(), ref_spk.iter().copied()) >= 0.75
    }

    fn commit_anchor(
        &mut self,
        global_line_idx: usize,
        t_ms: u64,
        similarity: f64,
        ocr_text: &str,
        span_norm: Vec<char>,
        transition: &'static str,
        eval_us: u64,
    ) -> OnlineAnchor {
        let is_rewind = transition == "rewind";
        self.current_pos = Some(global_line_idx);
        self.last_ocr_norm = span_norm;
        self.last_emit_ms = Some(t_ms);
        self.pending = None;

        let visit_index = *self.visit_counts.entry(global_line_idx).or_insert(0);
        *self.visit_counts.get_mut(&global_line_idx).unwrap() += 1;

        self.stats.anchors_emitted += 1;
        match transition {
            "next" => self.stats.normal_steps += 1,
            "skip" => self.stats.forward_skips += 1,
            "jump" => self.stats.large_jumps += 1,
            "rewind" => self.stats.rewinds += 1,
            _ => {}
        }

        let line = self.index.line(global_line_idx);
        OnlineAnchor {
            story_id: line.story_id.clone(),
            line_index: line.line_index,
            global_line_idx,
            visit_index,
            t_ms,
            similarity: round4(similarity),
            speaker: line.speaker.clone(),
            ref_text: line.text.clone(),
            ocr_text: ocr_text.to_owned(),
            transition: transition.to_owned(),
            is_rewind,
            eval_us,
        }
    }

    /// Feed a single live OCR observation and return an [`OnlineAnchor`] if a new dialogue
    /// line has been entered (or revisited via rewind).
    pub fn push_frame(&mut self, frame: &OcrFrame) -> Option<OnlineAnchor> {
        let t0 = Instant::now();
        self.stats.frames_processed += 1;

        if self.index.is_empty() {
            self.stats.frames_ignored += 1;
            return None;
        }
        if frame.conf > 0.0 && frame.conf < self.cfg.align.min_frame_conf {
            self.stats.frames_ignored += 1;
            return None;
        }

        let span_norm = normalize_text(&frame.text);
        if span_norm.is_empty() {
            self.stats.frames_ignored += 1;
            return None;
        }
        let span_spk_norm = normalize_text(&frame.speaker);

        // Expire stale pending confirmation candidate.
        if let Some(ref p) = self.pending {
            if frame.t_ms.saturating_sub(p.t_ms) > self.cfg.jump_confirm_window_ms {
                self.pending = None;
            }
        }

        let result = match self.current_pos {
            None => self.handle_cold_start(frame, &span_norm, &span_spk_norm, t0),
            Some(cur) => self.handle_tracking(cur, frame, &span_norm, &span_spk_norm, t0),
        };

        self.stats.last_eval_us = t0.elapsed().as_micros() as u64;
        result
    }

    fn handle_cold_start(
        &mut self,
        frame: &OcrFrame,
        span_norm: &[char],
        span_spk_norm: &[char],
        t0: Instant,
    ) -> Option<OnlineAnchor> {
        // First check whether this frame confirms a pending cold-start candidate.
        if let Some(pending) = self.pending.clone() {
            let p_idx = pending.global_line_idx;
            let lo = p_idx;
            let hi = (p_idx + 3).min(self.index.len().saturating_sub(1));
            let mut best_conf: Option<(usize, f64)> = None;
            for j in lo..=hi {
                if !self.allows_line(j) {
                    continue;
                }
                let sim = self.score_with_prefix_boost(span_norm, span_spk_norm, j, j > p_idx);
                if sim >= self.cfg.cold_start_pair_sim
                    && best_conf.map_or(true, |(_, bs)| sim > bs)
                {
                    best_conf = Some((j, sim));
                }
            }
            if let Some((j, sim)) = best_conf {
                // Only confirm on a fresh line (j > p_idx) OR high-sim repeat of p_idx.
                if j > p_idx || (sim >= self.cfg.cold_start_min_sim && span_norm.len() >= self.cfg.cold_start_min_chars) {
                    let eval_us = t0.elapsed().as_micros() as u64;
                    return Some(self.commit_anchor(
                        j,
                        frame.t_ms,
                        sim,
                        &frame.text,
                        span_norm.to_vec(),
                        "start",
                        eval_us,
                    ));
                }
            }
        }

        if span_norm.len() < self.cfg.cold_start_min_chars {
            return None;
        }

        let candidates = self.index.retrieve_candidates(span_norm, None, &self.cfg.align);
        let mut best: Option<(usize, f64)> = None;
        for j in candidates {
            if !self.allows_line(j) {
                continue;
            }
            let sim = self.index.score(span_norm, span_spk_norm, j, &self.cfg.align);
            if best.map_or(true, |(_, bs)| sim > bs) {
                best = Some((j, sim));
            }
        }

        let (best_j, best_sim) = best?;
        if best_sim >= self.cfg.cold_start_min_sim {
            let eval_us = t0.elapsed().as_micros() as u64;
            return Some(self.commit_anchor(
                best_j,
                frame.t_ms,
                best_sim,
                &frame.text,
                span_norm.to_vec(),
                "start",
                eval_us,
            ));
        }

        if best_sim >= self.cfg.cold_start_pair_sim {
            self.pending = Some(PendingCandidate {
                global_line_idx: best_j,
                t_ms: frame.t_ms,
            });
        }
        None
    }

    fn handle_tracking(
        &mut self,
        cur: usize,
        frame: &OcrFrame,
        span_norm: &[char],
        span_spk_norm: &[char],
        t0: Instant,
    ) -> Option<OnlineAnchor> {
        let cur_sim = self.index.score(span_norm, span_spk_norm, cur, &self.cfg.align);

        // 1. Check fast typewriter continuation / static repeat of current line.
        if self.is_typewriter_continuation(span_norm) && cur_sim >= self.cfg.align.min_candidate_sim {
            if span_norm.len() > self.last_ocr_norm.len() {
                self.last_ocr_norm = span_norm.to_vec();
            }
            self.stats.stays += 1;
            return None;
        }

        // 2. Evaluate tight local window [cur - local_rewind ..= cur + local_lookahead].
        let lo = cur.saturating_sub(self.cfg.local_rewind);
        let hi = (cur + self.cfg.local_lookahead).min(self.index.len().saturating_sub(1));

        // Only allow typewriter fast-prefix boost on cur+1 if the frame no longer closely matches cur.
        let allow_next_prefix = cur_sim < 0.65;
        let cur_prefix_sim = {
            let cur_norm = &self.index.indexed_line(cur).norm;
            if !cur_norm.is_empty() && span_norm.len() <= cur_norm.len() {
                fuzz::ratio(span_norm.iter().copied(), cur_norm[..span_norm.len()].iter().copied())
            } else {
                0.0
            }
        };

        let mut best_local: Option<(usize, f64, f64, &'static str)> = None; // (j, eff_score, raw_sim, trans)

        for j in lo..=hi {
            if j == cur || !self.allows_line(j) {
                continue;
            }
            let allow_prefix = allow_next_prefix
                && j == cur + 1
                && {
                    let next_norm = &self.index.indexed_line(j).norm;
                    let next_p = if !next_norm.is_empty() && span_norm.len() <= next_norm.len() {
                        fuzz::ratio(
                            span_norm.iter().copied(),
                            next_norm[..span_norm.len()].iter().copied(),
                        )
                    } else {
                        0.0
                    };
                    next_p > cur_prefix_sim + 0.15
                };

            let sim = self.score_with_prefix_boost(span_norm, span_spk_norm, j, allow_prefix);

            let (accepted, eff, trans) = if j == cur + 1 {
                let threshold = if span_norm.len() <= 3 && self.speaker_strong_match(span_spk_norm, j)
                {
                    self.cfg.next_short_min_sim
                } else {
                    self.cfg.next_min_sim
                };
                (sim >= threshold, sim + self.cfg.next_bonus, "next")
            } else if j > cur + 1 {
                let delta = j - cur - 1;
                let ok = sim >= self.cfg.skip_min_sim && span_norm.len() >= 3;
                (ok, sim - self.cfg.skip_penalty * delta as f64, "skip")
            } else {
                let ok = sim >= self.cfg.rewind_min_sim && span_norm.len() >= 4;
                (ok, sim - self.cfg.local_rewind_penalty, "rewind")
            };

            if accepted && best_local.map_or(true, |(_, beff, _, _)| eff > beff) {
                best_local = Some((j, eff, sim, trans));
            }
        }

        // If still clearly on `cur` and no local candidate significantly beats `cur`, stay.
        if cur_sim >= self.cfg.stay_min_sim {
            let beaten = best_local.is_some_and(|(_, eff, raw, _)| {
                raw >= cur_sim + 0.08 && eff >= cur_sim + 0.10
            });
            if !beaten {
                if span_norm.len() > self.last_ocr_norm.len() {
                    self.last_ocr_norm = span_norm.to_vec();
                }
                self.stats.stays += 1;
                return None;
            }
        }

        if let Some((j, _eff, sim, trans)) = best_local {
            let eval_us = t0.elapsed().as_micros() as u64;
            return Some(self.commit_anchor(
                j,
                frame.t_ms,
                sim,
                &frame.text,
                span_norm.to_vec(),
                trans,
                eval_us,
            ));
        }

        // 3. Check confirmation of any previously pending global jump/rewind.
        if let Some(pending) = self.pending.clone() {
            let p_idx = pending.global_line_idx;
            let p_hi = (p_idx + 3).min(self.index.len().saturating_sub(1));
            let mut best_conf: Option<(usize, f64)> = None;
            for j in p_idx..=p_hi {
                if !self.allows_line(j) {
                    continue;
                }
                let sim = self.score_with_prefix_boost(span_norm, span_spk_norm, j, j > p_idx);
                if sim >= self.cfg.jump_confirm_sim && best_conf.map_or(true, |(_, bs)| sim > bs) {
                    best_conf = Some((j, sim));
                }
            }
            if let Some((j, sim)) = best_conf {
                let trans = if j < cur { "rewind" } else { "jump" };
                let eval_us = t0.elapsed().as_micros() as u64;
                return Some(self.commit_anchor(
                    j,
                    frame.t_ms,
                    sim,
                    &frame.text,
                    span_norm.to_vec(),
                    trans,
                    eval_us,
                ));
            }
        }

        // 4. Global fallback via 2-gram inverted index (for large skips or rewinds).
        if span_norm.len() < self.cfg.cold_start_min_chars {
            return None;
        }
        let candidates = self
            .index
            .retrieve_candidates(span_norm, None, &self.cfg.align);
        let mut best_global: Option<(usize, f64)> = None;
        for j in candidates {
            if (lo..=hi).contains(&j) || !self.allows_line(j) {
                continue;
            }
            let sim = self.index.score(span_norm, span_spk_norm, j, &self.cfg.align);
            if best_global.map_or(true, |(_, bs)| sim > bs) {
                best_global = Some((j, sim));
            }
        }

        let (g_j, g_sim) = best_global?;
        if g_sim >= self.cfg.jump_immediate_sim
            && span_norm.len() >= self.cfg.jump_immediate_min_chars
        {
            let trans = if g_j < cur { "rewind" } else { "jump" };
            let eval_us = t0.elapsed().as_micros() as u64;
            return Some(self.commit_anchor(
                g_j,
                frame.t_ms,
                g_sim,
                &frame.text,
                span_norm.to_vec(),
                trans,
                eval_us,
            ));
        }

        if g_sim >= self.cfg.jump_confirm_sim {
            self.pending = Some(PendingCandidate {
                global_line_idx: g_j,
                t_ms: frame.t_ms,
            });
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::StoryLine;

    fn mk_story(lines: &[(&str, usize, &str, &str)]) -> Vec<StoryLine> {
        lines
            .iter()
            .map(|(sid, idx, spk, txt)| StoryLine {
                game: "arknights".into(),
                chapter_id: "main_test".into(),
                chapter_name: "测试章节".into(),
                story_id: (*sid).into(),
                story_code: "T-1".into(),
                story_name: "测试剧情".into(),
                avg_tag: "行动前".into(),
                line_index: *idx,
                speaker: (*spk).into(),
                text: (*txt).into(),
                kind: if spk.is_empty() {
                    "narration".into()
                } else {
                    "dialogue".into()
                },
                raw_id: None,
            })
            .collect()
    }

    fn mk_frame(t_ms: u64, spk: &str, txt: &str) -> OcrFrame {
        OcrFrame {
            t_ms,
            speaker: spk.into(),
            text: txt.into(),
            conf: 0.95,
            frame_idx: None,
        }
    }

    fn sample_story() -> Vec<StoryLine> {
        mk_story(&[
            ("st_01", 0, "杜宾", "可恶……这里，究竟怎么了？"),
            ("st_01", 1, "阿米娅", "怎么回事……？！为什么整合运动会袭击平民？"),
            ("st_01", 2, "特蕾西娅", "……嗯。"),
            ("st_01", 3, "凯尔希", "Dr.{@nickname}，你必须保持冷静，听从现场指挥。"),
            ("st_01", 4, "阿米娅", "博士，前面就是撤离通道了，请跟我来！"),
            ("st_01", 5, "杜宾", "注意左侧掩体，敌人增援正在靠近。"),
            ("st_01", 6, "阿米娅", "医疗干员，优先照顾受伤的平民！"),
            ("st_01", 7, "医疗干员", "明白！担架已经准备好了！"),
            ("st_02", 0, "特蕾西娅", "源石的低语在伦蒂尼姆上空回荡，旧时代终将落幕。"),
            ("st_02", 1, "凯尔希", "这不是我们所期望的终局，但我们别无选择。"),
        ])
    }

    #[test]
    fn streaming_handles_typewriter_noise_skip_jump_and_rewind() {
        let index = StoryIndex::build(sample_story());
        let mut aligner = StreamingAligner::from_index(index, StreamingAlignConfig::default());

        // UI/menu noise before story starts should not lock on.
        assert!(aligner.push_frame(&mk_frame(500, "", "跳过")).is_none());
        assert!(aligner.push_frame(&mk_frame(800, "", "行动开始 编队 情报处理室")).is_none());

        // Cold start on line 0.
        let a0 = aligner
            .push_frame(&mk_frame(1_000, "杜宾", "可恶……这里，究竟怎么了"))
            .expect("line 0 cold start");
        assert_eq!((a0.story_id.as_str(), a0.line_index, a0.visit_index), ("st_01", 0, 0));
        assert_eq!(a0.transition, "start");

        // Repeat frame on line 0 must NOT re-emit.
        assert!(aligner
            .push_frame(&mk_frame(1_500, "杜宾", "可恶……这里，究竟怎么了？"))
            .is_none());

        // Typewriter partial prefix of line 1 -> fast-prefix match emits immediately!
        let a1 = aligner
            .push_frame(&mk_frame(2_000, "阿米娅", "怎么回事？！为什么"))
            .expect("line 1 typewriter fast-prefix");
        assert_eq!((a1.story_id.as_str(), a1.line_index), ("st_01", 1));
        assert_eq!(a1.transition, "next");

        // Full text of line 1 arrives 400ms later -> treated as stay, NO duplicate!
        assert!(aligner
            .push_frame(&mk_frame(2_400, "阿米娅", "怎么回事？！为什么整合运动会袭击平民"))
            .is_none());

        // Very short next line ("……嗯。") with matching speaker.
        let a2 = aligner
            .push_frame(&mk_frame(4_000, "特蕾西娅", "……嗯。"))
            .expect("short line 2 with speaker");
        assert_eq!((a2.story_id.as_str(), a2.line_index), ("st_01", 2));

        // Noisy HUD/battle frame in between must NOT move position or emit.
        assert!(aligner
            .push_frame(&mk_frame(5_000, "", "24/45 剩余可放置角色 8 费用 35"))
            .is_none());

        // Small forward skip from line 2 -> line 5.
        let a5 = aligner
            .push_frame(&mk_frame(7_000, "杜宾", "注意左侧掩体，敌人增援正在靠近"))
            .expect("forward skip to line 5");
        assert_eq!((a5.story_id.as_str(), a5.line_index), ("st_01", 5));
        assert_eq!(a5.transition, "skip");

        // Jump to st_02#0.
        let b0 = aligner
            .push_frame(&mk_frame(10_000, "特蕾西娅", "源石的低语在伦蒂尼姆上空回荡，旧时代终将落幕"))
            .expect("jump to st_02#0");
        assert_eq!((b0.story_id.as_str(), b0.line_index), ("st_02", 0));

        // Rewind back to st_01#0 -> must emit with visit_index=1 & is_rewind=true!
        let rw = aligner
            .push_frame(&mk_frame(15_000, "杜宾", "可恶……这里，究竟怎么了？"))
            .expect("rewind back to line 0");
        assert_eq!((rw.story_id.as_str(), rw.line_index, rw.visit_index), ("st_01", 0, 1));
        assert!(rw.is_rewind);
        assert_eq!(rw.transition, "rewind");
    }

    #[test]
    fn streaming_two_frame_confirmation_for_short_rewind() {
        let index = StoryIndex::build(sample_story());
        let mut aligner = StreamingAligner::from_index(index, StreamingAlignConfig::default());

        // Start at st_02#0.
        let s = aligner
            .push_frame(&mk_frame(1_000, "特蕾西娅", "源石的低语在伦蒂尼姆上空回荡，旧时代终将落幕"))
            .expect("start at st_02#0");
        assert_eq!(s.story_id, "st_02");

        // Short noisy jump candidate (<7 chars) should wait for confirmation, not immediately jump.
        let maybe = aligner.push_frame(&mk_frame(3_000, "医疗干员", "明白担架"));
        assert!(maybe.is_none());

        // Follow-up frame on line 7 (longer) confirms and emits rewind.
        let confirmed = aligner
            .push_frame(&mk_frame(3_500, "医疗干员", "明白！担架已经准备好了"))
            .expect("confirmed rewind");
        assert_eq!((confirmed.story_id.as_str(), confirmed.line_index), ("st_01", 7));
        assert!(confirmed.is_rewind);
    }
}
