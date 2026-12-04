use serde::{Deserialize, Serialize};

/// 剧情台词库中的一条有序台词。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoryLine {
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub chapter_id: String,
    #[serde(default)]
    pub chapter_name: String,
    pub story_id: String,
    #[serde(default)]
    pub story_code: String,
    #[serde(default)]
    pub story_name: String,
    #[serde(default)]
    pub avg_tag: String,
    pub line_index: usize,
    #[serde(default)]
    pub speaker: String,
    pub text: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub raw_id: Option<serde_json::Value>,
}

fn default_kind() -> String {
    "dialogue".to_string()
}

/// 视频 ROI OCR 产出的单帧文本记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrFrame {
    pub t_ms: u64,
    #[serde(default)]
    pub speaker: String,
    pub text: String,
    #[serde(default)]
    pub conf: f64,
    #[serde(default)]
    pub frame_idx: Option<usize>,
}

/// 连续高相似 OCR 帧合并后的文本跨度（消解打字机逐字弹出动画）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrSpan {
    pub span_idx: usize,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub speaker: String,
    pub text: String,
    pub avg_conf: f64,
    pub frame_count: usize,
}

/// 对齐结果：视频中的一段区间映射到台词库中的某一句。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignedAnchor {
    pub anchor_idx: usize,
    pub story_id: String,
    pub line_index: usize,
    pub global_line_idx: usize,
    pub visit_index: usize,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub similarity: f64,
    pub span_count: usize,
    pub speaker: String,
    pub ref_text: String,
    pub ocr_text: String,
    #[serde(default)]
    pub transition: String,
}

/// 逐 span 对齐明细（用于调试与诊断）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpanAlignment {
    pub span_idx: usize,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub ocr_text: String,
    pub ocr_speaker: String,
    pub matched: Option<MatchedLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchedLine {
    pub global_line_idx: usize,
    pub story_id: String,
    pub line_index: usize,
    pub similarity: f64,
    pub transition: String,
}

/// B 站原始弹幕 JSONL（字段与 B 站分段弹幕接口一致）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BiliDanmaku {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub id_str: Option<String>,
    /// Protobuf3 在 0ms 处会省略字段 2，因此默认 0。
    #[serde(default)]
    pub progress_ms: u64,
    #[serde(default = "default_mode")]
    pub mode: u32,
    #[serde(default = "default_fontsize")]
    pub fontsize: u32,
    #[serde(default = "default_color")]
    pub color: u32,
    #[serde(default)]
    pub mid_hash: String,
    pub content: String,
    #[serde(default)]
    pub ctime: u64,
    #[serde(default)]
    pub weight: u32,
    #[serde(default)]
    pub pool: u32,
}

fn default_mode() -> u32 {
    1
}
fn default_fontsize() -> u32 {
    25
}
fn default_color() -> u32 {
    0xFFFFFF
}

impl BiliDanmaku {
    pub fn stable_id(&self) -> String {
        if let Some(s) = &self.id_str {
            if !s.is_empty() {
                return s.clone();
            }
        }
        if let Some(id) = self.id {
            return id.to_string();
        }
        format!("{}:{}:{}", self.progress_ms, self.mid_hash, self.content)
    }
}

/// 固定弹幕轨 JSONL 记录（单视频换算 & 多视频聚合共用 schema，便于后续对到 W2 内容包）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixedDanmakuRecord {
    pub story_id: String,
    pub line_index: usize,
    /// 相对该句台词锚点出现时刻的偏移毫秒数（>= 0）。
    pub offset_ms: u64,
    pub text: String,
    /// B 站弹幕模式：1/2/3 滚动，4 底部，5 顶部。
    pub mode: u32,
    /// RGB 24-bit 颜色整数（如 16777215 = 白色）。
    pub color: u32,
    pub fontsize: u32,
    /// 来源标识（如 `BV1eT421X7Nc#p1`）。
    pub source_id: String,
    /// 原视频弹幕发送时间（毫秒），便于核验与回溯。
    pub source_progress_ms: u64,
    /// 原弹幕唯一 ID（去重溯源）。
    pub source_dm_id: String,
    #[serde(default)]
    pub mid_hash: String,
    #[serde(default)]
    pub weight: u32,
    /// 多视频合并去重后，此条目代表的相似弹幕折叠计数（默认 1）。
    #[serde(default = "default_one")]
    pub merged_count: u32,
}

fn default_one() -> u32 {
    1
}

/// 对齐统计摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignStats {
    pub story_lines_total: usize,
    pub ocr_frames_total: usize,
    pub ocr_spans_total: usize,
    pub matched_spans: usize,
    pub null_spans: usize,
    pub aligned_anchors: usize,
    pub unique_story_lines_hit: usize,
    pub stories_hit: Vec<String>,
    pub mean_similarity: f64,
    pub pause_stays: usize,
    pub normal_steps: usize,
    pub forward_skips: usize,
    pub large_jumps: usize,
    pub rewinds: usize,
}

/// 单视频弹幕换算统计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapStats {
    pub source_id: String,
    pub raw_danmaku_total: usize,
    pub mapped_total: usize,
    pub dropped_before_first_anchor: usize,
    pub dropped_in_non_story_gap: usize,
    pub dropped_in_up_pause_tail: usize,
    pub clamped_in_up_pause_tail: usize,
    pub dropped_duplicate_id: usize,
    pub anchors_with_danmaku: usize,
}

/// 多视频合并统计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeStats {
    pub input_sources: Vec<String>,
    pub input_total: usize,
    pub dedup_exact_source_dm: usize,
    pub dedup_cross_video_window: usize,
    pub output_total: usize,
    pub unique_anchors_covered: usize,
    pub per_source_kept: std::collections::BTreeMap<String, usize>,
}
