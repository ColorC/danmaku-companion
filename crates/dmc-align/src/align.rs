use std::collections::{BTreeSet, HashMap};

use rapidfuzz::fuzz;

use crate::model::{AlignStats, AlignedAnchor, MatchedLine, OcrFrame, OcrSpan, SpanAlignment, StoryLine};
use crate::normalize::{extract_ngrams, normalize_text};

/// 对齐算法参数。
#[derive(Debug, Clone)]
pub struct AlignConfig {
    /// 过滤低置信度 OCR 单帧。
    pub min_frame_conf: f64,
    /// 合并相邻高相似 OCR 帧的最大时间间隔（毫秒）。
    pub max_span_gap_ms: u64,
    /// 候选初筛最大数量。
    pub max_candidates: usize,
    /// 从当前进度向前额外强制纳入候选的局部窗口大小。
    pub local_lookahead: usize,
    /// 进入 DP 评估的最低相似度硬门槛。
    pub min_candidate_sim: f64,
    /// 发射分数零点（低于此值 emit 为负，仅靠顺序推进奖励才能被吸收）。
    pub null_threshold: f64,
    /// 正常顺序推进（j' -> j' + 1）的奖励。
    pub next_bonus: f64,
    /// 停留在同一句（UP 暂停/持续显示）的奖励/代价。
    pub stay_bonus: f64,
    /// 小幅跳过最大句数（超过此值走 split_penalty 大跳）。
    pub max_skip: usize,
    /// 每跳过一句的线性惩罚。
    pub skip_penalty: f64,
    /// alass 式大幅前跳固定惩罚（抗剪辑/跳过战斗段）。
    pub split_penalty: f64,
    /// 回看/倒退固定惩罚（抗单帧噪声，但允许持续回放）。
    pub rewind_penalty: f64,
    /// 是否优先底部对白框台词（对 subtitle/sticker/decision 轻微降权）。
    pub prefer_box_lines: bool,
    /// 合并同一句连续锚点时的最大跨度间隔（毫秒）；若超过且中间穿插其他台词则拆成新 visit。
    pub max_same_line_gap_ms: u64,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self {
            min_frame_conf: 0.35,
            max_span_gap_ms: 4_500,
            max_candidates: 40,
            local_lookahead: 20,
            min_candidate_sim: 0.38,
            null_threshold: 0.45,
            next_bonus: 0.18,
            stay_bonus: 0.02,
            max_skip: 12,
            skip_penalty: 0.04,
            split_penalty: 0.85,
            rewind_penalty: 0.95,
            prefer_box_lines: true,
            max_same_line_gap_ms: 90_000,
        }
    }
}

/// 合并连续相似 OCR 帧为时间跨度，自然消解打字机逐字弹出动画。
pub fn merge_ocr_spans(frames: &[OcrFrame], cfg: &AlignConfig) -> Vec<OcrSpan> {
    let mut sorted: Vec<&OcrFrame> = frames
        .iter()
        .filter(|f| f.conf >= cfg.min_frame_conf || f.conf == 0.0)
        .collect();
    sorted.sort_by_key(|f| f.t_ms);

    let mut spans: Vec<OcrSpan> = Vec::new();
    let mut cur_norm: Vec<char> = Vec::new();
    let mut cur_spk_norm: Vec<char> = Vec::new();
    let mut cur_conf_sum = 0.0f64;

    for f in sorted {
        let f_norm = normalize_text(&f.text);
        if f_norm.is_empty() {
            continue;
        }
        let f_spk_norm = normalize_text(&f.speaker);

        let should_merge = if let Some(last) = spans.last() {
            if f.t_ms.saturating_sub(last.t_end_ms) > cfg.max_span_gap_ms {
                false
            } else {
                let spk_conflict = !cur_spk_norm.is_empty()
                    && !f_spk_norm.is_empty()
                    && fuzz::ratio(cur_spk_norm.iter().copied(), f_spk_norm.iter().copied()) < 0.45;
                if spk_conflict {
                    false
                } else if cur_norm == f_norm {
                    true
                } else {
                    let r = fuzz::ratio(cur_norm.iter().copied(), f_norm.iter().copied());
                    if r >= 0.82 {
                        true
                    } else if f_norm.len() > cur_norm.len() && cur_norm.len() >= 2 {
                        // 打字机递增展开：旧文本基本完整包含在新文本中
                        partial_ratio(&cur_norm, &f_norm) >= 0.90
                    } else if cur_norm.len() > f_norm.len() && f_norm.len() >= 4 {
                        // 偶发单帧尾部 OCR 丢字抖动
                        let len_ratio = f_norm.len() as f64 / cur_norm.len() as f64;
                        len_ratio >= 0.72 && partial_ratio(&f_norm, &cur_norm) >= 0.90
                    } else {
                        false
                    }
                }
            }
        } else {
            false
        };

        if should_merge {
            let last = spans.last_mut().unwrap();
            last.t_end_ms = f.t_ms.max(last.t_end_ms);
            last.frame_count += 1;
            cur_conf_sum += f.conf;
            last.avg_conf = cur_conf_sum / last.frame_count as f64;
            // 优先保留归一化后更长的文本（打字机完整句）；长度相等时保留置信度更高的
            if f_norm.len() > cur_norm.len()
                || (f_norm.len() == cur_norm.len() && f.conf > last.avg_conf)
            {
                last.text = f.text.clone();
                cur_norm = f_norm;
            }
            if last.speaker.is_empty() && !f.speaker.is_empty() {
                last.speaker = f.speaker.clone();
                cur_spk_norm = f_spk_norm;
            }
        } else {
            let span_idx = spans.len();
            cur_conf_sum = f.conf;
            cur_norm = f_norm;
            cur_spk_norm = f_spk_norm;
            spans.push(OcrSpan {
                span_idx,
                t_start_ms: f.t_ms,
                t_end_ms: f.t_ms,
                speaker: f.speaker.clone(),
                text: f.text.clone(),
                avg_conf: f.conf,
                frame_count: 1,
            });
        }
    }

    spans
}

pub(crate) struct IndexedLine {
    pub(crate) raw: StoryLine,
    pub(crate) norm: Vec<char>,
    pub(crate) norm_speaker: Vec<char>,
    pub(crate) norm_combined: Vec<char>,
    pub(crate) has_nickname: bool,
    pub(crate) is_box: bool,
}

/// 剧情台词倒排索引与快速模糊打分器。
pub struct StoryIndex {
    lines: Vec<IndexedLine>,
    postings: HashMap<(char, char), Vec<usize>>,
    story_order: HashMap<String, usize>,
}

impl StoryIndex {
    pub fn build(story_lines: Vec<StoryLine>) -> Self {
        let mut postings: HashMap<(char, char), Vec<usize>> = HashMap::new();
        let mut story_order: HashMap<String, usize> = HashMap::new();
        let mut lines = Vec::with_capacity(story_lines.len());

        for (idx, raw) in story_lines.into_iter().enumerate() {
            let next_order = story_order.len();
            story_order.entry(raw.story_id.clone()).or_insert(next_order);

            let has_nickname = raw.text.contains("{@nickname}") || raw.text.contains("{@Nickname}");
            let is_box = raw.kind == "dialogue" || raw.kind == "narration";
            let norm = normalize_text(&raw.text);
            let norm_speaker = normalize_text(&raw.speaker);
            let mut norm_combined = Vec::with_capacity(norm_speaker.len() + norm.len());
            norm_combined.extend_from_slice(&norm_speaker);
            norm_combined.extend_from_slice(&norm);

            for g in extract_ngrams(&norm) {
                postings.entry(g).or_default().push(idx);
            }
            lines.push(IndexedLine {
                raw,
                norm,
                norm_speaker,
                norm_combined,
                has_nickname,
                is_box,
            });
        }

        Self {
            lines,
            postings,
            story_order,
        }
    }

    pub fn load_jsonl(path: &std::path::Path) -> Result<Self, String> {
        let f = std::fs::File::open(path)
            .map_err(|e| format!("failed to open story index '{}': {e}", path.display()))?;
        let reader = std::io::BufReader::new(f);
        let mut lines = Vec::new();
        for (idx, line_res) in std::io::BufRead::lines(reader).enumerate() {
            let raw = line_res
                .map_err(|e| format!("read '{}' line {}: {e}", path.display(), idx + 1))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            let item: StoryLine = serde_json::from_str(trimmed).map_err(|e| {
                format!("parse story index '{}' line {}: {e}", path.display(), idx + 1)
            })?;
            lines.push(item);
        }
        Ok(Self::build(lines))
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn line(&self, global_idx: usize) -> &StoryLine {
        &self.lines[global_idx].raw
    }

    pub(crate) fn indexed_line(&self, global_idx: usize) -> &IndexedLine {
        &self.lines[global_idx]
    }

    pub fn story_rank(&self, story_id: &str) -> usize {
        self.story_order.get(story_id).copied().unwrap_or(usize::MAX)
    }

    /// 用 2-gram 倒排初筛 Top-R 候选，并叠加局部推进窗口。
    pub(crate) fn retrieve_candidates(
        &self,
        span_norm: &[char],
        local_anchor: Option<usize>,
        cfg: &AlignConfig,
    ) -> Vec<usize> {
        let mut hit_counts: HashMap<usize, u32> = HashMap::new();
        for g in extract_ngrams(span_norm) {
            if let Some(list) = self.postings.get(&g) {
                // 跳过极其泛滥的停用 2-gram（如果超长词表出现，仍保留局部窗口兜底）
                if list.len() > 600 && span_norm.len() >= 6 {
                    continue;
                }
                for &idx in list {
                    *hit_counts.entry(idx).or_insert(0) += 1;
                }
            }
        }

        let mut ranked: Vec<(usize, u32)> = hit_counts.into_iter().collect();
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(cfg.max_candidates);

        let mut cand: Vec<usize> = ranked.into_iter().map(|(idx, _)| idx).collect();

        if let Some(anchor) = local_anchor {
            let start = anchor.saturating_sub(2);
            let end = (anchor + cfg.local_lookahead).min(self.lines.len().saturating_sub(1));
            for j in start..=end {
                if !cand.contains(&j) {
                    cand.push(j);
                }
            }
        }
        cand.sort_unstable();
        cand.dedup();
        cand
    }

    /// 计算 OCR 跨度与某条参考台词的综合相似度 `[0.0, 1.0]`。
    pub fn score(&self, span_norm: &[char], span_spk_norm: &[char], line_idx: usize, cfg: &AlignConfig) -> f64 {
        let line = &self.lines[line_idx];
        if span_norm.is_empty() || line.norm.is_empty() {
            return 0.0;
        }

        let base_score = pair_similarity(span_norm, &line.norm, line.has_nickname);
        let combined_score = if !line.norm_speaker.is_empty() && span_norm.len() > line.norm.len() {
            pair_similarity(span_norm, &line.norm_combined, line.has_nickname) * 0.97
        } else {
            0.0
        };
        let mut s = base_score.max(combined_score);

        // 说话人加分/冲突轻微扣分
        if !span_spk_norm.is_empty() && !line.norm_speaker.is_empty() {
            let spk_sim = fuzz::ratio(span_spk_norm.iter().copied(), line.norm_speaker.iter().copied());
            if spk_sim >= 0.65 {
                s += 0.07 * spk_sim;
            } else if spk_sim < 0.25 && span_spk_norm.len() >= 2 && line.norm_speaker.len() >= 2 {
                s -= 0.05;
            }
        }

        if cfg.prefer_box_lines && !line.is_box {
            s -= 0.04;
        }

        s.clamp(0.0, 1.0)
    }
}

/// 基于 `rapidfuzz::fuzz::BatchComparator`（位并行 Myers Indel）实现的精确滑窗局部相似度。
pub(crate) fn partial_ratio(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let slen = shorter.len();
    let llen = longer.len();
    if slen == llen {
        return fuzz::ratio(shorter.iter().copied(), longer.iter().copied());
    }
    let scorer = fuzz::RatioBatchComparator::new(shorter.iter().copied());
    let mut best = 0.0f64;
    // 滑窗覆盖等长子串 + 首尾前缀/后缀（匹配 rapidfuzz partial_ratio 语义）
    for start in 0..=(llen - slen) {
        let s = scorer.similarity(longer[start..start + slen].iter().copied());
        if s > best {
            best = s;
            if best >= 0.9999 {
                return 1.0;
            }
        }
    }
    // 额外检查首尾截断窗口（当较短串部分越界时）
    if slen >= 4 {
        let half = slen / 2;
        for end in half..slen {
            let s = scorer.similarity(longer[..end].iter().copied());
            if s > best {
                best = s;
            }
            let tail = scorer.similarity(longer[llen - end..].iter().copied());
            if tail > best {
                best = tail;
            }
        }
    }
    best
}

fn pair_similarity(a: &[char], b: &[char], has_nickname: bool) -> f64 {
    let min_l = a.len().min(b.len());
    let max_l = a.len().max(b.len());
    if min_l == 0 {
        return 0.0;
    }
    let r = fuzz::ratio(a.iter().copied(), b.iter().copied());
    let pr = partial_ratio(a, b);
    let len_ratio = min_l as f64 / max_l as f64;

    // 极短文本（<=2 字）禁用高权重 partial_ratio，避免「博士」「我们」在任意长句里拿满分
    if min_l <= 2 {
        return r * 0.85 + pr * len_ratio * 0.15;
    }

    if has_nickname {
        // 含 {@nickname} 时，UP 主昵称会多出 2~8 个字，适当提高 partial_ratio 权重
        return 0.35 * r + 0.65 * pr * (0.65 + 0.35 * len_ratio);
    }

    // 常规句子：兼顾打字机残缺/边缘裁剪与全局长度一致性
    let len_gate = 0.45 + 0.55 * len_ratio;
    0.50 * r + 0.50 * pr * len_gate
}

#[derive(Debug, Clone)]
struct DpNode {
    span_idx: usize,
    line_idx: usize,
    score: f64,
    similarity: f64,
    prev: Option<usize>,
    transition: &'static str,
}

/// 完整对齐输出：锚点区间 + 逐 span 明细 + 统计摘要。
#[derive(Debug, Clone)]
pub struct AlignOutput {
    pub spans: Vec<OcrSpan>,
    pub span_alignments: Vec<SpanAlignment>,
    pub anchors: Vec<AlignedAnchor>,
    pub stats: AlignStats,
}

/// 用带 alass 式 Split-Penalty 的单调动态规划，将 OCR 帧序列对齐到剧情台词库。
pub fn align_ocr_to_story(
    index: &StoryIndex,
    frames: &[OcrFrame],
    cfg: &AlignConfig,
) -> AlignOutput {
    let spans = merge_ocr_spans(frames, cfg);
    let m = index.len();

    let mut nodes: Vec<DpNode> = Vec::new();
    let mut best_at_line: Vec<Option<usize>> = vec![None; m];
    let mut global_best: Option<usize> = None;

    for (k, span) in spans.iter().enumerate() {
        let span_norm = normalize_text(&span.text);
        if span_norm.is_empty() || m == 0 {
            continue;
        }
        let span_spk_norm = normalize_text(&span.speaker);
        let local_anchor = global_best.map(|nid| nodes[nid].line_idx);
        let candidates = index.retrieve_candidates(&span_norm, local_anchor, cfg);

        let len_conf = 0.65 + 0.35 * (span_norm.len().min(10) as f64 / 10.0);
        let mut pending: Vec<DpNode> = Vec::new();

        for j in candidates {
            let sim = index.score(&span_norm, &span_spk_norm, j, cfg);
            if sim < cfg.min_candidate_sim {
                continue;
            }
            let emit = (sim - cfg.null_threshold) * len_conf;

            // 方案 0：作为新起点启动
            let mut best_score = emit;
            let mut best_prev: Option<usize> = None;
            let mut best_trans: &'static str = "start";

            // 方案 1：局部单调转移 j_prev in [j - max_skip ..= j]
            let j_lo = j.saturating_sub(cfg.max_skip);
            for j_prev in j_lo..=j {
                if let Some(prev_nid) = best_at_line[j_prev] {
                    let delta = j - j_prev;
                    let (bonus, trans) = if delta == 0 {
                        (cfg.stay_bonus, "stay")
                    } else if delta == 1 {
                        (cfg.next_bonus, "next")
                    } else {
                        (-cfg.skip_penalty * (delta - 1) as f64, "skip")
                    };
                    let cand_score = nodes[prev_nid].score + bonus + emit;
                    if cand_score > best_score {
                        best_score = cand_score;
                        best_prev = Some(prev_nid);
                        best_trans = trans;
                    }
                }
            }

            // 方案 2：alass 式 Split-Penalty 任意位置跳跃或回看
            if let Some(g_nid) = global_best {
                let g_line = nodes[g_nid].line_idx;
                let outside_local = j < g_line || (j - g_line) > cfg.max_skip;
                if outside_local {
                    let (pen, trans) = if j < g_line {
                        (cfg.rewind_penalty, "rewind")
                    } else {
                        (cfg.split_penalty, "jump")
                    };
                    let cand_score = nodes[g_nid].score - pen + emit;
                    if cand_score > best_score {
                        best_score = cand_score;
                        best_prev = Some(g_nid);
                        best_trans = trans;
                    }
                }
            }

            // 只有当新路径确实产生正向收益（优于已存在同位置分数，或首次到达且分值 > 0）才记录
            let prev_at_j_score = best_at_line[j].map(|nid| nodes[nid].score).unwrap_or(0.0);
            if best_score > prev_at_j_score && best_score > 0.0 {
                pending.push(DpNode {
                    span_idx: k,
                    line_idx: j,
                    score: best_score,
                    similarity: sim,
                    prev: best_prev,
                    transition: best_trans,
                });
            }
        }

        // 本帧所有候选评估完成后再提交到 DP 表，避免同帧内自转移
        for node in pending {
            let line_idx = node.line_idx;
            let score = node.score;
            let nid = nodes.len();
            nodes.push(node);
            best_at_line[line_idx] = Some(nid);
            let better_global = match global_best {
                None => true,
                Some(g_nid) => score > nodes[g_nid].score,
            };
            if better_global {
                global_best = Some(nid);
            }
        }
    }

    // 回溯最优路径
    let mut matched_by_span: HashMap<usize, &DpNode> = HashMap::new();
    let mut cur = global_best;
    while let Some(nid) = cur {
        let node = &nodes[nid];
        matched_by_span.insert(node.span_idx, node);
        cur = node.prev;
    }

    let mut span_alignments = Vec::with_capacity(spans.len());
    let mut anchors: Vec<AlignedAnchor> = Vec::new();
    let mut visit_counts: HashMap<usize, usize> = HashMap::new();

    let mut matched_spans = 0usize;
    let mut sim_sum = 0.0f64;
    let mut pause_stays = 0usize;
    let mut normal_steps = 0usize;
    let mut forward_skips = 0usize;
    let mut large_jumps = 0usize;
    let mut rewinds = 0usize;

    for span in &spans {
        if let Some(node) = matched_by_span.get(&span.span_idx) {
            let line = index.line(node.line_idx);
            matched_spans += 1;
            sim_sum += node.similarity;
            match node.transition {
                "stay" => pause_stays += 1,
                "next" => normal_steps += 1,
                "skip" => forward_skips += 1,
                "jump" => large_jumps += 1,
                "rewind" => rewinds += 1,
                _ => {}
            }

            span_alignments.push(SpanAlignment {
                span_idx: span.span_idx,
                t_start_ms: span.t_start_ms,
                t_end_ms: span.t_end_ms,
                ocr_text: span.text.clone(),
                ocr_speaker: span.speaker.clone(),
                matched: Some(MatchedLine {
                    global_line_idx: node.line_idx,
                    story_id: line.story_id.clone(),
                    line_index: line.line_index,
                    similarity: round4(node.similarity),
                    transition: node.transition.to_string(),
                }),
            });

            // 合并连续命中同一句的跨度为单个 AlignedAnchor
            let extend_last = anchors.last().map_or(false, |last| {
                last.global_line_idx == node.line_idx
                    && span.t_start_ms.saturating_sub(last.t_end_ms) <= cfg.max_same_line_gap_ms
            });

            if extend_last {
                let last = anchors.last_mut().unwrap();
                last.t_end_ms = span.t_end_ms.max(last.t_end_ms);
                last.span_count += 1;
                if node.similarity > last.similarity {
                    last.similarity = round4(node.similarity);
                    last.ocr_text = span.text.clone();
                }
            } else {
                let visit_index = *visit_counts.entry(node.line_idx).or_insert(0);
                *visit_counts.get_mut(&node.line_idx).unwrap() += 1;
                anchors.push(AlignedAnchor {
                    anchor_idx: anchors.len(),
                    story_id: line.story_id.clone(),
                    line_index: line.line_index,
                    global_line_idx: node.line_idx,
                    visit_index,
                    t_start_ms: span.t_start_ms,
                    t_end_ms: span.t_end_ms,
                    similarity: round4(node.similarity),
                    span_count: 1,
                    speaker: line.speaker.clone(),
                    ref_text: line.text.clone(),
                    ocr_text: span.text.clone(),
                    transition: node.transition.to_string(),
                });
            }
        } else {
            span_alignments.push(SpanAlignment {
                span_idx: span.span_idx,
                t_start_ms: span.t_start_ms,
                t_end_ms: span.t_end_ms,
                ocr_text: span.text.clone(),
                ocr_speaker: span.speaker.clone(),
                matched: None,
            });
        }
    }

    let mut stories_hit_set: Vec<String> = Vec::new();
    let mut unique_lines: BTreeSet<usize> = BTreeSet::new();
    for a in &anchors {
        unique_lines.insert(a.global_line_idx);
        if !stories_hit_set.contains(&a.story_id) {
            stories_hit_set.push(a.story_id.clone());
        }
    }

    let stats = AlignStats {
        story_lines_total: m,
        ocr_frames_total: frames.len(),
        ocr_spans_total: spans.len(),
        matched_spans,
        null_spans: spans.len().saturating_sub(matched_spans),
        aligned_anchors: anchors.len(),
        unique_story_lines_hit: unique_lines.len(),
        stories_hit: stories_hit_set,
        mean_similarity: if matched_spans > 0 {
            round4(sim_sum / matched_spans as f64)
        } else {
            0.0
        },
        pause_stays,
        normal_steps,
        forward_skips,
        large_jumps,
        rewinds,
    };

    AlignOutput {
        spans,
        span_alignments,
        anchors,
        stats,
    }
}

#[inline]
pub(crate) fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}
