use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use serde::{Deserialize, Serialize};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use crate::diff::{DiffConfig, FrameDiffer};
use crate::roi::{NamedRoi, PixelRect};

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub hwnd: isize,
    pub rois: Vec<NamedRoi>,
    pub min_interval: Duration,
    pub diff: DiffConfig,
    pub use_dirty_regions: bool,
    pub channel_capacity: usize,
}

impl CaptureConfig {
    pub fn new(hwnd: isize, rois: Vec<NamedRoi>) -> Self {
        Self {
            hwnd,
            rois: if rois.is_empty() {
                vec![NamedRoi::full()]
            } else {
                rois
            },
            min_interval: Duration::from_millis(200),
            diff: DiffConfig::default(),
            use_dirty_regions: true,
            channel_capacity: 4,
        }
    }
}

#[derive(Debug, Default)]
pub struct CaptureStats {
    pub frames_arrived: AtomicU64,
    pub skipped_interval: AtomicU64,
    pub skipped_dirty_region: AtomicU64,
    pub skipped_frame_diff: AtomicU64,
    pub emitted_roi_frames: AtomicU64,
    pub dropped_backpressure: AtomicU64,
    pub dirty_regions_reported_frames: AtomicU64,
    pub closed: AtomicBool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureStatsSnapshot {
    pub frames_arrived: u64,
    pub skipped_interval: u64,
    pub skipped_dirty_region: u64,
    pub skipped_frame_diff: u64,
    pub emitted_roi_frames: u64,
    pub dropped_backpressure: u64,
    pub dirty_regions_reported_frames: u64,
    pub closed: bool,
    pub wgc_profile: String,
}

impl CaptureStats {
    pub fn snapshot(&self, wgc_profile: &str) -> CaptureStatsSnapshot {
        CaptureStatsSnapshot {
            frames_arrived: self.frames_arrived.load(Ordering::Relaxed),
            skipped_interval: self.skipped_interval.load(Ordering::Relaxed),
            skipped_dirty_region: self.skipped_dirty_region.load(Ordering::Relaxed),
            skipped_frame_diff: self.skipped_frame_diff.load(Ordering::Relaxed),
            emitted_roi_frames: self.emitted_roi_frames.load(Ordering::Relaxed),
            dropped_backpressure: self.dropped_backpressure.load(Ordering::Relaxed),
            dirty_regions_reported_frames: self
                .dirty_regions_reported_frames
                .load(Ordering::Relaxed),
            closed: self.closed.load(Ordering::Relaxed),
            wgc_profile: wgc_profile.to_string(),
        }
    }
}

/// A cropped, visually changed ROI frame ready for OCR/matching.
#[derive(Debug, Clone)]
pub struct CapturedRoiFrame {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub roi_name: String,
    pub rect: PixelRect,
    pub frame_width: u32,
    pub frame_height: u32,
    /// Time spent doing GPU `CopySubresourceRegion` crop + staging map + BGRA diff/conversion.
    pub capture_us: u64,
    pub diff_ratio: f32,
    pub diff_mad: f32,
    pub dirty_hit: bool,
    /// Tightly-packed RGB8 bytes (`rect.width * rect.height * 3`).
    pub rgb: Vec<u8>,
}

struct HandlerFlags {
    rois: Vec<NamedRoi>,
    min_interval: Duration,
    diff: DiffConfig,
    use_dirty_regions: bool,
    tx: Sender<CapturedRoiFrame>,
    stats: Arc<CaptureStats>,
}

struct RoiState {
    spec: NamedRoi,
    differ: FrameDiffer,
    last_frame_size: (u32, u32),
}

struct WgcHandler {
    roi_states: Vec<RoiState>,
    min_interval: Duration,
    diff: DiffConfig,
    use_dirty_regions: bool,
    last_check: Option<Instant>,
    seq: u64,
    tx: Sender<CapturedRoiFrame>,
    stats: Arc<CaptureStats>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl GraphicsCaptureApiHandler for WgcHandler {
    type Flags = HandlerFlags;
    type Error = String;

    fn new(ctx: Context<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        let flags = ctx.flags;
        let roi_states = flags
            .rois
            .into_iter()
            .map(|spec| RoiState {
                spec,
                differ: FrameDiffer::new(),
                last_frame_size: (0, 0),
            })
            .collect();
        Ok(Self {
            roi_states,
            min_interval: flags.min_interval,
            diff: flags.diff,
            use_dirty_regions: flags.use_dirty_regions,
            last_check: None,
            seq: 0,
            tx: flags.tx,
            stats: flags.stats,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _capture_control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        self.stats.frames_arrived.fetch_add(1, Ordering::Relaxed);

        let now = Instant::now();
        if let Some(prev) = self.last_check
            && now.duration_since(prev) < self.min_interval {
                self.stats.skipped_interval.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        self.last_check = Some(now);

        let fw = frame.width();
        let fh = frame.height();
        if fw < 2 || fh < 2 {
            return Ok(());
        }

        let dirty_regions = if self.use_dirty_regions {
            match frame.dirty_regions() {
                Ok(regions) if !regions.is_empty() => {
                    self.stats
                        .dirty_regions_reported_frames
                        .fetch_add(1, Ordering::Relaxed);
                    Some(regions)
                }
                _ => None,
            }
        } else {
            None
        };

        for state in &mut self.roi_states {
            let Some(rect) = state.spec.rect.resolve(fw, fh) else {
                continue;
            };

            // Stage 1: WGC dirty-region short-circuit (ZERO GPU->CPU readback when untouched).
            let same_frame_size = state.last_frame_size == (fw, fh);
            let mut dirty_hit = true;
            if let Some(regions) = dirty_regions.as_ref()
                && state.differ.has_baseline() && same_frame_size {
                    dirty_hit = regions
                        .iter()
                        .any(|r| rect.intersects_i32(r.x, r.y, r.width, r.height));
                    if !dirty_hit {
                        self.stats
                            .skipped_dirty_region
                            .fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                }

            // Stage 2: GPU-side ROI crop only (`ID3D11DeviceContext::CopySubresourceRegion`).
            let t0 = Instant::now();
            let mut cropped = match frame.buffer_crop(rect.x, rect.y, rect.end_x(), rect.end_y()) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let pitch = cropped.row_pitch();
            let raw = cropped.as_raw_buffer();

            // Stage 3: Fast BGRA pixel diff against baseline (zero allocation on unchanged frames).
            let (outcome, maybe_rgb) = state.differ.compare_bgra_and_update(
                raw,
                rect.width,
                rect.height,
                pitch,
                &self.diff,
            );
            state.last_frame_size = (fw, fh);
            let capture_us = t0.elapsed().as_micros() as u64;

            let Some(rgb) = maybe_rgb else {
                self.stats.skipped_frame_diff.fetch_add(1, Ordering::Relaxed);
                continue;
            };

            self.seq += 1;
            let item = CapturedRoiFrame {
                seq: self.seq,
                timestamp_ms: now_unix_ms(),
                roi_name: state.spec.name.clone(),
                rect,
                frame_width: fw,
                frame_height: fh,
                capture_us,
                diff_ratio: outcome.changed_ratio,
                diff_mad: outcome.mad,
                dirty_hit,
                rgb,
            };

            match self.tx.try_send(item) {
                Ok(()) => {
                    self.stats.emitted_roi_frames.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Full(_)) => {
                    self.stats
                        .dropped_backpressure
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    _capture_control.stop();
                    return Ok(());
                }
            }
        }

        Ok(())
    }

    fn on_closed(&mut self) -> std::result::Result<(), Self::Error> {
        self.stats.closed.store(true, Ordering::Release);
        Ok(())
    }
}

/// Active WGC capture session delivering only changed ROI crops.
pub struct WgcCaptureSession {
    control: Option<CaptureControl<WgcHandler, String>>,
    rx: Receiver<CapturedRoiFrame>,
    stats: Arc<CaptureStats>,
    wgc_profile: String,
}

impl WgcCaptureSession {
    pub fn start(cfg: CaptureConfig) -> Result<Self> {
        let stats = Arc::new(CaptureStats::default());
        let (tx, rx) = bounded::<CapturedRoiFrame>(cfg.channel_capacity.max(1));

        // Attempt Win11 24H2+ full settings first, then step down gracefully while preserving
        // OS-level MinimumUpdateInterval throttle on Win11 22H2/23H2 builds.
        let attempts = [
            (
                "borderless+dirty_render+os_interval",
                DrawBorderSettings::WithoutBorder,
                if cfg.use_dirty_regions {
                    DirtyRegionSettings::ReportAndRender
                } else {
                    DirtyRegionSettings::Default
                },
                MinimumUpdateIntervalSettings::Custom(cfg.min_interval),
            ),
            (
                "borderless+dirty_report+os_interval",
                DrawBorderSettings::WithoutBorder,
                if cfg.use_dirty_regions {
                    DirtyRegionSettings::ReportOnly
                } else {
                    DirtyRegionSettings::Default
                },
                MinimumUpdateIntervalSettings::Custom(cfg.min_interval),
            ),
            (
                "borderless+os_interval",
                DrawBorderSettings::WithoutBorder,
                DirtyRegionSettings::Default,
                MinimumUpdateIntervalSettings::Custom(cfg.min_interval),
            ),
            (
                "borderless+default",
                DrawBorderSettings::WithoutBorder,
                DirtyRegionSettings::Default,
                MinimumUpdateIntervalSettings::Default,
            ),
            (
                "compat+default",
                DrawBorderSettings::Default,
                DirtyRegionSettings::Default,
                MinimumUpdateIntervalSettings::Default,
            ),
        ];

        let mut last_err = None;
        for (profile_name, border, dirty, min_iv) in attempts {
            let window = Window::from_raw_hwnd(cfg.hwnd as *mut std::ffi::c_void);
            let flags = HandlerFlags {
                rois: cfg.rois.clone(),
                min_interval: cfg.min_interval,
                diff: cfg.diff,
                use_dirty_regions: cfg.use_dirty_regions,
                tx: tx.clone(),
                stats: Arc::clone(&stats),
            };
            let settings = Settings::new(
                window,
                CursorCaptureSettings::WithoutCursor,
                border,
                SecondaryWindowSettings::Default,
                min_iv,
                dirty,
                ColorFormat::Bgra8,
                flags,
            );
            match WgcHandler::start_free_threaded(settings) {
                Ok(control) => {
                    return Ok(Self {
                        control: Some(control),
                        rx,
                        stats,
                        wgc_profile: profile_name.to_string(),
                    });
                }
                Err(e) => {
                    last_err = Some(format!("{e:?}"));
                }
            }
        }

        Err(anyhow!(
            "failed to start WGC capture for HWND 0x{:X}: {}",
            cfg.hwnd,
            last_err.unwrap_or_else(|| "unknown error".to_string())
        ))
    }

    pub fn receiver(&self) -> &Receiver<CapturedRoiFrame> {
        &self.rx
    }

    pub fn stats(&self) -> CaptureStatsSnapshot {
        self.stats.snapshot(&self.wgc_profile)
    }

    pub fn stop(&mut self) {
        if let Some(ctrl) = self.control.take() {
            let _ = ctrl.stop();
        }
    }
}

impl Drop for WgcCaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}
