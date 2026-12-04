//! 剧情弹幕轨 → 目标视频时间轴的反向换算（「视频时间 ← 台词锚点 + 偏移」）。
//!
//! 固定弹幕轨按 `(story_id, line_index, offset_ms)` 存储，与任何视频的时间无关；每个视频另有一份
//! `dmc-align align` 产出的锚点表（视频时间 → 台词）。要把 A、B 两个来源视频的弹幕叠到目标视频 C
//! 上，只需在 C 的锚点表里找到同一句台词出现的时刻，再加上偏移。
//!
//! 需要处理的几类边界：
//! - **锚点之间插值**：C 的 OCR 偶尔漏掉一两句（召回约 95%），而来源视频在这些句上有弹幕。
//!   同一节内、相邻两个锚点之间缺的句子按台词序号线性插值出时刻，弹幕不丢。
//! - **换节**：相邻锚点属于不同 `story_id`（14-1 结束、战斗、14-2 开始）时不跨节插值，
//!   每句的覆盖窗口最多延到该句消失后 `tail_ms`，不会把上一节的弹幕拖进战斗画面。
//! - **UP 主长停顿截断**：C 的 UP 主在一句上停很久时，按原偏移放（读完台词的反应时间不变），
//!   不会把弹幕拉伸铺满停顿；偏移超过 `max_window_ms` 的条目直接截掉。
//!   反过来，来源视频停得久、C 点得快时，窗口后段的偏移按比例压进 C 的这一句之内，不串到下一句。
//! - **超出范围**：C 没覆盖到的台词（别的节、片头前）不返回。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// 锚点表里换算用到的最小字段集（兼容 `dmc-align align` 的 `.anchors.jsonl`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnchorPoint {
    pub story_id: String,
    pub line_index: usize,
    pub t_start_ms: u64,
    #[serde(default)]
    pub t_end_ms: u64,
    #[serde(default)]
    pub visit_index: usize,
}

/// 与视频时间无关的一条剧情弹幕（W4 固定弹幕轨或内容包条目归一后的形状）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoryDanmaku {
    pub story_id: String,
    pub line_index: usize,
    pub offset_ms: u64,
    pub text: String,
    pub mode: u32,
    pub color: u32,
    pub fontsize: u32,
    pub source_id: String,
    #[serde(default)]
    pub weight: u32,
    #[serde(default = "one")]
    pub merged_count: u32,
}

fn one() -> u32 {
    1
}

/// 换算到目标视频时间轴后的一条弹幕。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RetimedDanmaku {
    pub t_ms: u64,
    pub text: String,
    pub color: u32,
    pub mode: u32,
    pub fontsize: u32,
    pub source: String,
    pub weight: u32,
    pub merged_count: u32,
}

#[derive(Debug, Clone)]
pub struct RetimeConfig {
    /// 台词消失后仍算作该句的尾巴（毫秒），与 `MapConfig::post_anchor_tail_ms` 一致。
    pub tail_ms: u64,
    /// 单句最长反应窗口（毫秒），与 `MapConfig::max_anchor_offset_ms` 一致；超过的偏移视为 UP 停顿尾段。
    pub max_window_ms: u64,
    /// 来源窗口比目标窗口长时，前 `knee_frac` 部分按原偏移放，后段按比例压缩。
    pub knee_frac: f64,
    /// 同一节内两个相邻锚点相距不超过该值才插值缺失台词（毫秒）。
    pub interp_max_gap_ms: u64,
}

impl Default for RetimeConfig {
    fn default() -> Self {
        Self {
            tail_ms: 6_000,
            max_window_ms: 15_000,
            knee_frac: 0.6,
            interp_max_gap_ms: 30_000,
        }
    }
}

/// 某视频上一句台词的覆盖窗口。
#[derive(Debug, Clone, PartialEq)]
pub struct LineWindow {
    pub t_start_ms: u64,
    /// 可放弹幕的长度（毫秒，已按 `max_window_ms` 封顶）。
    pub len_ms: u64,
    pub interpolated: bool,
}

pub type LineKey = (String, usize);

/// 由锚点表构建「台词 → 视频内窗口」。`wanted` 给出需要插值补齐的台词集合（通常是弹幕轨里出现过的句子）；
/// 传 `None` 表示不插值。
pub fn build_line_windows(
    anchors: &[AnchorPoint],
    wanted: Option<&HashSet<LineKey>>,
    cfg: &RetimeConfig,
) -> HashMap<LineKey, LineWindow> {
    // 1) 按时间排序，同一句只保留首次出现（回看不重复放）。
    let mut sorted: Vec<&AnchorPoint> = anchors.iter().collect();
    sorted.sort_by_key(|a| (a.t_start_ms, a.visit_index, a.line_index));
    let mut seen: HashSet<LineKey> = HashSet::new();
    let mut points: Vec<(LineKey, u64, u64, bool)> = Vec::with_capacity(sorted.len());
    for a in sorted {
        let key = (a.story_id.clone(), a.line_index);
        if seen.insert(key.clone()) {
            points.push((key, a.t_start_ms, a.t_end_ms.max(a.t_start_ms), false));
        }
    }

    // 2) 同节相邻锚点之间插值缺失台词。
    if let Some(wanted) = wanted {
        let mut extra: Vec<(LineKey, u64, u64, bool)> = Vec::new();
        for pair in points.windows(2) {
            let (ka, ta, _, _) = &pair[0];
            let (kb, tb, _, _) = &pair[1];
            if ka.0 != kb.0 || kb.1 <= ka.1 + 1 || tb <= ta {
                continue;
            }
            if tb - ta > cfg.interp_max_gap_ms {
                continue;
            }
            let span_lines = (kb.1 - ka.1) as f64;
            for line in (ka.1 + 1)..kb.1 {
                let key = (ka.0.clone(), line);
                if !wanted.contains(&key) || seen.contains(&key) {
                    continue;
                }
                let frac = (line - ka.1) as f64 / span_lines;
                let t = ta + ((tb - ta) as f64 * frac).round() as u64;
                seen.insert(key.clone());
                extra.push((key, t, t, true));
            }
        }
        points.extend(extra);
        points.sort_by_key(|p| (p.1, p.0 .1));
    }

    // 3) 每句窗口：到下一句出现为止，最多延到消失后 tail_ms，再按 max_window_ms 封顶。
    let mut out = HashMap::with_capacity(points.len());
    for (i, (key, t_start, t_end, interpolated)) in points.iter().enumerate() {
        let next_start = points.get(i + 1).map(|p| p.1).unwrap_or(u64::MAX);
        let cov_end = t_end.saturating_add(cfg.tail_ms).min(next_start);
        let len = cov_end.saturating_sub(*t_start).min(cfg.max_window_ms);
        out.insert(
            key.clone(),
            LineWindow {
                t_start_ms: *t_start,
                len_ms: len,
                interpolated: *interpolated,
            },
        );
    }
    out
}

/// 把来源偏移映射到目标窗口内的偏移。
///
/// - 偏移落在目标窗口前 `knee_frac` 内、或来源窗口不比目标长：原样保留（反应时间不变）。
/// - 来源窗口更长：`[knee, src_len]` 线性压进 `[knee, dst_len)`，保证不越过下一句。
/// - 偏移超过 `max_window_ms`：返回 `None`（UP 停顿尾段，截掉）。
pub fn map_offset(offset_ms: u64, src_len_ms: u64, dst_len_ms: u64, cfg: &RetimeConfig) -> Option<u64> {
    if offset_ms > cfg.max_window_ms {
        return None;
    }
    if dst_len_ms == 0 {
        return Some(0);
    }
    let knee = (dst_len_ms as f64 * cfg.knee_frac).floor() as u64;
    let src_end = src_len_ms.max(offset_ms + 1);
    if offset_ms <= knee || src_end <= dst_len_ms {
        return Some(offset_ms.min(dst_len_ms.saturating_sub(1)));
    }
    let scaled = knee as f64
        + (offset_ms - knee) as f64 * (dst_len_ms - knee) as f64 / (src_end - knee) as f64;
    Some((scaled.floor() as u64).min(dst_len_ms.saturating_sub(1)))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RetimeStats {
    pub input_total: usize,
    pub output_total: usize,
    pub skipped_own_source: usize,
    pub skipped_line_not_in_target: usize,
    pub dropped_pause_tail: usize,
    pub compressed: usize,
    pub interpolated: usize,
    pub per_source: BTreeMap<String, usize>,
}

/// 把剧情弹幕换算到目标视频时间轴。
///
/// - `target_anchors`：目标视频的锚点表。
/// - `source_anchors`：来源视频 `source_id → 锚点表`，用于算来源窗口长度；缺失时按该来源在这句上的最大偏移估计。
/// - `exclude_source`：目标视频自己的 `source_id`（如 `BV1Km421H7J3#p1`），这些弹幕 B 站会自己显示，不重复返回。
pub fn retime_to_video(
    target_anchors: &[AnchorPoint],
    records: &[StoryDanmaku],
    source_anchors: &HashMap<String, Vec<AnchorPoint>>,
    exclude_source: Option<&str>,
    cfg: &RetimeConfig,
) -> (Vec<RetimedDanmaku>, RetimeStats) {
    let mut stats = RetimeStats {
        input_total: records.len(),
        ..Default::default()
    };

    let wanted: HashSet<LineKey> = records
        .iter()
        .map(|r| (r.story_id.clone(), r.line_index))
        .collect();
    let target_windows = build_line_windows(target_anchors, Some(&wanted), cfg);

    let source_windows: HashMap<&str, HashMap<LineKey, LineWindow>> = source_anchors
        .iter()
        .map(|(sid, anchors)| (sid.as_str(), build_line_windows(anchors, None, cfg)))
        .collect();

    // 没有来源锚点时的兜底：该来源在这句上的最大偏移。
    let mut fallback_src_len: HashMap<(&str, &str, usize), u64> = HashMap::new();
    for r in records.iter().filter(|r| r.offset_ms <= cfg.max_window_ms) {
        let e = fallback_src_len
            .entry((r.source_id.as_str(), r.story_id.as_str(), r.line_index))
            .or_insert(0);
        *e = (*e).max(r.offset_ms.saturating_add(1_000)).min(cfg.max_window_ms);
    }

    let mut out = Vec::with_capacity(records.len());
    for r in records {
        if exclude_source.is_some_and(|ex| ex.eq_ignore_ascii_case(&r.source_id)) {
            stats.skipped_own_source += 1;
            continue;
        }
        let key = (r.story_id.clone(), r.line_index);
        let Some(dst) = target_windows.get(&key) else {
            stats.skipped_line_not_in_target += 1;
            continue;
        };
        let src_len = source_windows
            .get(r.source_id.as_str())
            .and_then(|w| w.get(&key))
            .map(|w| w.len_ms)
            .unwrap_or_else(|| {
                fallback_src_len
                    .get(&(r.source_id.as_str(), r.story_id.as_str(), r.line_index))
                    .copied()
                    .unwrap_or(cfg.max_window_ms)
            });
        let Some(off) = map_offset(r.offset_ms, src_len, dst.len_ms, cfg) else {
            stats.dropped_pause_tail += 1;
            continue;
        };
        if off != r.offset_ms {
            stats.compressed += 1;
        }
        if dst.interpolated {
            stats.interpolated += 1;
        }
        *stats.per_source.entry(r.source_id.clone()).or_insert(0) += 1;
        out.push(RetimedDanmaku {
            t_ms: dst.t_start_ms + off,
            text: r.text.clone(),
            color: r.color,
            mode: r.mode,
            fontsize: r.fontsize,
            source: r.source_id.clone(),
            weight: r.weight,
            merged_count: r.merged_count.max(1),
        });
    }
    out.sort_by(|a, b| a.t_ms.cmp(&b.t_ms).then_with(|| a.source.cmp(&b.source)));
    stats.output_total = out.len();
    (out, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(story: &str, line: usize, t0: u64, t1: u64) -> AnchorPoint {
        AnchorPoint {
            story_id: story.into(),
            line_index: line,
            t_start_ms: t0,
            t_end_ms: t1,
            visit_index: 0,
        }
    }

    fn d(story: &str, line: usize, off: u64, src: &str, text: &str) -> StoryDanmaku {
        StoryDanmaku {
            story_id: story.into(),
            line_index: line,
            offset_ms: off,
            text: text.into(),
            mode: 1,
            color: 0xFFFFFF,
            fontsize: 25,
            source_id: src.into(),
            weight: 1,
            merged_count: 1,
        }
    }

    fn by_text(out: &[RetimedDanmaku], text: &str) -> u64 {
        out.iter().find(|x| x.text == text).unwrap_or_else(|| panic!("missing {text}")).t_ms
    }

    #[test]
    fn plain_offset_is_kept_when_target_window_is_long_enough() {
        let cfg = RetimeConfig::default();
        let target = vec![a("s1", 4, 54_000, 62_000), a("s1", 5, 65_000, 71_000)];
        let recs = vec![d("s1", 4, 937, "BVsrc#p1", "x"), d("s1", 5, 2_500, "BVsrc#p1", "y")];
        let (out, stats) = retime_to_video(&target, &recs, &HashMap::new(), None, &cfg);
        assert_eq!(by_text(&out, "x"), 54_937);
        assert_eq!(by_text(&out, "y"), 67_500);
        assert_eq!(stats.output_total, 2);
        assert_eq!(stats.compressed, 0);
    }

    #[test]
    fn missing_line_between_anchors_is_interpolated() {
        let cfg = RetimeConfig::default();
        // 目标视频 OCR 漏了第 6、7 句；第 5 句 10s，第 8 句 16s。
        let target = vec![a("s1", 5, 10_000, 10_500), a("s1", 8, 16_000, 17_000)];
        let recs = vec![
            d("s1", 6, 300, "BVsrc#p1", "six"),
            d("s1", 7, 300, "BVsrc#p1", "seven"),
        ];
        let (out, stats) = retime_to_video(&target, &recs, &HashMap::new(), None, &cfg);
        assert_eq!(by_text(&out, "six"), 12_300);
        assert_eq!(by_text(&out, "seven"), 14_300);
        assert_eq!(stats.interpolated, 2);
        // 插值出的第 6 句让第 5 句的窗口在 12s 收口。
        let w = build_line_windows(&target, Some(&[("s1".to_string(), 6usize)].into_iter().collect()), &cfg);
        assert_eq!(w[&("s1".to_string(), 5)].len_ms, 2_000);
        assert!(w[&("s1".to_string(), 6)].interpolated);
    }

    #[test]
    fn no_interpolation_across_story_change_or_large_gap() {
        let cfg = RetimeConfig::default();
        // 14-1 最后一句（第 9 句）之后是战斗，然后 14-2 第 2 句；不同节之间不插值。
        let target = vec![
            a("s1", 8, 100_000, 101_000),
            a("s1", 9, 102_000, 104_000),
            a("s2", 2, 400_000, 401_000),
            // 同一节但相隔 5 分钟（中间是战斗）：也不插值。
            a("s2", 9, 700_000, 701_000),
        ];
        let recs = vec![
            d("s1", 10, 200, "BVsrc#p1", "s1-10"),
            d("s2", 1, 200, "BVsrc#p1", "s2-1"),
            d("s2", 5, 200, "BVsrc#p1", "s2-5"),
            // 上一节最后一句：偏移接近「消失后 6s」的尾巴，被压在窗口内，不会拖进战斗。
            d("s1", 9, 7_900, "BVsrc#p1", "late"),
            d("s2", 2, 500, "BVsrc#p1", "s2-2"),
        ];
        let (out, stats) = retime_to_video(&target, &recs, &HashMap::new(), None, &cfg);
        assert_eq!(stats.skipped_line_not_in_target, 3);
        assert_eq!(by_text(&out, "s2-2"), 400_500);
        let late = by_text(&out, "late");
        assert!(late >= 102_000 && late < 110_000, "late={late}");
    }

    #[test]
    fn target_long_pause_keeps_reaction_offsets_and_tail_is_cut() {
        let cfg = RetimeConfig::default();
        // 目标 UP 在第 3 句停了 60 秒聊天。
        let target = vec![a("s1", 3, 30_000, 90_000), a("s1", 4, 91_000, 93_000)];
        let recs = vec![
            d("s1", 3, 1_200, "BVsrc#p1", "early"),
            d("s1", 3, 14_000, "BVsrc#p1", "mid"),
            // 来源轨里超出 15s 窗口的尾段（理论上 W4 已截，这里兜底）。
            d("s1", 3, 40_000, "BVsrc#p1", "tail"),
        ];
        let (out, stats) = retime_to_video(&target, &recs, &HashMap::new(), None, &cfg);
        assert_eq!(by_text(&out, "early"), 31_200);
        assert_eq!(by_text(&out, "mid"), 44_000);
        assert!(out.iter().all(|x| x.t_ms < 30_000 + cfg.max_window_ms));
        assert_eq!(stats.dropped_pause_tail, 1);
        assert!(!out.iter().any(|x| x.text == "tail"));
    }

    #[test]
    fn source_pause_is_compressed_into_fast_target_window() {
        let cfg = RetimeConfig::default();
        // 来源 UP 在第 3 句停了很久（窗口 15s），目标视频 3 秒后就点到第 4 句。
        let target = vec![a("s1", 3, 10_000, 11_000), a("s1", 4, 13_000, 14_000)];
        let mut src = HashMap::new();
        src.insert(
            "BVsrc#p1".to_string(),
            vec![a("s1", 3, 50_000, 70_000), a("s1", 4, 80_000, 81_000)],
        );
        let recs = vec![
            d("s1", 3, 800, "BVsrc#p1", "react"),
            d("s1", 3, 9_000, "BVsrc#p1", "chat"),
            d("s1", 3, 14_900, "BVsrc#p1", "end"),
        ];
        let (out, stats) = retime_to_video(&target, &recs, &src, None, &cfg);
        assert_eq!(by_text(&out, "react"), 10_800);
        let chat = by_text(&out, "chat");
        let end = by_text(&out, "end");
        assert!(chat > 10_800 && chat < 13_000, "chat={chat}");
        assert!(end >= chat && end < 13_000, "end={end}");
        assert_eq!(stats.compressed, 2);
    }

    #[test]
    fn own_source_and_out_of_range_lines_are_excluded() {
        let cfg = RetimeConfig::default();
        let target = vec![a("s1", 1, 5_000, 6_000)];
        let recs = vec![
            d("s1", 1, 100, "BVme#p1", "mine"),
            d("s1", 1, 200, "BVother#p1", "theirs"),
            d("s1", 99, 200, "BVother#p1", "far"),
            d("s9", 1, 200, "BVother#p1", "other-story"),
        ];
        let (out, stats) = retime_to_video(&target, &recs, &HashMap::new(), Some("bvme#p1"), &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "theirs");
        assert_eq!(out[0].t_ms, 5_200);
        assert_eq!(stats.skipped_own_source, 1);
        assert_eq!(stats.skipped_line_not_in_target, 2);
        assert_eq!(stats.per_source.get("BVother#p1"), Some(&1));
    }

    #[test]
    fn revisited_line_only_plays_on_first_visit() {
        let cfg = RetimeConfig::default();
        let mut back = a("s1", 2, 50_000, 52_000);
        back.visit_index = 1;
        let target = vec![a("s1", 2, 10_000, 12_000), a("s1", 3, 14_000, 15_000), back];
        let recs = vec![d("s1", 2, 500, "BVsrc#p1", "x")];
        let (out, _) = retime_to_video(&target, &recs, &HashMap::new(), None, &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].t_ms, 10_500);
    }

    #[test]
    fn map_offset_is_monotonic_and_bounded() {
        let cfg = RetimeConfig::default();
        let mut prev = 0;
        for off in (0..=15_000).step_by(250) {
            let m = map_offset(off, 15_000, 4_000, &cfg).unwrap();
            assert!(m >= prev, "non-monotonic at {off}");
            assert!(m < 4_000);
            prev = m;
        }
        assert_eq!(map_offset(15_001, 15_000, 4_000, &cfg), None);
    }
}
