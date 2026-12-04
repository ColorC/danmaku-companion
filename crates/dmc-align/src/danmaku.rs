use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::align::StoryIndex;
use crate::model::{AlignedAnchor, BiliDanmaku, FixedDanmakuRecord, MapStats, MergeStats};
use crate::normalize::normalize_danmaku_for_dedup;

/// UP 主长时间暂停解说时的尾段弹幕处理策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseTailPolicy {
    /// 超出该句台词反应窗口后的长停顿尾段弹幕直接丢弃（过滤纯解说吐槽弹幕）。
    Drop,
    /// 钳位到窗口上限（保留全部弹幕量但压缩时间）。
    Clamp,
}

/// 单视频弹幕换算配置。
#[derive(Debug, Clone)]
pub struct MapConfig {
    /// 某句台词消失后、下一句出现前，仍归属该句的最大衔接间隙（毫秒，处理对话框淡出/转场）。
    pub post_anchor_tail_ms: u64,
    /// 单句台词最长有效反应窗口（毫秒）。超过该时间的多余停留视作 UP 主暂停解说。
    pub max_anchor_offset_ms: u64,
    /// 根据台词字数估算的自然阅读下限窗口（基础毫秒 + 每字毫秒），不超过 `max_anchor_offset_ms`。
    pub base_reading_ms: u64,
    pub per_char_ms: u64,
    pub pause_policy: PauseTailPolicy,
    /// 当 UP 主回看同一句台词时，是否仅保留首次观看（visit_index == 0）的弹幕。
    pub first_visit_only: bool,
}

impl Default for MapConfig {
    fn default() -> Self {
        Self {
            post_anchor_tail_ms: 6_000,
            max_anchor_offset_ms: 15_000,
            base_reading_ms: 7_000,
            per_char_ms: 220,
            pause_policy: PauseTailPolicy::Drop,
            first_visit_only: false,
        }
    }
}

/// 把单个视频的原始弹幕按对齐锚点换算成 `(story_id, line_index, offset_ms)` 固定弹幕轨。
pub fn map_video_danmaku(
    anchors: &[AlignedAnchor],
    danmaku: &[BiliDanmaku],
    source_id: &str,
    cfg: &MapConfig,
) -> (Vec<FixedDanmakuRecord>, MapStats) {
    let mut sorted_anchors: Vec<&AlignedAnchor> = anchors
        .iter()
        .filter(|a| !cfg.first_visit_only || a.visit_index == 0)
        .collect();
    sorted_anchors.sort_by_key(|a| (a.t_start_ms, a.t_end_ms));

    let mut stats = MapStats {
        source_id: source_id.to_string(),
        raw_danmaku_total: danmaku.len(),
        mapped_total: 0,
        dropped_before_first_anchor: 0,
        dropped_in_non_story_gap: 0,
        dropped_in_up_pause_tail: 0,
        clamped_in_up_pause_tail: 0,
        dropped_duplicate_id: 0,
        anchors_with_danmaku: 0,
    };

    if sorted_anchors.is_empty() {
        stats.dropped_in_non_story_gap = danmaku.len();
        return (Vec::new(), stats);
    }

    // 预计算每条锚点在原视频里的覆盖终点（不超过下一条锚点起点，且最多向后延 post_anchor_tail_ms）
    let mut windows: Vec<(u64, u64, u64, &AlignedAnchor)> = Vec::with_capacity(sorted_anchors.len());
    for (i, a) in sorted_anchors.iter().enumerate() {
        let next_start = sorted_anchors
            .get(i + 1)
            .map(|n| n.t_start_ms)
            .unwrap_or(u64::MAX);
        // 锚点真实停留区间是 [t_start_ms, min(t_end_ms + post_anchor_tail_ms, next_start))
        let cov_end = a.t_end_ms.saturating_add(cfg.post_anchor_tail_ms).min(next_start);
        // 允许映射给该台词的最大 offset（防止 UP 主在一句台词上暂停聊 60 秒）
        let text_chars = a.ref_text.chars().count() as u64;
        let natural_limit = cfg
            .base_reading_ms
            .saturating_add(text_chars.saturating_mul(cfg.per_char_ms))
            .min(cfg.max_anchor_offset_ms);
        // 如果该锚点本身自然播放时长 <= max_anchor_offset_ms，则允许完整覆盖到 cov_end - t_start_ms；
        // 只有明显超时停留（超过 natural_limit）才按 UP 暂停策略截断或钳位。
        let actual_span = cov_end.saturating_sub(a.t_start_ms);
        let effective_limit = if actual_span <= cfg.max_anchor_offset_ms {
            actual_span
        } else {
            natural_limit
        };
        windows.push((a.t_start_ms, cov_end, effective_limit, a));
    }

    let first_start = windows[0].0;
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(danmaku.len());
    let mut hit_anchors: HashSet<usize> = HashSet::new();
    let mut out: Vec<FixedDanmakuRecord> = Vec::with_capacity(danmaku.len());

    for dm in danmaku {
        let dm_id = dm.stable_id();
        if !seen_ids.insert(dm_id.clone()) {
            stats.dropped_duplicate_id += 1;
            continue;
        }
        let t = dm.progress_ms;
        if t < first_start {
            stats.dropped_before_first_anchor += 1;
            continue;
        }

        // 二分查找最后一个 t_start_ms <= t 的锚点
        let pos = windows.partition_point(|w| w.0 <= t);
        if pos == 0 {
            stats.dropped_before_first_anchor += 1;
            continue;
        }
        let (t_start, cov_end, eff_limit, anchor) = windows[pos - 1];
        if t >= cov_end {
            // 落在两段剧情之间的战斗/切屏/黑屏长间隙里
            stats.dropped_in_non_story_gap += 1;
            continue;
        }

        let raw_offset = t - t_start;
        let offset_ms = if raw_offset > eff_limit {
            match cfg.pause_policy {
                PauseTailPolicy::Drop => {
                    stats.dropped_in_up_pause_tail += 1;
                    continue;
                }
                PauseTailPolicy::Clamp => {
                    stats.clamped_in_up_pause_tail += 1;
                    eff_limit
                }
            }
        } else {
            raw_offset
        };

        hit_anchors.insert(anchor.anchor_idx);
        out.push(FixedDanmakuRecord {
            story_id: anchor.story_id.clone(),
            line_index: anchor.line_index,
            offset_ms,
            text: dm.content.clone(),
            mode: dm.mode,
            color: dm.color,
            fontsize: dm.fontsize,
            source_id: source_id.to_string(),
            source_progress_ms: dm.progress_ms,
            source_dm_id: dm_id,
            mid_hash: dm.mid_hash.clone(),
            weight: dm.weight,
            merged_count: 1,
        });
    }

    stats.mapped_total = out.len();
    stats.anchors_with_danmaku = hit_anchors.len();
    (out, stats)
}

/// 多视频聚合与去重配置。
#[derive(Debug, Clone)]
pub struct MergeConfig {
    /// 同一 `(story_id, line_index)` 下，对归一化文本相同的跨视频弹幕进行去重的时间窗口（毫秒）。
    pub dedup_window_ms: u64,
    /// 同窗口内允许保留的最大相同归一化文本条数（跨视频合并时默认 1，保留不同表达、避免双源同字堆叠）。
    /// 注意：同一视频内不同用户刷屏默认保留，仅在跨视频或同用户重发时折叠（若 `dedup_within_same_source` 为 false）。
    pub max_same_text_in_window: usize,
    pub dedup_within_same_source: bool,
}

impl Default for MergeConfig {
    fn default() -> Self {
        Self {
            dedup_window_ms: 2_000,
            max_same_text_in_window: 1,
            dedup_within_same_source: false,
        }
    }
}

/// 合并多个视频的固定弹幕轨，按剧情台词顺序排序并去重。
pub fn merge_danmaku_tracks(
    index: &StoryIndex,
    tracks: &[Vec<FixedDanmakuRecord>],
    cfg: &MergeConfig,
) -> (Vec<FixedDanmakuRecord>, MergeStats) {
    let mut all: Vec<FixedDanmakuRecord> = Vec::new();
    let mut input_sources: Vec<String> = Vec::new();
    for tr in tracks {
        for rec in tr {
            if !input_sources.contains(&rec.source_id) {
                input_sources.push(rec.source_id.clone());
            }
            all.push(rec.clone());
        }
    }
    let input_total = all.len();

    // 按 (章节内 story 顺序, line_index, offset_ms, source_id, source_dm_id) 稳定排序
    all.sort_by(|a, b| {
        index
            .story_rank(&a.story_id)
            .cmp(&index.story_rank(&b.story_id))
            .then_with(|| a.story_id.cmp(&b.story_id))
            .then_with(|| a.line_index.cmp(&b.line_index))
            .then_with(|| a.offset_ms.cmp(&b.offset_ms))
            .then_with(|| a.source_id.cmp(&b.source_id))
            .then_with(|| a.source_dm_id.cmp(&b.source_dm_id))
    });

    let mut seen_source_dm: HashSet<(String, String)> = HashSet::with_capacity(all.len());
    // key = (story_id, line_index, norm_text) -> list of (offset_ms, out_idx, source_id, mid_hash)
    let mut recent: HashMap<(String, usize, String), Vec<(u64, usize, String, String)>> = HashMap::new();

    let mut out: Vec<FixedDanmakuRecord> = Vec::with_capacity(all.len());
    let mut dedup_exact_source_dm = 0usize;
    let mut dedup_cross_video_window = 0usize;

    for rec in all {
        if !seen_source_dm.insert((rec.source_id.clone(), rec.source_dm_id.clone())) {
            dedup_exact_source_dm += 1;
            continue;
        }

        let norm = normalize_danmaku_for_dedup(&rec.text);
        if norm.is_empty() {
            // 纯符号弹幕（如「？」、「……」）仍保留原样键
            out.push(rec);
            continue;
        }

        let key = (rec.story_id.clone(), rec.line_index, norm);
        let bucket = recent.entry(key).or_default();
        // 只保留窗口内的记录
        let min_t = rec.offset_ms.saturating_sub(cfg.dedup_window_ms);
        bucket.retain(|entry| entry.0 >= min_t);

        // 检查同用户重发或跨视频近重复
        let mut matched_idx: Option<usize> = None;
        let mut window_matches = 0usize;
        for entry in bucket.iter() {
            let same_user = !rec.mid_hash.is_empty() && entry.3 == rec.mid_hash;
            let cross_source = entry.2 != rec.source_id;
            if same_user || cross_source || cfg.dedup_within_same_source {
                window_matches += 1;
                if matched_idx.is_none() {
                    matched_idx = Some(entry.1);
                }
            }
        }

        if window_matches >= cfg.max_same_text_in_window {
            if let Some(oi) = matched_idx {
                out[oi].merged_count = out[oi].merged_count.saturating_add(rec.merged_count);
            }
            dedup_cross_video_window += 1;
            continue;
        }

        let out_idx = out.len();
        bucket.push((rec.offset_ms, out_idx, rec.source_id.clone(), rec.mid_hash.clone()));
        out.push(rec);
    }

    let mut unique_anchors: BTreeSet<(String, usize)> = BTreeSet::new();
    let mut per_source_kept: BTreeMap<String, usize> = BTreeMap::new();
    for rec in &out {
        unique_anchors.insert((rec.story_id.clone(), rec.line_index));
        *per_source_kept.entry(rec.source_id.clone()).or_insert(0) += 1;
    }

    let stats = MergeStats {
        input_sources,
        input_total,
        dedup_exact_source_dm,
        dedup_cross_video_window,
        output_total: out.len(),
        unique_anchors_covered: unique_anchors.len(),
        per_source_kept,
    };

    (out, stats)
}
