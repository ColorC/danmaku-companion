//! Unified 2D space-time collision-free lane & region allocator for text danmaku
//! and image stickers.
//!
//! Guarantees that no two simultaneously visible items (text-text, text-image, or
//! image-image across scroll/top/bottom/sidebar/corner/normalized placements) ever
//! have intersecting bounding boxes at any instant.

use dmc_core::DanmakuMode;

/// Vertical slot quantization step in logical pixels.
pub const ROW_QUANTUM_PX: f32 = 4.0;
/// Default vertical gap between adjacent danmaku/sticker lanes.
pub const LINE_SPACING_PX: f32 = 6.0;
/// Tighter vertical gap used in compact high-energy mode (still strictly non-overlapping).
pub const CURTAIN_LINE_SPACING_PX: f32 = 2.0;
/// Default horizontal air gap between consecutive scrolling items or adjacent rects.
pub const DEFAULT_HORIZONTAL_GAP_PX: f32 = 24.0;
/// Tighter horizontal air gap used in compact high-energy mode.
pub const CURTAIN_HORIZONTAL_GAP_PX: f32 = 12.0;
/// Tail grace period for fixed top/bottom danmaku (`0.0` so bounding boxes never intersect).
pub const FIXED_TAIL_GRACE_SECS: f64 = 0.0;
/// Default duration for top/bottom/sidebar pinned items when not specified.
pub const DEFAULT_FIXED_DURATION_SECS: f64 = 4.0;
/// Default max deferral window (seconds) when lanes are full during a burst.
pub const DEFAULT_MAX_DEFER_SECS: f64 = 2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementArea {
    /// Top 50% of viewport (protects game dialogue box and bottom combat UI).
    TopSafe,
    /// Top 33% of viewport.
    TopThird,
    /// Full viewport height.
    FullScreen,
    /// Right-hand vertical live-chat column (28% width).
    Sidebar,
}

impl PlacementArea {
    pub fn label(self) -> &'static str {
        match self {
            Self::TopSafe => "顶部安全区 (50%)",
            Self::TopThird => "顶部三分之一 (33%)",
            Self::FullScreen => "全屏区域 (100%)",
            Self::Sidebar => "右侧边栏",
        }
    }

    pub fn vertical_fraction(self) -> f32 {
        match self {
            Self::TopSafe => 0.50,
            Self::TopThird => 0.33,
            Self::FullScreen | Self::Sidebar => 1.0,
        }
    }
}

/// Overflow handling strategy when all lanes or the visible cap are saturated.
///
/// All three strategies strictly forbid bounding-box intersection between any two visible items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowPolicy {
    /// Strict anti-overlap: never defer; immediately keep highest-heat items that fit and drop overflow.
    Strict,
    /// Recommended smart anti-overlap: rank by heat, merge duplicates (`×N`), and defer up to
    /// anchor validity until a collision-free lane opens (never overlaps bounding boxes).
    OverlapEarliest,
    /// Compact high-energy anti-overlap: tighter readable gaps and higher visible cap, still
    /// strictly non-overlapping with heat selection & bounded deferral.
    Curtain,
}

impl OverflowPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Strict => "防重叠·即时筛选（满则丢弃）",
            Self::OverlapEarliest => "防重叠·热度精选延后（推荐）",
            Self::Curtain => "防重叠·高能紧凑排布",
        }
    }

    pub fn allows_defer(self) -> bool {
        !matches!(self, Self::Strict)
    }

    pub fn spacing(self) -> (f32, f32) {
        match self {
            Self::Curtain => (CURTAIN_HORIZONTAL_GAP_PX, CURTAIN_LINE_SPACING_PX),
            Self::Strict | Self::OverlapEarliest => (DEFAULT_HORIZONTAL_GAP_PX, LINE_SPACING_PX),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpeedMode {
    /// Constant horizontal speed in pixels/sec (long sentences remain readable).
    ConstantSpeed { px_per_sec: f32 },
    /// Constant on-screen duration in seconds (DFM / DanmakuFactory style).
    ConstantDuration { secs: f64 },
}

impl Default for SpeedMode {
    fn default() -> Self {
        Self::ConstantSpeed { px_per_sec: 220.0 }
    }
}

/// Subset of settings consulted by [`LaneAllocator`] and [`crate::scheduler::DanmakuScheduler`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutSettings {
    /// Master density multiplier in `[0.1, 1.0]`. Scales usable vertical band and adaptive visible cap.
    pub density: f32,
    /// Optional explicit override for maximum simultaneously visible text danmaku.
    /// `None` computes an adaptive limit from viewport size, placement area, and `density`.
    pub max_visible_override: Option<usize>,
    /// Merge exact and near-duplicate danmaku in a burst window into a single `"text ×N"` item.
    pub merge_duplicates: bool,
    /// Default max deferral seconds when lanes are temporarily full (clamped by anchor validity).
    pub max_defer_secs: f64,
    pub overflow: OverflowPolicy,
    pub placement_area: PlacementArea,
    pub speed_mode: SpeedMode,
    pub allow_scroll: bool,
    pub allow_top: bool,
    pub allow_bottom: bool,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            density: 1.0,
            max_visible_override: None,
            merge_duplicates: true,
            max_defer_secs: DEFAULT_MAX_DEFER_SECS,
            overflow: OverflowPolicy::OverlapEarliest,
            placement_area: PlacementArea::TopSafe,
            speed_mode: SpeedMode::default(),
            allow_scroll: true,
            allow_top: true,
            allow_bottom: true,
        }
    }
}

/// Visual item category tracked in the unified collision plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Text,
    Image,
}

/// Axis-aligned bounding box in logical overlay pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundingBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl BoundingBox {
    /// Returns true if the two open-interior rectangles strictly intersect.
    #[inline]
    pub fn intersects(&self, other: &BoundingBox) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// Computed screen trajectory for a newly admitted danmaku or sticker item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LanePlacement {
    pub mode: DanmakuMode,
    pub y: f32,
    pub start_x: f32,
    pub end_x: f32,
    pub start_time: f64,
    pub duration: f64,
}

impl LanePlacement {
    /// Compute horizontal X coordinate at `now`.
    #[inline]
    pub fn x_at(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return self.start_x;
        }
        let progress = ((now - self.start_time) / self.duration).clamp(0.0, 1.0) as f32;
        self.start_x + (self.end_x - self.start_x) * progress
    }

    #[inline]
    pub fn is_expired(&self, now: f64) -> bool {
        now >= self.start_time + self.duration
    }
}

/// Active item tracked by [`LaneAllocator`] for exact space-time collision detection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackedItem {
    pub id: u64,
    pub kind: ItemKind,
    pub placement: LanePlacement,
    pub width: f32,
    pub height: f32,
}

impl TrackedItem {
    #[inline]
    pub fn end_time(&self) -> f64 {
        self.placement.start_time + self.placement.duration
    }

    #[inline]
    pub fn is_active_at(&self, t: f64) -> bool {
        t >= self.placement.start_time && t < self.end_time()
    }

    #[inline]
    pub fn bbox_at(&self, t: f64) -> BoundingBox {
        BoundingBox {
            x: self.placement.x_at(t),
            y: self.placement.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// Exact 2D space-time collision check between two linearly moving axis-aligned boxes.
///
/// Returns `true` iff there exists any instant `t ∈ [max(a.start, b.start), min(a.end, b.end))`
/// where the two rectangles (with horizontal clearance `h_gap` and vertical clearance `v_gap`)
/// overlap. Because `x(t)` is affine on `[ts, te]`, relative displacement `d(t) = a.x(t) - b.x(t)`
/// is monotonic and achieves its extrema at the endpoints `ts` and `te`.
#[inline]
pub fn tracks_collide(a: &TrackedItem, b: &TrackedItem, h_gap: f32, v_gap: f32) -> bool {
    if a.placement.y + a.height + v_gap <= b.placement.y
        || b.placement.y + b.height + v_gap <= a.placement.y
    {
        return false;
    }

    let ts = a.placement.start_time.max(b.placement.start_time);
    let te = a.end_time().min(b.end_time());
    if ts >= te - 1e-9 {
        return false;
    }

    let d_start = a.placement.x_at(ts) - b.placement.x_at(ts);
    let d_end = a.placement.x_at(te) - b.placement.x_at(te);
    let d_min = d_start.min(d_end);
    let d_max = d_start.max(d_end);
    d_min < (b.width + h_gap) && d_max > -(a.width + h_gap)
}

#[inline]
fn quantize_up(v: f32) -> f32 {
    (v / ROW_QUANTUM_PX).ceil() * ROW_QUANTUM_PX
}

#[inline]
fn quantize_down(v: f32) -> f32 {
    (v / ROW_QUANTUM_PX).floor() * ROW_QUANTUM_PX
}

/// Unified collision-free lane & static-region allocator.
#[derive(Debug, Clone)]
pub struct LaneAllocator {
    viewport_w: f32,
    viewport_h: f32,
    active: Vec<TrackedItem>,
    next_id: u64,
}

impl LaneAllocator {
    pub fn new(viewport_w: f32, viewport_h: f32) -> Self {
        let mut alloc = Self {
            viewport_w: 1.0,
            viewport_h: 1.0,
            active: Vec::with_capacity(64),
            next_id: 1,
        };
        alloc.resize(viewport_w, viewport_h);
        alloc
    }

    pub fn viewport_size(&self) -> (f32, f32) {
        (self.viewport_w, self.viewport_h)
    }

    /// Resize overlay dimensions and reset active tracking state.
    pub fn resize(&mut self, viewport_w: f32, viewport_h: f32) {
        self.viewport_w = viewport_w.max(64.0);
        self.viewport_h = viewport_h.max(64.0);
        self.clear();
    }

    /// Reset all tracked items (e.g. on clear-screen or resize).
    pub fn clear(&mut self) {
        self.active.clear();
    }

    /// Prune items whose lifetime has ended by `now`.
    pub fn prune_expired(&mut self, now: f64) {
        self.active.retain(|item| !item.placement.is_expired(now));
    }

    pub fn active_items(&self) -> &[TrackedItem] {
        &self.active
    }

    pub fn active_text_count(&self, now: f64) -> usize {
        self.active
            .iter()
            .filter(|i| i.kind == ItemKind::Text && i.is_active_at(now))
            .count()
    }

    pub fn active_image_count(&self, now: f64) -> usize {
        self.active
            .iter()
            .filter(|i| i.kind == ItemKind::Image && i.is_active_at(now))
            .count()
    }

    /// Compute adaptive maximum simultaneously visible text danmaku from window size & settings.
    pub fn adaptive_max_visible(&self, settings: &LayoutSettings) -> usize {
        let top_margin = self.top_margin_px();
        let usable_h =
            (self.viewport_h * settings.placement_area.vertical_fraction() - top_margin).max(32.0);
        let ref_lane_h = match settings.overflow {
            OverflowPolicy::Curtain => 31.0,
            _ => 36.0,
        };
        let lanes = (usable_h / ref_lane_h).floor().max(1.0);
        let per_lane = match settings.overflow {
            OverflowPolicy::Curtain => (self.viewport_w / 460.0).clamp(1.2, 3.6),
            _ => (self.viewport_w / 620.0).clamp(1.0, 2.8),
        };
        let density = settings.density.clamp(0.1, 1.0);
        let base_cap = (lanes * per_lane * density).round() as usize;
        // Bottom-pinned danmaku occupy a dedicated lower band outside TopSafe/TopThird.
        let bottom_bonus = if settings.allow_bottom
            && matches!(
                settings.placement_area,
                PlacementArea::TopSafe | PlacementArea::TopThird
            ) {
            (2.0 * density).round() as usize
        } else {
            0
        };
        (base_cap + bottom_bonus).clamp(2, 120)
    }

    /// Effective cap on simultaneously visible text danmaku (manual override or adaptive).
    pub fn effective_max_visible(&self, settings: &LayoutSettings) -> usize {
        match settings.max_visible_override {
            Some(cap) => cap.clamp(1, 200),
            None => self.adaptive_max_visible(settings),
        }
    }

    fn top_margin_px(&self) -> f32 {
        if self.viewport_h >= 300.0 {
            28.0
        } else {
            8.0
        }
    }

    /// Backward-compatible text lane allocation helper.
    pub fn allocate(
        &mut self,
        requested_mode: DanmakuMode,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration_override: Option<f64>,
        settings: &LayoutSettings,
    ) -> Option<LanePlacement> {
        self.allocate_item(
            ItemKind::Text,
            requested_mode,
            now,
            item_w,
            item_h,
            duration_override,
            settings,
        )
        .map(|t| t.placement)
    }

    /// Allocate a strictly collision-free lane for either text danmaku or a lane-based image.
    #[allow(clippy::too_many_arguments)]
    pub fn allocate_item(
        &mut self,
        kind: ItemKind,
        requested_mode: DanmakuMode,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration_override: Option<f64>,
        settings: &LayoutSettings,
    ) -> Option<TrackedItem> {
        self.prune_expired(now);

        let mode = if settings.placement_area == PlacementArea::Sidebar && kind == ItemKind::Text {
            DanmakuMode::Sidebar
        } else {
            requested_mode
        };

        if kind == ItemKind::Text {
            match mode {
                DanmakuMode::Scroll if !settings.allow_scroll => return None,
                DanmakuMode::Top if !settings.allow_top => return None,
                DanmakuMode::Bottom if !settings.allow_bottom => return None,
                _ => {}
            }
            if self.active_text_count(now) >= self.effective_max_visible(settings) {
                return None;
            }
        }

        let item_w = item_w.max(8.0);
        let item_h = item_h.max(8.0);
        let (h_gap, v_gap) = settings.overflow.spacing();

        let density = settings.density.clamp(0.1, 1.0);
        let top_margin = quantize_up(self.top_margin_px());
        let raw_usable_h = self.viewport_h * settings.placement_area.vertical_fraction() * density;
        let usable_h = raw_usable_h.clamp(top_margin + item_h, self.viewport_h);
        let min_y = top_margin.min((usable_h - item_h).max(0.0));
        let max_y = quantize_down((usable_h - item_h).max(min_y));

        let placement = match mode {
            DanmakuMode::Scroll => self.find_scroll_placement(
                now,
                item_w,
                item_h,
                duration_override,
                settings,
                min_y,
                max_y,
                h_gap,
                v_gap,
            ),
            DanmakuMode::Top => {
                let dur = duration_override.unwrap_or(DEFAULT_FIXED_DURATION_SECS);
                let top_quota_ok = self.within_fixed_quota(kind, DanmakuMode::Top, now, usable_h, min_y, item_h, v_gap);
                let top_hit = if top_quota_ok {
                    self.find_fixed_top_placement(now, item_w, item_h, dur, min_y, max_y, h_gap, v_gap)
                } else {
                    None
                };
                if top_hit.is_some() {
                    top_hit
                } else if kind == ItemKind::Text
                    && settings.overflow != OverflowPolicy::Strict
                    && settings.allow_scroll
                {
                    // When top-pinned lanes are saturated in non-strict anti-overlap modes,
                    // convert excess high-heat top danmaku into a collision-free scroll lane.
                    self.find_scroll_placement(
                        now, item_w, item_h, None, settings, min_y, max_y, h_gap, v_gap,
                    )
                } else {
                    None
                }
            }
            DanmakuMode::Bottom => {
                let dur = duration_override.unwrap_or(DEFAULT_FIXED_DURATION_SECS);
                let bottom_margin = top_margin.max(8.0);
                let bottom_limit = (self.viewport_h - bottom_margin).max(item_h);
                let band_h = (self.viewport_h * 0.45 * density).clamp(item_h, bottom_limit);
                let low_y = quantize_up((bottom_limit - band_h).max(0.0));
                let high_y = quantize_down((bottom_limit - item_h).max(low_y));
                self.find_fixed_bottom_placement(
                    now, item_w, item_h, dur, low_y, high_y, h_gap, v_gap,
                )
            }
            DanmakuMode::Sidebar => {
                let dur = duration_override.unwrap_or(DEFAULT_FIXED_DURATION_SECS);
                self.find_sidebar_placement(now, item_w, item_h, dur, min_y, max_y, h_gap, v_gap)
            }
        }?;

        let id = self.next_id;
        self.next_id += 1;
        let tracked = TrackedItem {
            id,
            kind,
            placement,
            width: item_w,
            height: item_h,
        };
        self.active.push(tracked);
        Some(tracked)
    }

    /// Allocate a collision-free static region (for `Corner` or `Normalized` image stickers).
    ///
    /// First tries `(nominal_x, nominal_y)`. If any active text or image collides with that rect,
    /// searches nearby non-overlapping positions within viewport bounds. Returns `None` if no
    /// collision-free position exists right now (caller may defer).
    #[allow(clippy::too_many_arguments)]
    pub fn allocate_static_rect(
        &mut self,
        kind: ItemKind,
        nominal_x: f32,
        nominal_y: f32,
        item_w: f32,
        item_h: f32,
        now: f64,
        duration: f64,
        prefer_upward: bool,
        settings: &LayoutSettings,
    ) -> Option<TrackedItem> {
        self.prune_expired(now);

        let item_w = item_w.max(8.0);
        let item_h = item_h.max(8.0);
        let (h_gap, v_gap) = settings.overflow.spacing();
        let min_x = 8.0_f32;
        let max_x = (self.viewport_w - item_w - 8.0).max(min_x);
        let min_y = 8.0_f32;
        let max_y = (self.viewport_h - item_h - 8.0).max(min_y);

        let nx = nominal_x.clamp(min_x, max_x);
        let ny = nominal_y.clamp(min_y, max_y);

        let make_cand = |x: f32, y: f32| TrackedItem {
            id: 0,
            kind,
            placement: LanePlacement {
                mode: DanmakuMode::Top,
                y,
                start_x: x,
                end_x: x,
                start_time: now,
                duration: duration.max(0.2),
            },
            width: item_w,
            height: item_h,
        };

        // 1. Try nominal position first.
        let mut chosen = if !self.collides_any(&make_cand(nx, ny), h_gap, v_gap) {
            Some((nx, ny))
        } else {
            None
        };

        // 2. Search vertical nudges at nominal X (respecting upward/downward corner preference).
        if chosen.is_none() {
            let step = ROW_QUANTUM_PX * 2.0;
            let primary_dir: f32 = if prefer_upward { -1.0 } else { 1.0 };
            for dir in [primary_dir, -primary_dir] {
                let mut dist = step;
                while dist <= self.viewport_h {
                    let cy = ny + dir * dist;
                    if cy < min_y || cy > max_y {
                        break;
                    }
                    if !self.collides_any(&make_cand(nx, cy), h_gap, v_gap) {
                        chosen = Some((nx, cy));
                        break;
                    }
                    dist += step;
                }
                if chosen.is_some() {
                    break;
                }
            }
        }

        // 3. Fallback: search inward horizontal offsets + vertical grid.
        if chosen.is_none() {
            let x_step = (item_w * 0.5).max(32.0);
            let y_step = (item_h * 0.5).max(16.0);
            let x_dir: f32 = if nx > self.viewport_w * 0.5 { -1.0 } else { 1.0 };
            let mut dx = x_step;
            'outer: while dx <= self.viewport_w {
                let cx = (nx + x_dir * dx).clamp(min_x, max_x);
                let mut cy = if prefer_upward { max_y } else { min_y };
                loop {
                    if !self.collides_any(&make_cand(cx, cy), h_gap, v_gap) {
                        chosen = Some((cx, cy));
                        break 'outer;
                    }
                    if prefer_upward {
                        if cy <= min_y {
                            break;
                        }
                        cy = (cy - y_step).max(min_y);
                    } else {
                        if cy >= max_y {
                            break;
                        }
                        cy = (cy + y_step).min(max_y);
                    }
                }
                if (cx - min_x).abs() < 1.0 || (cx - max_x).abs() < 1.0 {
                    break;
                }
                dx += x_step;
            }
        }

        let (x, y) = chosen?;
        let id = self.next_id;
        self.next_id += 1;
        let tracked = TrackedItem {
            id,
            kind,
            placement: LanePlacement {
                mode: DanmakuMode::Top,
                y,
                start_x: x,
                end_x: x,
                start_time: now,
                duration: duration.max(0.2),
            },
            width: item_w,
            height: item_h,
        };
        self.active.push(tracked);
        Some(tracked)
    }

    /// Safely resize an already-active text item (e.g. when appending `" ×N"` live).
    ///
    /// For scrolling items, preserves exact instantaneous velocity so `x_at(now)` does not
    /// jump by even a sub-pixel; only the trailing edge extends rightward. Succeeds iff the
    /// resized trajectory remains strictly collision-free against all other active items.
    pub fn try_resize_active(
        &mut self,
        id: u64,
        now: f64,
        new_w: f32,
        new_h: f32,
        settings: &LayoutSettings,
    ) -> Option<LanePlacement> {
        self.prune_expired(now);
        let idx = self.active.iter().position(|i| i.id == id)?;
        let cur = self.active[idx];
        let new_w = new_w.max(8.0);
        let new_h = new_h.max(8.0);
        let (h_gap, v_gap) = settings.overflow.spacing();

        let mut updated = cur;
        updated.width = new_w;
        updated.height = new_h;

        match cur.placement.mode {
            DanmakuMode::Scroll => {
                let old_travel = f64::from(cur.placement.start_x - cur.placement.end_x).max(1.0);
                let new_end_x = -new_w;
                let new_travel = f64::from(cur.placement.start_x - new_end_x).max(1.0);
                // Keep speed constant: v = old_travel / old_dur = new_travel / new_dur
                updated.placement.end_x = new_end_x;
                updated.placement.duration = cur.placement.duration * (new_travel / old_travel);
            }
            DanmakuMode::Top | DanmakuMode::Bottom => {
                let x = ((self.viewport_w - new_w) * 0.5).max(8.0);
                updated.placement.start_x = x;
                updated.placement.end_x = x;
            }
            DanmakuMode::Sidebar => {
                let col_x =
                    (self.viewport_w * 0.72).min((self.viewport_w - new_w - 16.0).max(16.0));
                updated.placement.start_x = col_x;
                updated.placement.end_x = col_x;
            }
        }

        let collides = self
            .active
            .iter()
            .any(|other| other.id != id && tracks_collide(&updated, other, h_gap, v_gap));
        if collides {
            return None;
        }

        self.active[idx] = updated;
        Some(updated.placement)
    }

    fn within_fixed_quota(
        &self,
        kind: ItemKind,
        mode: DanmakuMode,
        now: f64,
        usable_h: f32,
        min_y: f32,
        item_h: f32,
        v_gap: f32,
    ) -> bool {
        if kind != ItemKind::Text {
            return true;
        }
        let usable_lanes = (((usable_h - min_y).max(item_h)) / (item_h + v_gap))
            .floor()
            .max(1.0) as usize;
        // On small viewports (<= 3 lanes), don't artificially restrict; on standard viewports
        // (>= 4 lanes), cap simultaneous top-fixed texts to ~45% (max 4) so scroll lanes stay open.
        if usable_lanes <= 3 {
            return true;
        }
        let max_fixed = ((usable_lanes * 45) / 100).clamp(2, 4);
        let cur_fixed = self
            .active
            .iter()
            .filter(|i| i.kind == ItemKind::Text && i.placement.mode == mode && i.is_active_at(now))
            .count();
        cur_fixed < max_fixed
    }

    fn collides_any(&self, cand: &TrackedItem, h_gap: f32, v_gap: f32) -> bool {
        self.active
            .iter()
            .any(|other| tracks_collide(cand, other, h_gap, v_gap))
    }

    #[allow(clippy::too_many_arguments)]
    fn find_scroll_placement(
        &self,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration_override: Option<f64>,
        settings: &LayoutSettings,
        min_y: f32,
        max_y: f32,
        h_gap: f32,
        v_gap: f32,
    ) -> Option<LanePlacement> {
        let travel = f64::from(self.viewport_w + item_w);
        let duration = duration_override
            .filter(|&d| d > 0.2)
            .unwrap_or_else(|| match settings.speed_mode {
                SpeedMode::ConstantSpeed { px_per_sec } => {
                    travel / f64::from(px_per_sec.max(40.0))
                }
                SpeedMode::ConstantDuration { secs } => secs.clamp(1.5, 20.0),
            });

        let mut y = min_y;
        while y <= max_y + 0.01 {
            let placement = LanePlacement {
                mode: DanmakuMode::Scroll,
                y,
                start_x: self.viewport_w,
                end_x: -item_w,
                start_time: now,
                duration,
            };
            let cand = TrackedItem {
                id: 0,
                kind: ItemKind::Text,
                placement,
                width: item_w,
                height: item_h,
            };

            let mut max_blocker_bottom: Option<f32> = None;
            for other in &self.active {
                if tracks_collide(&cand, other, h_gap, v_gap) {
                    let clear_y = other.placement.y + other.height + v_gap;
                    max_blocker_bottom = Some(match max_blocker_bottom {
                        Some(prev) => prev.max(clear_y),
                        None => clear_y,
                    });
                }
            }
            match max_blocker_bottom {
                None => return Some(placement),
                Some(clear_y) => {
                    let next_y = quantize_up(clear_y);
                    y = if next_y > y {
                        next_y
                    } else {
                        y + ROW_QUANTUM_PX
                    };
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn find_fixed_top_placement(
        &self,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration: f64,
        min_y: f32,
        max_y: f32,
        h_gap: f32,
        v_gap: f32,
    ) -> Option<LanePlacement> {
        let x = ((self.viewport_w - item_w) * 0.5).max(8.0);
        let dur = duration.max(0.2);
        let mut y = min_y;
        while y <= max_y + 0.01 {
            let placement = LanePlacement {
                mode: DanmakuMode::Top,
                y,
                start_x: x,
                end_x: x,
                start_time: now,
                duration: dur,
            };
            let cand = TrackedItem {
                id: 0,
                kind: ItemKind::Text,
                placement,
                width: item_w,
                height: item_h,
            };
            let mut blocker_bottom: Option<f32> = None;
            for other in &self.active {
                if tracks_collide(&cand, other, h_gap, v_gap) {
                    let clear_y = other.placement.y + other.height + v_gap;
                    blocker_bottom = Some(match blocker_bottom {
                        Some(prev) => prev.max(clear_y),
                        None => clear_y,
                    });
                }
            }
            match blocker_bottom {
                None => return Some(placement),
                Some(clear_y) => {
                    let next_y = quantize_up(clear_y);
                    y = if next_y > y {
                        next_y
                    } else {
                        y + ROW_QUANTUM_PX
                    };
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn find_fixed_bottom_placement(
        &self,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration: f64,
        low_y: f32,
        high_y: f32,
        h_gap: f32,
        v_gap: f32,
    ) -> Option<LanePlacement> {
        let x = ((self.viewport_w - item_w) * 0.5).max(8.0);
        let dur = duration.max(0.2);
        let mut y = high_y;
        loop {
            let placement = LanePlacement {
                mode: DanmakuMode::Bottom,
                y,
                start_x: x,
                end_x: x,
                start_time: now,
                duration: dur,
            };
            let cand = TrackedItem {
                id: 0,
                kind: ItemKind::Text,
                placement,
                width: item_w,
                height: item_h,
            };
            let mut blocker_top: Option<f32> = None;
            for other in &self.active {
                if tracks_collide(&cand, other, h_gap, v_gap) {
                    let clear_y = other.placement.y - item_h - v_gap;
                    blocker_top = Some(match blocker_top {
                        Some(prev) => prev.min(clear_y),
                        None => clear_y,
                    });
                }
            }
            match blocker_top {
                None => return Some(placement),
                Some(clear_y) => {
                    let next_y = quantize_down(clear_y);
                    let stepped = if next_y < y {
                        next_y
                    } else {
                        y - ROW_QUANTUM_PX
                    };
                    if stepped < low_y - 0.01 {
                        return None;
                    }
                    y = stepped;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn find_sidebar_placement(
        &self,
        now: f64,
        item_w: f32,
        item_h: f32,
        duration: f64,
        min_y: f32,
        max_y: f32,
        h_gap: f32,
        v_gap: f32,
    ) -> Option<LanePlacement> {
        let col_x = (self.viewport_w * 0.72).min((self.viewport_w - item_w - 16.0).max(16.0));
        let dur = duration.max(0.2);
        let mut y = min_y;
        while y <= max_y + 0.01 {
            let placement = LanePlacement {
                mode: DanmakuMode::Sidebar,
                y,
                start_x: col_x,
                end_x: col_x,
                start_time: now,
                duration: dur,
            };
            let cand = TrackedItem {
                id: 0,
                kind: ItemKind::Text,
                placement,
                width: item_w,
                height: item_h,
            };
            let mut blocker_bottom: Option<f32> = None;
            for other in &self.active {
                if tracks_collide(&cand, other, h_gap, v_gap) {
                    let clear_y = other.placement.y + other.height + v_gap;
                    blocker_bottom = Some(match blocker_bottom {
                        Some(prev) => prev.max(clear_y),
                        None => clear_y,
                    });
                }
            }
            match blocker_bottom {
                None => return Some(placement),
                Some(clear_y) => {
                    let next_y = quantize_up(clear_y);
                    y = if next_y > y {
                        next_y
                    } else {
                        y + ROW_QUANTUM_PX
                    };
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_no_pairwise_overlap(items: &[TrackedItem], sample_times: &[f64]) {
        for &t in sample_times {
            let visible: Vec<&TrackedItem> = items.iter().filter(|i| i.is_active_at(t)).collect();
            for i in 0..visible.len() {
                for j in (i + 1)..visible.len() {
                    let a = visible[i].bbox_at(t);
                    let b = visible[j].bbox_at(t);
                    assert!(
                        !a.intersects(&b),
                        "overlap at t={t:.3}s between id={} ({:?}) {:?} and id={} ({:?}) {:?}",
                        visible[i].id,
                        visible[i].kind,
                        a,
                        visible[j].id,
                        visible[j].kind,
                        b
                    );
                }
            }
        }
    }

    #[test]
    fn scroll_prevents_rear_end_collision_for_faster_long_danmaku() {
        let mut alloc = LaneAllocator::new(1280.0, 720.0);
        let settings = LayoutSettings {
            density: 1.0,
            overflow: OverflowPolicy::Strict,
            placement_area: PlacementArea::TopSafe,
            speed_mode: SpeedMode::ConstantDuration { secs: 6.0 },
            ..Default::default()
        };

        let p1 = alloc
            .allocate(DanmakuMode::Scroll, 0.0, 100.0, 28.0, None, &settings)
            .expect("leader placed");
        let p2 = alloc
            .allocate(DanmakuMode::Scroll, 1.0, 600.0, 28.0, None, &settings)
            .expect("follower placed in second lane");

        assert!(
            p2.y >= p1.y + 28.0 + LINE_SPACING_PX,
            "faster follower collided with leader: p1.y={} p2.y={}",
            p1.y,
            p2.y
        );
    }

    #[test]
    fn top_and_bottom_lanes_stack_without_overlap_and_respect_strict_drop() {
        let mut alloc = LaneAllocator::new(1000.0, 200.0);
        let settings = LayoutSettings {
            density: 1.0,
            overflow: OverflowPolicy::Strict,
            placement_area: PlacementArea::TopSafe, // 100px usable -> fits 2 lanes of 32px after 8px top margin
            ..Default::default()
        };

        let t1 = alloc
            .allocate(DanmakuMode::Top, 0.0, 200.0, 32.0, Some(4.0), &settings)
            .expect("top 1");
        let t2 = alloc
            .allocate(DanmakuMode::Top, 0.5, 200.0, 32.0, Some(4.0), &settings)
            .expect("top 2");
        assert!(t2.y >= t1.y + 32.0 + LINE_SPACING_PX);
        assert!(alloc
            .allocate(DanmakuMode::Top, 0.6, 200.0, 32.0, Some(4.0), &settings)
            .is_none());

        // Bottom lanes stack bottom-up
        let b1 = alloc
            .allocate(DanmakuMode::Bottom, 0.0, 200.0, 30.0, Some(4.0), &settings)
            .expect("bottom 1");
        let b2 = alloc
            .allocate(DanmakuMode::Bottom, 0.5, 200.0, 30.0, Some(4.0), &settings)
            .expect("bottom 2");
        assert!(
            b2.y + 30.0 + LINE_SPACING_PX <= b1.y,
            "bottom lanes should stack upward without overlap: b1={} b2={}",
            b1.y,
            b2.y
        );
    }

    #[test]
    fn safe_area_keeps_scroll_danmaku_above_dialogue_zone_and_never_overlaps() {
        let mut alloc = LaneAllocator::new(1920.0, 1080.0);
        let settings = LayoutSettings {
            density: 1.0,
            overflow: OverflowPolicy::OverlapEarliest,
            placement_area: PlacementArea::TopSafe,
            ..Default::default()
        };

        let mut placed = Vec::new();
        for i in 0..30 {
            if let Some(t) = alloc.allocate_item(
                ItemKind::Text,
                DanmakuMode::Scroll,
                0.01 * i as f64,
                240.0,
                30.0,
                None,
                &settings,
            ) {
                assert!(
                    t.placement.y + 30.0 <= 1080.0 * 0.50 + 0.01,
                    "danmaku entered protected bottom area: y={}",
                    t.placement.y
                );
                placed.push(t);
            }
        }
        assert!(placed.len() >= 10, "should fill available safe-area lanes");
        let times: Vec<f64> = (0..100).map(|k| k as f64 * 0.05).collect();
        assert_no_pairwise_overlap(&placed, &times);
    }

    #[test]
    fn mixed_size_sticker_and_text_mutually_avoid_in_both_directions() {
        let mut alloc = LaneAllocator::new(1280.0, 720.0);
        let settings = LayoutSettings {
            density: 1.0,
            overflow: OverflowPolicy::OverlapEarliest,
            placement_area: PlacementArea::TopSafe,
            ..Default::default()
        };

        // Direction 1: tall scroll sticker occupies top lanes -> scroll text must go below it
        let sticker = alloc
            .allocate_item(
                ItemKind::Image,
                DanmakuMode::Scroll,
                0.0,
                128.0,
                128.0,
                Some(5.5),
                &settings,
            )
            .expect("tall sticker");
        let text = alloc
            .allocate_item(
                ItemKind::Text,
                DanmakuMode::Scroll,
                0.05,
                160.0,
                28.0,
                None,
                &settings,
            )
            .expect("text after sticker");
        assert!(
            text.placement.y >= sticker.placement.y + 128.0 + LINE_SPACING_PX,
            "text overlapped tall sticker: sticker.y={} text.y={}",
            sticker.placement.y,
            text.placement.y
        );

        // Direction 2: corner image arrives on rows where text is already scrolling -> shifts out of the way
        let corner_img = alloc
            .allocate_static_rect(
                ItemKind::Image,
                1140.0,
                text.placement.y,
                112.0,
                112.0,
                0.10,
                4.0,
                false,
                &settings,
            )
            .expect("corner sticker should find non-overlapping spot");

        // Direction 3: another text arriving right after corner_img must not collide with corner_img
        let text2 = alloc
            .allocate_item(
                ItemKind::Text,
                DanmakuMode::Scroll,
                0.15,
                200.0,
                28.0,
                None,
                &settings,
            )
            .expect("text2 avoids both stickers");

        let all = vec![sticker, text, corner_img, text2];
        let times: Vec<f64> = (0..120).map(|k| k as f64 * 0.05).collect();
        assert_no_pairwise_overlap(&all, &times);
    }

    #[test]
    fn adaptive_max_visible_scales_with_viewport_and_respects_override() {
        let small = LaneAllocator::new(640.0, 360.0);
        let hd = LaneAllocator::new(1280.0, 720.0);
        let fhd = LaneAllocator::new(1920.0, 1080.0);
        let settings = LayoutSettings::default();

        let cap_small = small.adaptive_max_visible(&settings);
        let cap_hd = hd.adaptive_max_visible(&settings);
        let cap_fhd = fhd.adaptive_max_visible(&settings);
        assert!(
            cap_small < cap_hd && cap_hd < cap_fhd,
            "expected monotonic scaling: small={cap_small} hd={cap_hd} fhd={cap_fhd}"
        );

        let manual = LayoutSettings {
            max_visible_override: Some(12),
            ..settings
        };
        assert_eq!(fhd.effective_max_visible(&manual), 12);
    }
}
