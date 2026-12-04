//! Heat-ranked, duplicate-merging, strictly non-overlapping danmaku & sticker scheduler.
//!
//! Pure CPU state machine decoupled from GPU rendering so the exact runtime scheduling logic
//! can be deterministically verified against real burst workloads in unit tests.

use std::collections::HashMap;
use std::path::PathBuf;

use dmc_core::{Corner, DanmakuAction, DanmakuMode, ImageAction, ImagePlacement};

use crate::dedup::{are_similar, format_merged_text, normalize_for_dedup, strip_count_suffix};
use crate::layout::{ItemKind, LaneAllocator, LanePlacement, LayoutSettings, OverflowPolicy, TrackedItem};

/// Maximum number of waiting danmaku buffered during extreme bursts.
const MAX_PENDING_DANMAKU: usize = 128;
/// Window (seconds) for merging incoming duplicates into pending items.
const PENDING_MERGE_WINDOW_SECS: f64 = 6.0;
/// Window (seconds) for absorbing incoming duplicates into already-visible danmaku.
const ACTIVE_MERGE_WINDOW_SECS: f64 = 5.0;

/// Heat & validity metadata attached to a danmaku spawn request.
#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuMeta {
    /// W4 cross-video merged duplicate count (`>= 1`).
    pub merged_count: u32,
    /// Bilibili danmaku quality/weight (`1..=11`, default `5`).
    pub weight: u32,
    /// Trigger rule priority (fixed story danmaku = 0, formulaic rules typically > 0).
    pub priority: i32,
    /// Max allowed deferral seconds bounded by story anchor validity.
    /// `None` falls back to `LayoutSettings::max_defer_secs`.
    pub max_delay_secs: Option<f64>,
    /// Optional anchor/rule identifier for diagnostics.
    pub anchor_id: Option<String>,
}

impl Default for DanmakuMeta {
    fn default() -> Self {
        Self {
            merged_count: 1,
            weight: 5,
            priority: 0,
            max_delay_secs: None,
            anchor_id: None,
        }
    }
}

/// Compute deterministic heat score combining rule priority, W4 `merged_count`,
/// live exact/near-duplicate `repeat_count`, and Bilibili `weight`.
pub fn compute_heat_score(priority: i32, merged_count: u32, repeat_count: u32, weight: u32) -> f64 {
    let priority_boost = f64::from(priority.max(0)) * 2.5;
    let total_count = repeat_count.max(merged_count).max(1) as f64;
    let repeat_score = (total_count - 1.0) * 18.0 / (1.0 + 0.15 * (total_count - 1.0))
        + (merged_count.saturating_sub(1) as f64) * 6.0;
    let weight_score = f64::from(weight.clamp(1, 15)) * 1.5;
    priority_boost + repeat_score + weight_score
}

/// Measured text layout box returned by the renderer (or mock measurer in tests).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasuredText {
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
}

/// Concrete visual commands emitted by [`DanmakuScheduler`] for the GPU renderer.
#[derive(Debug, Clone)]
pub enum SchedulerEvent {
    SpawnDanmaku {
        id: u64,
        text: String,
        action: DanmakuAction,
        font_size: f32,
        placement: LanePlacement,
        width: f32,
        height: f32,
    },
    UpdateDanmaku {
        id: u64,
        text: String,
        font_size: f32,
        placement: LanePlacement,
        width: f32,
        height: f32,
    },
    SpawnImage {
        id: u64,
        action: ImageAction,
        resolved_path: PathBuf,
        placement: LanePlacement,
        width: f32,
        height: f32,
    },
}

/// Live counters useful for telemetry, settings UI, and regression checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    pub total_submitted: u64,
    pub total_spawned: u64,
    pub total_merged: u64,
    pub total_live_upgraded: u64,
    pub total_deferred_spawned: u64,
    pub total_dropped_expired: u64,
    pub total_dropped_strict: u64,
    pub total_dropped_queue_full: u64,
    pub active_danmaku: usize,
    pub active_images: usize,
    pub pending_danmaku: usize,
    pub pending_images: usize,
}

struct PendingDanmaku {
    seq: u64,
    base_text: String,
    display_text: String,
    norm_text: String,
    action: DanmakuAction,
    meta: DanmakuMeta,
    repeat_count: u32,
    arrival_time: f64,
    valid_until: f64,
    measured: MeasuredText,
}

impl PendingDanmaku {
    fn heat(&self) -> f64 {
        compute_heat_score(
            self.meta.priority,
            self.meta.merged_count,
            self.repeat_count,
            self.meta.weight,
        )
    }
}

struct ActiveDanmakuRecord {
    base_text: String,
    norm_text: String,
    repeat_count: u32,
    spawn_time: f64,
    mode: DanmakuMode,
    base_font_size: f32,
}

struct PendingImage {
    action: ImageAction,
    resolved_path: PathBuf,
    width: f32,
    height: f32,
    valid_until: f64,
}

/// Coordinates duplicate merging, heat prioritization, bounded deferral, and
/// strictly non-overlapping placement for both text danmaku and image stickers.
pub struct DanmakuScheduler {
    allocator: LaneAllocator,
    pending_danmaku: Vec<PendingDanmaku>,
    pending_images: Vec<PendingImage>,
    active_text_meta: HashMap<u64, ActiveDanmakuRecord>,
    seq: u64,
    stats: SchedulerStats,
}

impl DanmakuScheduler {
    pub fn new(viewport_w: f32, viewport_h: f32) -> Self {
        Self {
            allocator: LaneAllocator::new(viewport_w, viewport_h),
            pending_danmaku: Vec::with_capacity(64),
            pending_images: Vec::with_capacity(8),
            active_text_meta: HashMap::with_capacity(64),
            seq: 0,
            stats: SchedulerStats::default(),
        }
    }

    pub fn viewport_size(&self) -> (f32, f32) {
        self.allocator.viewport_size()
    }

    pub fn resize(&mut self, viewport_w: f32, viewport_h: f32) {
        self.allocator.resize(viewport_w, viewport_h);
        self.active_text_meta.clear();
        // Keep pending items? Better to clear stale placements while keeping pending valid items
        // or re-measure on next flush; clear active only so pending items adapt to new viewport.
    }

    pub fn clear(&mut self) {
        self.allocator.clear();
        self.pending_danmaku.clear();
        self.pending_images.clear();
        self.active_text_meta.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending_danmaku.is_empty() || !self.pending_images.is_empty()
    }

    pub fn adaptive_max_visible(&self, settings: &LayoutSettings) -> usize {
        self.allocator.adaptive_max_visible(settings)
    }

    pub fn effective_max_visible(&self, settings: &LayoutSettings) -> usize {
        self.allocator.effective_max_visible(settings)
    }

    pub fn active_items(&self) -> &[TrackedItem] {
        self.allocator.active_items()
    }

    pub fn stats(&self, now: f64) -> SchedulerStats {
        let mut s = self.stats;
        s.active_danmaku = self.allocator.active_text_count(now);
        s.active_images = self.allocator.active_image_count(now);
        s.pending_danmaku = self.pending_danmaku.len();
        s.pending_images = self.pending_images.len();
        s
    }

    pub fn prune_expired(&mut self, now: f64) {
        self.allocator.prune_expired(now);
        let active_ids: Vec<u64> = self.allocator.active_items().iter().map(|i| i.id).collect();
        self.active_text_meta
            .retain(|id, _| active_ids.binary_search(id).is_ok() || active_ids.contains(id));
    }

    /// Submit a danmaku action into the scheduler (handles duplicate merging immediately
    /// and buffers for heat-ranked admission on `flush`).
    pub fn enqueue_danmaku<F>(
        &mut self,
        action: DanmakuAction,
        meta: DanmakuMeta,
        now: f64,
        settings: &LayoutSettings,
        mut measure: F,
    ) -> Vec<SchedulerEvent>
    where
        F: FnMut(&str, f32, DanmakuMode) -> MeasuredText,
    {
        let mut events = Vec::new();
        let trimmed = action.text.trim();
        if trimmed.is_empty() {
            return events;
        }

        // Respect mode toggles upfront.
        let effective_mode = if settings.placement_area == crate::layout::PlacementArea::Sidebar {
            DanmakuMode::Sidebar
        } else {
            action.mode
        };
        match effective_mode {
            DanmakuMode::Scroll if !settings.allow_scroll => return events,
            DanmakuMode::Top if !settings.allow_top => return events,
            DanmakuMode::Bottom if !settings.allow_bottom => return events,
            _ => {}
        }

        self.prune_expired(now);
        self.stats.total_submitted += 1;

        let incoming_count = meta.merged_count.max(1);
        let base_text = strip_count_suffix(trimmed).to_owned();
        let norm_text = normalize_for_dedup(&base_text);

        let max_delay = if settings.overflow.allows_defer() {
            meta.max_delay_secs
                .unwrap_or(settings.max_defer_secs)
                .clamp(0.0, 5.0)
        } else {
            0.0
        };
        let valid_until = now + max_delay;

        if settings.merge_duplicates && !norm_text.is_empty() {
            // 1. Try merging with a pending candidate first.
            if let Some(p) = self.pending_danmaku.iter_mut().find(|cand| {
                (now - cand.arrival_time).abs() <= PENDING_MERGE_WINDOW_SECS
                    && are_similar(&cand.norm_text, &norm_text)
            }) {
                p.repeat_count = p.repeat_count.saturating_add(incoming_count);
                p.meta.merged_count = p.meta.merged_count.max(meta.merged_count);
                if meta.weight > p.meta.weight {
                    p.meta.weight = meta.weight;
                    // Prefer higher-weight representative phrasing when shorter/clean.
                    if base_text.chars().count() <= p.base_text.chars().count() + 4 {
                        p.base_text = base_text;
                    }
                }
                p.meta.priority = p.meta.priority.max(meta.priority);
                p.valid_until = p.valid_until.max(valid_until);
                p.display_text = format_merged_text(&p.base_text, p.repeat_count);
                p.measured = measure(&p.display_text, p.action.font_size, p.action.mode);
                self.stats.total_merged += 1;
                return events;
            }

            // 2. Try absorbing into an already-visible active danmaku spawned recently.
            let matched_active_id = self
                .active_text_meta
                .iter()
                .filter(|(_, rec)| {
                    now - rec.spawn_time <= ACTIVE_MERGE_WINDOW_SECS
                        && are_similar(&rec.norm_text, &norm_text)
                })
                .max_by(|(_, a), (_, b)| a.spawn_time.total_cmp(&b.spawn_time))
                .map(|(&id, _)| id);

            if let Some(active_id) = matched_active_id {
                self.stats.total_merged += 1;
                if let Some(rec) = self.active_text_meta.get_mut(&active_id) {
                    rec.repeat_count = rec.repeat_count.saturating_add(incoming_count);
                    let updated_text = format_merged_text(&rec.base_text, rec.repeat_count);
                    let m = measure(&updated_text, rec.base_font_size, rec.mode);
                    if let Some(new_placement) =
                        self.allocator
                            .try_resize_active(active_id, now, m.width, m.height, settings)
                    {
                        self.stats.total_live_upgraded += 1;
                        events.push(SchedulerEvent::UpdateDanmaku {
                            id: active_id,
                            text: updated_text,
                            font_size: m.font_size,
                            placement: new_placement,
                            width: m.width,
                            height: m.height,
                        });
                    }
                }
                return events;
            }
        }

        let display_text = format_merged_text(&base_text, incoming_count);
        let measured = measure(&display_text, action.font_size, action.mode);

        self.seq += 1;
        let item = PendingDanmaku {
            seq: self.seq,
            base_text,
            display_text,
            norm_text,
            action,
            meta,
            repeat_count: incoming_count,
            arrival_time: now,
            valid_until,
            measured,
        };

        if self.pending_danmaku.len() >= MAX_PENDING_DANMAKU {
            // Evict the lowest-heat item if the incoming item is hotter (else drop incoming).
            if let Some((worst_idx, worst)) =
                self.pending_danmaku
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        a.heat()
                            .total_cmp(&b.heat())
                            .then_with(|| a.arrival_time.total_cmp(&b.arrival_time))
                    })
            {
                if item.heat() > worst.heat() {
                    self.pending_danmaku.swap_remove(worst_idx);
                    self.pending_danmaku.push(item);
                }
                self.stats.total_dropped_queue_full += 1;
            }
        } else {
            self.pending_danmaku.push(item);
        }

        events
    }

    /// Enqueue an image sticker for strictly non-overlapping placement (mutually avoiding text).
    pub fn enqueue_image(
        &mut self,
        action: ImageAction,
        resolved_path: PathBuf,
        width: f32,
        height: f32,
        now: f64,
        settings: &LayoutSettings,
    ) {
        self.prune_expired(now);
        let max_delay = if settings.overflow.allows_defer() {
            (action.duration_secs * 0.5)
                .min(settings.max_defer_secs)
                .clamp(0.0, 3.0)
        } else {
            0.0
        };
        self.pending_images.push(PendingImage {
            action,
            resolved_path,
            width: width.max(16.0),
            height: height.max(16.0),
            valid_until: now + max_delay,
        });
    }

    /// Admit as many pending images and highest-heat pending danmaku as can fit cleanly
    /// at timestamp `now` without ANY bounding-box intersection.
    pub fn flush(&mut self, now: f64, settings: &LayoutSettings) -> Vec<SchedulerEvent> {
        self.prune_expired(now);
        let mut events = Vec::new();

        // 1. Place pending image stickers first so text danmaku immediately avoid their lanes/regions.
        let mut remaining_images = Vec::with_capacity(self.pending_images.len());
        let pending_imgs = std::mem::take(&mut self.pending_images);
        for img in pending_imgs {
            if now > img.valid_until + 1e-6 {
                self.stats.total_dropped_expired += 1;
                continue;
            }
            if let Some(tracked) = self.try_allocate_image(&img, now, settings) {
                events.push(SchedulerEvent::SpawnImage {
                    id: tracked.id,
                    action: img.action,
                    resolved_path: img.resolved_path,
                    placement: tracked.placement,
                    width: tracked.width,
                    height: tracked.height,
                });
            } else if settings.overflow.allows_defer() && now < img.valid_until - 1e-6 {
                remaining_images.push(img);
            } else if settings.overflow == OverflowPolicy::Strict {
                self.stats.total_dropped_strict += 1;
            } else {
                self.stats.total_dropped_expired += 1;
            }
        }
        self.pending_images = remaining_images;

        // 2. Drop expired pending danmaku before ranking.
        let before_prune = self.pending_danmaku.len();
        self.pending_danmaku
            .retain(|cand| now <= cand.valid_until + 1e-6);
        self.stats.total_dropped_expired +=
            (before_prune - self.pending_danmaku.len()) as u64;

        if self.pending_danmaku.is_empty() {
            return events;
        }

        // 3. Rank waiting danmaku by heat descending, then earlier arrival, then FIFO seq.
        self.pending_danmaku.sort_by(|a, b| {
            b.heat()
                .total_cmp(&a.heat())
                .then_with(|| a.arrival_time.total_cmp(&b.arrival_time))
                .then_with(|| a.seq.cmp(&b.seq))
        });

        let mut remaining_danmaku = Vec::with_capacity(self.pending_danmaku.len());
        let pending = std::mem::take(&mut self.pending_danmaku);
        let max_vis = self.allocator.effective_max_visible(settings);

        for cand in pending {
            let can_try = self.allocator.active_text_count(now) < max_vis;
            let placed = if can_try {
                self.allocator.allocate_item(
                    ItemKind::Text,
                    cand.action.mode,
                    now,
                    cand.measured.width,
                    cand.measured.height,
                    cand.action.duration_secs,
                    settings,
                )
            } else {
                None
            };

            if let Some(tracked) = placed {
                self.stats.total_spawned += 1;
                if now - cand.arrival_time > 0.02 {
                    self.stats.total_deferred_spawned += 1;
                }
                self.active_text_meta.insert(
                    tracked.id,
                    ActiveDanmakuRecord {
                        base_text: cand.base_text,
                        norm_text: cand.norm_text,
                        repeat_count: cand.repeat_count,
                        spawn_time: now,
                        mode: tracked.placement.mode,
                        base_font_size: cand.action.font_size,
                    },
                );
                events.push(SchedulerEvent::SpawnDanmaku {
                    id: tracked.id,
                    text: cand.display_text,
                    action: cand.action,
                    font_size: cand.measured.font_size,
                    placement: tracked.placement,
                    width: tracked.width,
                    height: tracked.height,
                });
            } else if settings.overflow.allows_defer() && now < cand.valid_until - 1e-6 {
                remaining_danmaku.push(cand);
            } else if settings.overflow == OverflowPolicy::Strict {
                self.stats.total_dropped_strict += 1;
            } else {
                self.stats.total_dropped_expired += 1;
            }
        }

        self.pending_danmaku = remaining_danmaku;
        events
    }

    fn try_allocate_image(
        &mut self,
        img: &PendingImage,
        now: f64,
        settings: &LayoutSettings,
    ) -> Option<TrackedItem> {
        let (vp_w, vp_h) = self.allocator.viewport_size();
        let dur = img.action.duration_secs.max(0.3);
        match img.action.placement {
            ImagePlacement::Scroll => self.allocator.allocate_item(
                ItemKind::Image,
                DanmakuMode::Scroll,
                now,
                img.width,
                img.height,
                Some(dur),
                settings,
            ),
            ImagePlacement::Top => self.allocator.allocate_item(
                ItemKind::Image,
                DanmakuMode::Top,
                now,
                img.width,
                img.height,
                Some(dur),
                settings,
            ),
            ImagePlacement::Bottom => self.allocator.allocate_item(
                ItemKind::Image,
                DanmakuMode::Bottom,
                now,
                img.width,
                img.height,
                Some(dur),
                settings,
            ),
            ImagePlacement::Corner { corner, margin_px } => {
                let m = margin_px.max(16.0);
                let (nx, ny, prefer_upward) = match corner {
                    Corner::TopLeft => (m, m, false),
                    Corner::TopRight => ((vp_w - img.width - m).max(m), m, false),
                    Corner::BottomLeft => (m, (vp_h - img.height - m).max(m), true),
                    Corner::BottomRight => (
                        (vp_w - img.width - m).max(m),
                        (vp_h - img.height - m).max(m),
                        true,
                    ),
                    Corner::Center => (
                        ((vp_w - img.width) * 0.5).max(8.0),
                        ((vp_h - img.height) * 0.5).max(8.0),
                        false,
                    ),
                };
                self.allocator.allocate_static_rect(
                    ItemKind::Image,
                    nx,
                    ny,
                    img.width,
                    img.height,
                    now,
                    dur,
                    prefer_upward,
                    settings,
                )
            }
            ImagePlacement::Normalized { x, y } => {
                let nx = (x.clamp(0.0, 1.0) * vp_w - img.width * 0.5)
                    .clamp(8.0, (vp_w - img.width - 8.0).max(8.0));
                let ny = (y.clamp(0.0, 1.0) * vp_h - img.height * 0.5)
                    .clamp(8.0, (vp_h - img.height - 8.0).max(8.0));
                let prefer_upward = y > 0.5;
                self.allocator.allocate_static_rect(
                    ItemKind::Image,
                    nx,
                    ny,
                    img.width,
                    img.height,
                    now,
                    dur,
                    prefer_upward,
                    settings,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{BoundingBox, PlacementArea};
    use dmc_core::RgbaColor;

    fn mock_measure(text: &str, font_size: f32, mode: DanmakuMode, vp_w: f32) -> MeasuredText {
        let mut fs = font_size.clamp(14.0, 72.0);
        let calc_w = |s: &str, size: f32| -> f32 {
            s.chars()
                .map(|c| if c.is_ascii() { size * 0.58 } else { size * 1.02 })
                .sum::<f32>()
        };
        let mut w = calc_w(text, fs);
        if matches!(mode, DanmakuMode::Top | DanmakuMode::Bottom) && w > vp_w * 0.90 && w > 1.0 {
            fs = (fs * (vp_w * 0.90 / w)).max(14.0);
            w = calc_w(text, fs);
        }
        let lh = (fs * 1.28).ceil();
        MeasuredText {
            width: (w + 8.0).max(24.0),
            height: lh,
            font_size: fs,
        }
    }

    #[derive(Clone)]
    struct LiveVisual {
        id: u64,
        kind: ItemKind,
        text: String,
        placement: LanePlacement,
        width: f32,
        height: f32,
    }

    impl LiveVisual {
        fn bbox_at(&self, t: f64) -> BoundingBox {
            BoundingBox {
                x: self.placement.x_at(t),
                y: self.placement.y,
                width: self.width,
                height: self.height,
            }
        }
        fn is_active_at(&self, t: f64) -> bool {
            t >= self.placement.start_time && t < self.placement.start_time + self.placement.duration
        }
    }

    /// Real 3-second 60-danmaku climax burst from W5b (arknights 14-1 lines #190/#191,
    /// `video_s` ~696.0s..699.0s) with realistic Bilibili weights, modes, and duplicate reactions.
    fn w5b_60_danmaku_burst() -> Vec<(f64, DanmakuMode, u32, u32, &'static str)> {
        vec![
            (0.00, DanmakuMode::Scroll, 9, 1, "超时空自爆卡车"),
            (0.04, DanmakuMode::Top, 9, 1, "HBK08:盖凌波零！！"),
            (0.08, DanmakuMode::Top, 11, 1, "天降齐柏林，输出靠引擎（）"),
            (0.12, DanmakuMode::Top, 11, 1, "异格W模组：祖宗发射器！！"),
            (0.16, DanmakuMode::Top, 9, 1, "巨兽：你个小可爱…"),
            (0.19, DanmakuMode::Top, 1, 1, "自爆小车:斯巴拉西~~!热量冲击准备启动!"),
            (0.22, DanmakuMode::Scroll, 9, 1, "我叫磁力棒"),
            (0.26, DanmakuMode::Scroll, 2, 1, "五角大厦："),
            (0.31, DanmakuMode::Scroll, 1, 1, "巨兽（丽丽脸）：“哎呀……我*你*的”"),
            (0.35, DanmakuMode::Scroll, 9, 1, "巨兽是讲折中的，当w想拿它当炸弹时，它就会同意w轰炸机的要求了"),
            (0.41, DanmakuMode::Scroll, 2, 1, "菲林，菲林，菲林"),
            (0.46, DanmakuMode::Scroll, 9, 1, "巨兽表示我没意见"),
            (0.50, DanmakuMode::Scroll, 2, 1, "神风特攻"),
            (0.55, DanmakuMode::Scroll, 1, 1, "w稳定发挥"),
            (0.58, DanmakuMode::Scroll, 1, 1, "祖宗，发射！"),
            (0.64, DanmakuMode::Scroll, 3, 1, "什么双子塔"),
            (0.66, DanmakuMode::Top, 10, 1, "谁家超时空磁力棒（）"),
            (0.72, DanmakuMode::Top, 9, 1, "我方戰爭巨獸已部署"),
            (0.77, DanmakuMode::Top, 9, 1, "什么齐柏林飞艇"),
            (0.79, DanmakuMode::Scroll, 9, 1, "巨兽：我当炸弹，真的假的？"),
            (0.84, DanmakuMode::Scroll, 9, 1, "神风特工队"),
            (0.90, DanmakuMode::Scroll, 1, 1, "祖宗：你这还不是最狠的"),
            (0.95, DanmakuMode::Scroll, 1, 1, "祖宗发射器！"),
            (0.96, DanmakuMode::Scroll, 3, 1, "6"),
            (1.01, DanmakuMode::Scroll, 1, 1, "直接肘击碎片大厦是吧（"),
            (1.06, DanmakuMode::Scroll, 2, 1, "萨卡兹最好的飞行员"),
            (1.10, DanmakuMode::Scroll, 9, 1, "伊内斯：好像真行"),
            (1.14, DanmakuMode::Scroll, 9, 1, "远在崔林特尔梅的双子塔：？"),
            (1.19, DanmakuMode::Scroll, 9, 1, "巨兽“要不你下去吧”"),
            (1.23, DanmakuMode::Top, 9, 1, "“我们还有最后一个办法……”"),
            (1.25, DanmakuMode::Top, 1, 1, "战争巨兽已部署"),
            (1.29, DanmakuMode::Top, 2, 1, "博士：我们还有最后一个办法"),
            (1.33, DanmakuMode::Scroll, 3, 1, "什么超时空基洛夫，直接传送过去炸基地高科重工是吧"),
            (1.44, DanmakuMode::Scroll, 9, 1, "6，不愧是你"),
            (1.48, DanmakuMode::Scroll, 2, 1, "生命脊椎：我没意见"),
            (1.52, DanmakuMode::Scroll, 9, 1, "波音飞弹"),
            (1.58, DanmakuMode::Scroll, 1, 1, "白捡个黄瓜就这么用是吧"),
            (1.63, DanmakuMode::Scroll, 1, 1, "礼貌骸骨：你吗"),
            (1.68, DanmakuMode::Top, 1, 1, "传奇巨兽：孩子们，这并不好笑"),
            (1.75, DanmakuMode::Scroll, 9, 1, "超时空传送自爆车是吧"),
            (1.76, DanmakuMode::Scroll, 10, 2, "泰拉最好的飞行员"),
            (1.77, DanmakuMode::Scroll, 10, 1, "还得是你啊"),
            (1.78, DanmakuMode::Scroll, 8, 1, "可以这很W"),
            (1.83, DanmakuMode::Scroll, 8, 1, "6"),
            (1.86, DanmakuMode::Scroll, 1, 1, "巨兽：啊米诺斯"),
            (1.90, DanmakuMode::Scroll, 1, 1, "08 给我整笑了"),
            (1.92, DanmakuMode::Scroll, 10, 1, "巨兽：我没意见"),
            (1.96, DanmakuMode::Scroll, 11, 1, "特雷西斯：鸭儿哟，人在家中坐，飞来横祸"),
            (1.98, DanmakuMode::Scroll, 9, 1, "超时空自爆卡车（"),
            (2.05, DanmakuMode::Scroll, 1, 1, "炸弹魔王厅之主"),
            (2.08, DanmakuMode::Scroll, 9, 1, "致敬传奇飞弹波音767"),
            (2.18, DanmakuMode::Scroll, 9, 1, "超时空自爆卡车"),
            (2.24, DanmakuMode::Scroll, 10, 1, "我叫磁力棒！！！"),
            (2.36, DanmakuMode::Scroll, 9, 1, "特雷西娅黑卡 板载！"),
            (2.41, DanmakuMode::Scroll, 9, 1, "我叫磁力棒"),
            (2.46, DanmakuMode::Scroll, 1, 1, "“计划通”"),
            (2.50, DanmakuMode::Scroll, 1, 1, "战争巨兽泰拉版"),
            (2.55, DanmakuMode::Scroll, 10, 1, "战术规划：卓越"),
            (2.70, DanmakuMode::Scroll, 10, 1, "战术规划：卓越"),
            (2.90, DanmakuMode::Scroll, 11, 1, "超时空自爆卡车（bushi）"),
        ]
    }

    #[test]
    fn w5b_3s_60_danmaku_burst_never_intersects_in_any_overflow_mode() {
        let burst = w5b_60_danmaku_burst();
        assert_eq!(burst.len(), 60);

        for policy in [
            OverflowPolicy::OverlapEarliest,
            OverflowPolicy::Strict,
            OverflowPolicy::Curtain,
        ] {
            let vp_w = 1280.0;
            let vp_h = 720.0;
            let mut sched = DanmakuScheduler::new(vp_w, vp_h);
            let settings = LayoutSettings {
                density: 1.0,
                max_visible_override: None,
                merge_duplicates: true,
                max_defer_secs: 2.2,
                overflow: policy,
                placement_area: PlacementArea::TopSafe,
                ..Default::default()
            };
            let max_vis = sched.effective_max_visible(&settings);

            let mut idx = 0usize;
            let mut live: Vec<LiveVisual> = Vec::new();
            let mut all_spawned: Vec<LiveVisual> = Vec::new();
            let mut any_merged_badge = false;
            let mut max_concurrent_text = 0usize;

            // Simulate 60Hz ticks for 14 seconds
            let dt = 1.0 / 60.0;
            for step in 0..=840 {
                let now = step as f64 * dt;

                while idx < burst.len() && burst[idx].0 <= now + 1e-9 {
                    let (arr_t, mode, weight, merged_count, text) = burst[idx];
                    let action = DanmakuAction {
                        text: text.to_owned(),
                        mode,
                        color: RgbaColor::WHITE,
                        font_size: 22.0,
                        delay_secs: 0.0,
                        duration_secs: None,
                    };
                    let meta = DanmakuMeta {
                        merged_count,
                        weight,
                        priority: 0,
                        max_delay_secs: Some(2.2),
                        anchor_id: Some("level_st_14-01#191".to_owned()),
                    };
                    let evs = sched.enqueue_danmaku(action, meta, now, &settings, |t, fs, m| {
                        mock_measure(t, fs, m, vp_w)
                    });
                    for ev in evs {
                        if let SchedulerEvent::UpdateDanmaku {
                            id,
                            text,
                            placement,
                            width,
                            height,
                            ..
                        } = ev
                        {
                            if text.contains(" ×") {
                                any_merged_badge = true;
                            }
                            if let Some(v) = live.iter_mut().find(|v| v.id == id) {
                                v.text = text;
                                v.placement = placement;
                                v.width = width;
                                v.height = height;
                            }
                        }
                    }
                    let _ = arr_t;
                    idx += 1;
                }

                let evs = sched.flush(now, &settings);
                for ev in evs {
                    if let SchedulerEvent::SpawnDanmaku {
                        id,
                        text,
                        placement,
                        width,
                        height,
                        ..
                    } = ev
                    {
                        if text.contains(" ×") {
                            any_merged_badge = true;
                        }
                        let v = LiveVisual {
                            id,
                            kind: ItemKind::Text,
                            text,
                            placement,
                            width,
                            height,
                        };
                        all_spawned.push(v.clone());
                        live.push(v);
                    }
                }

                live.retain(|v| v.is_active_at(now));
                let cur_text_cnt = live.iter().filter(|v| v.kind == ItemKind::Text).count();
                max_concurrent_text = max_concurrent_text.max(cur_text_cnt);
                assert!(
                    cur_text_cnt <= max_vis,
                    "[{policy:?}] at t={now:.3}s active={cur_text_cnt} exceeded max_visible={max_vis}"
                );

                // STRICT ZERO-INTERSECTION ASSERTION FOR EVERY PAIR OF VISIBLE ITEMS
                for i in 0..live.len() {
                    for j in (i + 1)..live.len() {
                        let a = live[i].bbox_at(now);
                        let b = live[j].bbox_at(now);
                        assert!(
                            !a.intersects(&b),
                            "[{policy:?}] OVERLAP at t={now:.3}s between '{}' {:?} and '{}' {:?}",
                            live[i].text,
                            a,
                            live[j].text,
                            b
                        );
                    }
                }
            }

            let stats = sched.stats(14.0);
            assert!(
                !all_spawned.is_empty(),
                "[{policy:?}] expected spawned danmaku"
            );
            assert!(
                stats.total_merged > 0,
                "[{policy:?}] expected duplicate/near-duplicate merging on W5b burst"
            );
            assert!(
                any_merged_badge,
                "[{policy:?}] expected at least one visible '×N' merged badge"
            );
            assert!(
                max_concurrent_text <= max_vis,
                "[{policy:?}] max concurrent exceeded cap"
            );
        }
    }

    #[test]
    fn heat_selection_prefers_high_weight_merged_and_repeated_items_over_low_weight_noise() {
        let vp_w = 1280.0;
        let vp_h = 720.0;
        let mut sched = DanmakuScheduler::new(vp_w, vp_h);
        // Restrict visible cap to 3 so only top-3 hottest items can enter!
        let settings = LayoutSettings {
            max_visible_override: Some(3),
            overflow: OverflowPolicy::Strict,
            merge_duplicates: true,
            ..Default::default()
        };

        let items = [
            ("哈哈哈过场动画真帅", 1, 1),
            ("前面等等我还没看清", 1, 1),
            ("这剧情展开太离谱了", 2, 1),
            ("高权名场面", 11, 1),
            ("跨源合并热梗", 9, 3),
            ("刷屏热梗", 5, 1),
            ("刷屏热梗", 5, 1),
            ("刷屏热梗", 5, 1),
        ];

        for (text, weight, mc) in items {
            sched.enqueue_danmaku(
                DanmakuAction {
                    text: text.to_owned(),
                    mode: DanmakuMode::Scroll,
                    color: RgbaColor::WHITE,
                    font_size: 22.0,
                    delay_secs: 0.0,
                    duration_secs: None,
                },
                DanmakuMeta {
                    merged_count: mc,
                    weight,
                    priority: 0,
                    max_delay_secs: Some(0.0),
                    anchor_id: None,
                },
                0.0,
                &settings,
                |t, fs, m| mock_measure(t, fs, m, vp_w),
            );
        }

        let spawned: Vec<String> = sched
            .flush(0.0, &settings)
            .into_iter()
            .filter_map(|e| match e {
                SchedulerEvent::SpawnDanmaku { text, .. } => Some(text),
                _ => None,
            })
            .collect();

        assert_eq!(spawned.len(), 3);
        assert!(
            spawned.iter().any(|t| t == "刷屏热梗 ×3"),
            "expected repeated item merged & kept: {spawned:?}"
        );
        assert!(
            spawned.iter().any(|t| t == "跨源合并热梗 ×3"),
            "expected W4 merged_count item kept: {spawned:?}"
        );
        assert!(
            spawned.iter().any(|t| t == "高权名场面"),
            "expected high-weight item kept: {spawned:?}"
        );
    }

    #[test]
    fn deferred_items_expire_strictly_at_anchor_validity_deadline() {
        let vp_w = 1280.0;
        let vp_h = 720.0;
        let mut sched = DanmakuScheduler::new(vp_w, vp_h);
        let settings = LayoutSettings {
            max_visible_override: Some(1),
            overflow: OverflowPolicy::OverlapEarliest,
            ..Default::default()
        };

        // Occupy the single allowed slot for 5.0s
        sched.enqueue_danmaku(
            DanmakuAction {
                text: "占座长弹幕".to_owned(),
                mode: DanmakuMode::Top,
                color: RgbaColor::WHITE,
                font_size: 24.0,
                delay_secs: 0.0,
                duration_secs: Some(5.0),
            },
            DanmakuMeta {
                weight: 10,
                max_delay_secs: Some(2.0),
                ..Default::default()
            },
            0.0,
            &settings,
            |t, fs, m| mock_measure(t, fs, m, vp_w),
        );
        assert_eq!(sched.flush(0.0, &settings).len(), 1);

        // Enqueue a second item whose anchor validity expires at t = 1.5s
        sched.enqueue_danmaku(
            DanmakuAction {
                text: "已过期锚点弹幕".to_owned(),
                mode: DanmakuMode::Scroll,
                color: RgbaColor::WHITE,
                font_size: 24.0,
                delay_secs: 0.0,
                duration_secs: None,
            },
            DanmakuMeta {
                weight: 10,
                max_delay_secs: Some(1.5),
                ..Default::default()
            },
            0.0,
            &settings,
            |t, fs, m| mock_measure(t, fs, m, vp_w),
        );

        // Still blocked at t = 1.0s
        assert!(sched.flush(1.0, &settings).is_empty());
        // At t = 2.0s (past 1.5s validity), it must be dropped and NOT spawn even after slot opens at t = 5.1s
        assert!(sched.flush(2.0, &settings).is_empty());
        assert!(sched.flush(5.1, &settings).is_empty());
        assert_eq!(sched.stats(5.1).total_dropped_expired, 1);
    }

    #[test]
    fn image_and_text_never_overlap_in_w2_combo_and_reverse_order() {
        let vp_w = 1124.0;
        let vp_h = 672.0;
        let mut sched = DanmakuScheduler::new(vp_w, vp_h);
        let settings = LayoutSettings {
            density: 1.0,
            overflow: OverflowPolicy::OverlapEarliest,
            placement_area: PlacementArea::TopSafe,
            ..Default::default()
        };

        let mut live: Vec<LiveVisual> = Vec::new();
        let dt = 0.05;

        // Replicate W2 sample-pack scenario (including TopRight & BottomRight & Scroll stickers + texts)
        for step in 0..=160 {
            let now = step as f64 * dt;
            if step == 0 {
                // Early scrolling & top text
                for (text, mode) in [
                    ("开打啦！这把稳过的（立 flag）", DanmakuMode::Scroll),
                    ("血条见底啦！快开技能奶一口！", DanmakuMode::Top),
                    ("丝血名场面预定", DanmakuMode::Scroll),
                ] {
                    sched.enqueue_danmaku(
                        DanmakuAction {
                            text: text.to_owned(),
                            mode,
                            color: RgbaColor::WHITE,
                            font_size: 22.0,
                            delay_secs: 0.0,
                            duration_secs: None,
                        },
                        DanmakuMeta::default(),
                        now,
                        &settings,
                        |t, fs, m| mock_measure(t, fs, m, vp_w),
                    );
                }
            }
            if step == 10 {
                // Corner TopRight sticker arriving where scrolling text already runs (text -> image avoidance)
                sched.enqueue_image(
                    ImageAction {
                        asset: "assets/laugh.png".to_owned(),
                        placement: ImagePlacement::Corner {
                            corner: Corner::TopRight,
                            margin_px: 20.0,
                        },
                        width: Some(96.0),
                        height: Some(96.0),
                        duration_secs: 4.0,
                        delay_secs: 0.0,
                        opacity: 1.0,
                    },
                    PathBuf::from("laugh.png"),
                    96.0,
                    96.0,
                    now,
                    &settings,
                );
                // Scroll sticker (like W2 laugh.png 58x58) + BottomRight sticker
                sched.enqueue_image(
                    ImageAction {
                        asset: "assets/laugh.png".to_owned(),
                        placement: ImagePlacement::Scroll,
                        width: Some(58.0),
                        height: Some(58.0),
                        duration_secs: 5.5,
                        delay_secs: 0.0,
                        opacity: 1.0,
                    },
                    PathBuf::from("laugh.png"),
                    58.0,
                    58.0,
                    now,
                    &settings,
                );
                sched.enqueue_image(
                    ImageAction {
                        asset: "assets/laugh.png".to_owned(),
                        placement: ImagePlacement::Corner {
                            corner: Corner::BottomRight,
                            margin_px: 28.0,
                        },
                        width: Some(112.0),
                        height: Some(112.0),
                        duration_secs: 4.2,
                        delay_secs: 0.0,
                        opacity: 1.0,
                    },
                    PathBuf::from("laugh.png"),
                    112.0,
                    112.0,
                    now,
                    &settings,
                );
            }
            if step == 12 {
                // Burst of texts arriving AFTER images are placed (image -> text avoidance)
                for (text, mode) in [
                    ("哈哈哈 又被高能源石虫带走了！（第 1 死）", DanmakuMode::Top),
                    ("草，经典的零帧起手直接暴毙", DanmakuMode::Scroll),
                    ("233333 笑声虽迟但到", DanmakuMode::Scroll),
                    ("经典复刻：刚才谁说稳过的？", DanmakuMode::Bottom),
                    ("超长底部弹幕测试用来验证底部文本也会避开右下角大表情贴图区域不会被挡住", DanmakuMode::Bottom),
                ] {
                    sched.enqueue_danmaku(
                        DanmakuAction {
                            text: text.to_owned(),
                            mode,
                            color: RgbaColor::WHITE,
                            font_size: 22.0,
                            delay_secs: 0.0,
                            duration_secs: None,
                        },
                        DanmakuMeta::default(),
                        now,
                        &settings,
                        |t, fs, m| mock_measure(t, fs, m, vp_w),
                    );
                }
            }

            for ev in sched.flush(now, &settings) {
                match ev {
                    SchedulerEvent::SpawnDanmaku {
                        id,
                        text,
                        placement,
                        width,
                        height,
                        ..
                    } => {
                        live.push(LiveVisual {
                            id,
                            kind: ItemKind::Text,
                            text,
                            placement,
                            width,
                            height,
                        });
                    }
                    SchedulerEvent::SpawnImage {
                        id,
                        placement,
                        width,
                        height,
                        ..
                    } => {
                        live.push(LiveVisual {
                            id,
                            kind: ItemKind::Image,
                            text: format!("<image#{id}>"),
                            placement,
                            width,
                            height,
                        });
                    }
                    SchedulerEvent::UpdateDanmaku {
                        id,
                        text,
                        placement,
                        width,
                        height,
                        ..
                    } => {
                        if let Some(v) = live.iter_mut().find(|v| v.id == id) {
                            v.text = text;
                            v.placement = placement;
                            v.width = width;
                            v.height = height;
                        }
                    }
                }
            }

            live.retain(|v| v.is_active_at(now));
            for i in 0..live.len() {
                for j in (i + 1)..live.len() {
                    let a = live[i].bbox_at(now);
                    let b = live[j].bbox_at(now);
                    assert!(
                        !a.intersects(&b),
                        "TEXT/IMAGE OVERLAP at t={now:.3}s: '{}' ({:?}) {:?} vs '{}' ({:?}) {:?}",
                        live[i].text,
                        live[i].kind,
                        a,
                        live[j].text,
                        live[j].kind,
                        b
                    );
                }
            }
        }
    }
}
