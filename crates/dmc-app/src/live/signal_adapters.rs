//! Concrete [`dmc_signal::SignalSource`] adapters for `dmc live`:
//! - [`StandaloneSignalSource`]: WGC ROI capture + frame diff + PP-OCRv5 + causal HUD parser
//! - [`MaaSignalSource`]: MaaFramework plugin Named Pipe consumer (strictly ZERO capture / ZERO OCR)

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::TryRecvError;
use dmc_capture::{CaptureConfig, DiffConfig, NamedRoi, WgcCaptureSession};
use dmc_core::{Event, EventSource, FieldValue};
use dmc_maa_plugin::{MaaPipeReceiver, MaaPluginEvent};
use dmc_ocr::{OcrConfig, OcrEngine, OcrLine};
use dmc_signal::{SignalCapabilities, SignalError, SignalSource};
use serde::Serialize;
use tracing::{debug, info, warn};

use crate::live::entity_resolver::EntityResolver;
use crate::live::hud_parser::HudStateTracker;
use crate::live::presets::{GamePreset, PresetRoi, RoiRole};

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Runtime telemetry snapshot exported by `dmc live --metrics-file`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SignalTelemetry {
    pub source_mode: String,
    pub standalone_capture_initialized: bool,
    pub standalone_ocr_initialized: bool,
    pub capture_frames_arrived: u64,
    pub capture_skipped_interval: u64,
    pub capture_skipped_frame_diff: u64,
    pub capture_roi_emitted: u64,
    pub ocr_calls: u64,
    pub ocr_total_ms: f64,
    pub capture_total_ms: f64,
    pub maa_events_received: u64,
    pub maa_task_events: u64,
    pub maa_reco_events: u64,
    pub maa_reco_hits: u64,
    pub maa_action_events: u64,
    pub maa_frames_seen: u64,
    pub maa_frames_unique: u64,
    pub maa_frames_reused: u64,
    pub maa_callback_us_avg: f64,
    pub maa_callback_us_max: u64,
    pub maa_dropped_total: u64,
}

/// Configuration for [`StandaloneSignalSource`].
#[derive(Debug, Clone)]
pub struct StandaloneSourceConfig {
    pub game: String,
    pub window_hwnd: isize,
    pub window_process: String,
    pub preset: GamePreset,
    pub extra_rois: Vec<NamedRoi>,
    pub model_dir: PathBuf,
    pub threads: usize,
    pub use_directml: bool,
    pub interval_ms_override: Option<u64>,
    pub disable_dirty_check: bool,
    pub entity_resolver: Option<EntityResolver>,
}

/// Standalone WGC + frame-diff + PP-OCRv5 signal source.
pub struct StandaloneSignalSource {
    cfg: StandaloneSourceConfig,
    id: String,
    roi_defs: HashMap<String, PresetRoi>,
    content_rect: [f32; 4],
    session: Option<WgcCaptureSession>,
    ocr: Option<OcrEngine>,
    hud_tracker: HudStateTracker,
    last_ocr_text: HashMap<String, (String, f64)>,
    saw_bright_screen: bool,
    screen_is_black: bool,
    start_instant: Instant,
    telemetry: SignalTelemetry,
}

impl StandaloneSignalSource {
    pub fn new(cfg: StandaloneSourceConfig) -> Self {
        let mut roi_defs = HashMap::new();
        for r in &cfg.preset.rois {
            roi_defs.insert(r.name.clone(), r.clone());
        }
        for extra in &cfg.extra_rois {
            roi_defs.entry(extra.name.clone()).or_insert(PresetRoi {
                name: extra.name.clone(),
                role: if extra.name == "dialogue" {
                    RoiRole::Story
                } else if extra.name == "battlefield" {
                    RoiRole::DiffOnly
                } else {
                    RoiRole::Ocr
                },
                rect: extra.rect,
                detect: true,
                speaker_max_x: if extra.name == "dialogue" { 0.285 } else { 0.0 },
                speaker_max_rel_y: if extra.name == "dialogue" { 0.62 } else { 0.0 },
            });
        }
        let content_rect = cfg.preset.content_rect_for_process(&cfg.window_process);
        let id = format!("standalone-{}", cfg.game);
        let hud_tracker =
            HudStateTracker::new(&cfg.game).with_entity_resolver(cfg.entity_resolver.clone());
        let mut telemetry = SignalTelemetry::default();
        telemetry.source_mode = "standalone".to_owned();

        Self {
            cfg,
            id,
            roi_defs,
            content_rect,
            session: None,
            ocr: None,
            hud_tracker,
            last_ocr_text: HashMap::new(),
            saw_bright_screen: false,
            screen_is_black: false,
            start_instant: Instant::now(),
            telemetry,
        }
    }

    pub fn telemetry_snapshot(&self) -> SignalTelemetry {
        let mut snap = self.telemetry.clone();
        if let Some(sess) = &self.session {
            let st = sess.stats();
            snap.capture_frames_arrived = st.frames_arrived;
            snap.capture_skipped_interval = st.skipped_interval;
            snap.capture_skipped_frame_diff = st.skipped_frame_diff;
            snap.capture_roi_emitted = st.emitted_roi_frames;
        }
        snap
    }

    pub fn is_closed(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.stats().closed)
    }
}

impl SignalSource for StandaloneSignalSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn source_kind(&self) -> EventSource {
        EventSource::CaptureOcr
    }

    fn capabilities(&self) -> SignalCapabilities {
        SignalCapabilities {
            zero_extra_capture: false,
            push_driven: false,
            provides_ocr: true,
            game_filter: Some(self.cfg.game.clone()),
        }
    }

    fn start(&mut self) -> Result<(), SignalError> {
        let mut capture_rois = if !self.cfg.extra_rois.is_empty() {
            self.cfg.extra_rois.clone()
        } else {
            self.cfg.preset.build_capture_rois(&self.cfg.window_process)
        };
        if capture_rois.is_empty() {
            capture_rois.push(NamedRoi::full());
        }

        let need_ocr = capture_rois.iter().any(|r| {
            self.roi_defs
                .get(&r.name)
                .map_or(true, |def| def.role != RoiRole::DiffOnly)
        });
        let need_det = capture_rois.iter().any(|r| {
            self.roi_defs
                .get(&r.name)
                .map_or(true, |def| def.role != RoiRole::DiffOnly && def.detect)
        });

        if need_ocr {
            let mut ocr_cfg =
                OcrConfig::from_model_dir(&self.cfg.model_dir, need_det, self.cfg.threads)
                    .map_err(|e| SignalError::Unavailable(format!("OCR model load failed: {e}")))?;
            ocr_cfg.use_directml = self.cfg.use_directml;
            let engine = OcrEngine::new(ocr_cfg)
                .map_err(|e| SignalError::Unavailable(format!("OCR engine init failed: {e}")))?;
            self.ocr = Some(engine);
            self.telemetry.standalone_ocr_initialized = true;
            info!(
                "standalone OCR engine ready (dir={}, det={}, threads={})",
                self.cfg.model_dir.display(),
                need_det,
                self.cfg.threads
            );
        }

        let mut cap_cfg = CaptureConfig::new(self.cfg.window_hwnd, capture_rois.clone());
        let interval_ms = self
            .cfg
            .interval_ms_override
            .unwrap_or(self.cfg.preset.interval_ms)
            .max(50);
        cap_cfg.min_interval = Duration::from_millis(interval_ms);
        cap_cfg.use_dirty_regions = !self.cfg.disable_dirty_check;
        cap_cfg.channel_capacity = 8;
        cap_cfg.diff = DiffConfig {
            pixel_delta_threshold: self.cfg.preset.pixel_delta.max(4),
            changed_ratio_threshold: self.cfg.preset.diff_threshold.max(0.002),
            mad_threshold: self.cfg.preset.mad_threshold.max(0.5),
            sample_stride: 2,
        };

        let session = WgcCaptureSession::start(cap_cfg)
            .map_err(|e| SignalError::Unavailable(format!("WGC capture start failed: {e}")))?;
        self.session = Some(session);
        self.telemetry.standalone_capture_initialized = true;
        self.start_instant = Instant::now();
        info!(
            "standalone WGC capture started on hwnd=0x{:X} ({}) with {} ROI(s), interval={}ms",
            self.cfg.window_hwnd,
            self.cfg.window_process,
            capture_rois.len(),
            interval_ms
        );
        Ok(())
    }

    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError> {
        let Some(session) = self.session.as_ref() else {
            return Ok(0);
        };

        let mut frames = Vec::new();
        loop {
            match session.receiver().try_recv() {
                Ok(frame) => frames.push(frame),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return Err(SignalError::Disconnected(
                        "WGC capture channel closed".to_owned(),
                    ));
                }
            }
        }

        let before = out.len();
        for frame in frames {
            let t_s = self.start_instant.elapsed().as_secs_f64();
            self.telemetry.capture_total_ms += frame.capture_us as f64 / 1000.0;

            let roi_def = self.roi_defs.get(&frame.roi_name).cloned().unwrap_or(PresetRoi {
                name: frame.roi_name.clone(),
                role: RoiRole::Ocr,
                rect: dmc_capture::RoiRect::Normalized {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                detect: true,
                speaker_max_x: 0.0,
                speaker_max_rel_y: 0.0,
            });

            if roi_def.role == RoiRole::DiffOnly {
                if let Some((mean_luma, dark_ratio)) = compute_rgb_darkness(&frame.rgb) {
                    if mean_luma >= 28.0 {
                        self.saw_bright_screen = true;
                        if self.screen_is_black {
                            self.screen_is_black = false;
                            out.push(
                                Event::new(
                                    EventSource::CaptureOcr,
                                    &self.cfg.game,
                                    "screen_state",
                                    t_s,
                                )
                                .with_field("is_black", false)
                                .with_field("mean_luma", mean_luma)
                                .with_field("dark_ratio", dark_ratio)
                                .with_field("capture_unix_ms", frame.timestamp_ms as i64),
                            );
                        }
                    } else if self.saw_bright_screen
                        && !self.screen_is_black
                        && mean_luma <= 16.0
                        && dark_ratio >= 0.85
                    {
                        self.screen_is_black = true;
                        out.push(
                            Event::new(
                                EventSource::CaptureOcr,
                                &self.cfg.game,
                                "screen_state",
                                t_s,
                            )
                            .with_field("is_black", true)
                            .with_field("mean_luma", mean_luma)
                            .with_field("dark_ratio", dark_ratio)
                            .with_field("capture_unix_ms", frame.timestamp_ms as i64),
                        );
                    }
                }
                if !self.screen_is_black && frame.diff_ratio >= 0.10 {
                    out.push(
                        Event::new(EventSource::CaptureOcr, &self.cfg.game, "roi_change", t_s)
                            .with_field("roi_name", frame.roi_name.clone())
                            .with_field("diff_ratio", f64::from(frame.diff_ratio))
                            .with_field("diff_mad", f64::from(frame.diff_mad))
                            .with_field("capture_unix_ms", frame.timestamp_ms as i64),
                    );
                }
                continue;
            }

            let Some(ocr_engine) = self.ocr.as_mut() else {
                continue;
            };
            let ocr_res = match ocr_engine.run_rgb(
                &frame.rgb,
                frame.rect.width,
                frame.rect.height,
                roi_def.detect,
            ) {
                Ok(r) => r,
                Err(err) => {
                    warn!("OCR failed on ROI '{}': {err}", frame.roi_name);
                    continue;
                }
            };
            self.telemetry.ocr_calls += 1;
            self.telemetry.ocr_total_ms += ocr_res.total_ms;

            if ocr_res.lines.is_empty() {
                // An emptied operator panel means the panel closed: let the HUD tracker clear
                // `selected_operator` right away instead of waiting for it to go stale.
                if frame.roi_name == "operator_panel" {
                    let hud_fields = self.hud_tracker.update_roi(&frame.roi_name, Vec::new());
                    if !hud_fields.is_empty() {
                        let mut hud_ev =
                            Event::new(EventSource::CaptureOcr, &self.cfg.game, "ocr_hud", t_s)
                                .with_field("capture_unix_ms", frame.timestamp_ms as i64);
                        hud_ev.fields.extend(hud_fields);
                        out.push(hud_ev);
                    }
                }
                continue;
            }

            let avg_conf = ocr_res.lines.iter().map(|l| f64::from(l.confidence)).sum::<f64>()
                / ocr_res.lines.len() as f64;
            let raw_lines: Vec<String> = ocr_res
                .lines
                .iter()
                .map(|l| l.text.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if raw_lines.is_empty() {
                continue;
            }

            if roi_def.role == RoiRole::Story {
                let [cx, _cy, cw, _ch] = self.content_rect;
                let content_x_px = (cx * frame.frame_width as f32).round();
                let content_w_px = (cw * frame.frame_width as f32).max(1.0);
                let (speaker, dialogue_text, conf) = split_speaker_and_text(
                    &ocr_res.lines,
                    frame.rect.x,
                    frame.rect.height,
                    content_x_px,
                    content_w_px,
                    roi_def.speaker_max_x,
                    roi_def.speaker_max_rel_y,
                    0.38,
                );
                if !dialogue_text.is_empty() {
                    out.push(
                        Event::new(EventSource::CaptureOcr, &self.cfg.game, "story_ocr", t_s)
                            .with_field("roi_name", frame.roi_name.clone())
                            .with_field("speaker", speaker)
                            .with_field("text", dialogue_text.clone())
                            .with_field("conf", conf)
                            .with_field("ocr_ms", ocr_res.total_ms)
                            .with_field("capture_unix_ms", frame.timestamp_ms as i64),
                    );
                }
            }

            // Emit normalized `ocr_hit` (suppress exact repeat on same ROI within 1.2s,
            // and drop low-confidence symbol/emoji hallucinations from moving backgrounds).
            let joined = raw_lines.join(" ");
            let meaningful_chars = joined
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(c))
                .count();
            if avg_conf < 0.55 && meaningful_chars < 2 {
                continue;
            }
            let suppress = self
                .last_ocr_text
                .get(&frame.roi_name)
                .is_some_and(|(prev_txt, prev_t)| prev_txt == &joined && (t_s - *prev_t) < 1.2);
            if !suppress {
                self.last_ocr_text
                    .insert(frame.roi_name.clone(), (joined.clone(), t_s));
                let list_val = FieldValue::List(
                    raw_lines
                        .iter()
                        .cloned()
                        .map(FieldValue::String)
                        .collect(),
                );
                out.push(
                    Event::new(EventSource::CaptureOcr, &self.cfg.game, "ocr_hit", t_s)
                        .with_field("roi_name", frame.roi_name.clone())
                        .with_field("text", joined)
                        .with_field("lines", list_val)
                        .with_field("conf", (avg_conf * 10_000.0).round() / 10_000.0)
                        .with_field("ocr_ms", ocr_res.total_ms)
                        .with_field("capture_unix_ms", frame.timestamp_ms as i64),
                );
            }

            // Update causal HUD numeric state tracker -> emit `ocr_hud` if any metric updated.
            let hud_fields = self.hud_tracker.update_roi(&frame.roi_name, raw_lines);
            if !hud_fields.is_empty() {
                let mut hud_ev =
                    Event::new(EventSource::CaptureOcr, &self.cfg.game, "ocr_hud", t_s)
                        .with_field("capture_unix_ms", frame.timestamp_ms as i64);
                for (k, v) in hud_fields {
                    hud_ev.fields.insert(k, v);
                }
                out.push(hud_ev);
            }
        }

        Ok(out.len() - before)
    }

    fn stop(&mut self) -> Result<(), SignalError> {
        if let Some(mut sess) = self.session.take() {
            let st = sess.stats();
            self.telemetry.capture_frames_arrived = st.frames_arrived;
            self.telemetry.capture_skipped_interval = st.skipped_interval;
            self.telemetry.capture_skipped_frame_diff = st.skipped_frame_diff;
            self.telemetry.capture_roi_emitted = st.emitted_roi_frames;
            sess.stop();
        }
        self.ocr = None;
        Ok(())
    }
}

/// Fast strided luminance summary `(mean_luma, dark_ratio)` for blackout/fade detection.
fn compute_rgb_darkness(rgb: &[u8]) -> Option<(f64, f64)> {
    let px_count = rgb.len() / 3;
    if px_count == 0 {
        return None;
    }
    let step = (px_count / 4096).max(1);
    let mut sum = 0.0f64;
    let mut dark = 0u64;
    let mut sampled = 0u64;
    let mut idx = 0usize;
    while idx < px_count {
        let off = idx * 3;
        let luma = (u32::from(rgb[off]) + u32::from(rgb[off + 1]) + u32::from(rgb[off + 2])) as f64
            / 3.0;
        sum += luma;
        if luma < 18.0 {
            dark += 1;
        }
        sampled += 1;
        idx += step;
    }
    let mean = ((sum / sampled as f64) * 100.0).round() / 100.0;
    let ratio = ((dark as f64 / sampled as f64) * 10_000.0).round() / 10_000.0;
    Some((mean, ratio))
}

/// Geometrically splits Arknights/Limbus-style speaker label and dialogue body text
/// (matches `tools/video_ocr.py::split_speaker_and_text`).
#[allow(clippy::too_many_arguments)]
pub fn split_speaker_and_text(
    lines: &[OcrLine],
    crop_x: u32,
    crop_h: u32,
    content_x_px: f32,
    content_w_px: f32,
    speaker_max_x: f32,
    speaker_max_rel_y: f32,
    min_conf: f32,
) -> (String, String, f64) {
    let mut speaker_items: Vec<(f32, u32, &str, f32)> = Vec::new();
    let mut text_items: Vec<(f32, u32, &str, f32)> = Vec::new();
    let crop_hf = crop_h.max(1) as f32;

    for line in lines {
        let txt = line.text.trim();
        if txt.is_empty() || line.confidence < min_conf {
            continue;
        }
        let [bx, by, bw, bh] = line.box_px;
        let x_right_abs = (crop_x + bx + bw) as f32;
        let abs_right_norm = (x_right_abs - content_x_px) / content_w_px.max(1.0);
        let y_center = by as f32 + bh as f32 * 0.5;
        let rel_y = y_center / crop_hf;

        if speaker_max_x > 0.0
            && abs_right_norm <= speaker_max_x
            && rel_y <= speaker_max_rel_y
        {
            speaker_items.push((y_center, bx, txt, line.confidence));
        } else {
            text_items.push((y_center, bx, txt, line.confidence));
        }
    }

    let sort_reading = |items: &mut Vec<(f32, u32, &str, f32)>| {
        items.sort_by(|a, b| {
            let row_a = (a.0 / 26.0).round() as i32;
            let row_b = (b.0 / 26.0).round() as i32;
            row_a.cmp(&row_b).then_with(|| a.1.cmp(&b.1))
        });
    };
    sort_reading(&mut speaker_items);
    sort_reading(&mut text_items);

    let speaker: String = speaker_items.iter().map(|i| i.2).collect();
    let text: String = text_items.iter().map(|i| i.2).collect();
    let count = speaker_items.len() + text_items.len();
    let conf = if count > 0 {
        let sum: f64 = speaker_items
            .iter()
            .chain(text_items.iter())
            .map(|i| f64::from(i.3))
            .sum();
        ((sum / count as f64) * 10_000.0).round() / 10_000.0
    } else {
        0.0
    };
    (speaker, text, conf)
}

/// MAA plugin Named Pipe signal source.
///
/// **Hard zero-overhead invariant**: this source NEVER initializes `WgcCaptureSession` or
/// `OcrEngine`; all recognition details and OCR text come exclusively from the upstream
/// MaaFramework host (e.g. MaaEnd) via `dmc_maa_plugin.dll`.
pub struct MaaSignalSource {
    id: String,
    game: String,
    pipe_name: String,
    shm_name: String,
    receiver: Option<MaaPipeReceiver>,
    hud_tracker: HudStateTracker,
    start_instant: Instant,
    telemetry: SignalTelemetry,
    cb_us_sum: u64,
}

impl MaaSignalSource {
    pub fn new(game: impl Into<String>, pipe_name: impl Into<String>, shm_name: impl Into<String>) -> Self {
        let game = game.into();
        let id = format!("maa-plugin-{game}");
        let mut telemetry = SignalTelemetry::default();
        telemetry.source_mode = "maa".to_owned();
        telemetry.standalone_capture_initialized = false;
        telemetry.standalone_ocr_initialized = false;
        Self {
            id,
            hud_tracker: HudStateTracker::new(&game),
            game,
            pipe_name: pipe_name.into(),
            shm_name: shm_name.into(),
            receiver: None,
            start_instant: Instant::now(),
            telemetry,
            cb_us_sum: 0,
        }
    }

    pub fn telemetry_snapshot(&self) -> SignalTelemetry {
        let mut snap = self.telemetry.clone();
        snap.standalone_capture_initialized = false;
        snap.standalone_ocr_initialized = false;
        snap.capture_frames_arrived = 0;
        snap.capture_roi_emitted = 0;
        snap.ocr_calls = 0;
        snap.maa_callback_us_avg = if snap.maa_events_received > 0 {
            ((self.cb_us_sum as f64 / snap.maa_events_received as f64) * 100.0).round() / 100.0
        } else {
            0.0
        };
        snap
    }

    fn map_plugin_event(&mut self, ev: &MaaPluginEvent, out: &mut Vec<Event>) {
        let t_s = self.start_instant.elapsed().as_secs_f64();
        self.telemetry.maa_events_received += 1;
        self.cb_us_sum += ev.callback_us;
        self.telemetry.maa_callback_us_max =
            self.telemetry.maa_callback_us_max.max(ev.callback_us);
        self.telemetry.maa_dropped_total =
            self.telemetry.maa_dropped_total.max(ev.dropped_total);

        if let Some(fref) = &ev.frame {
            self.telemetry.maa_frames_seen += 1;
            if fref.reused {
                self.telemetry.maa_frames_reused += 1;
            } else {
                self.telemetry.maa_frames_unique += 1;
            }
        }

        if ev.message.starts_with("Tasker.Task.") {
            self.telemetry.maa_task_events += 1;
            let state = ev
                .message
                .strip_prefix("Tasker.Task.")
                .unwrap_or(&ev.message)
                .to_lowercase();
            let entry = ev
                .details
                .get("entry")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let task_id = ev
                .details
                .get("task_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            debug!("MAA task event: {} entry={}", ev.message, entry);
            out.push(
                Event::new(EventSource::MaaFramework, &self.game, "maa.task.state", t_s)
                    .with_field("entry", entry)
                    .with_field("state", state)
                    .with_field("message", ev.message.clone())
                    .with_field("task_id", task_id)
                    .with_field("capture_unix_ms", ev.timestamp_ms as i64),
            );
            return;
        }

        if ev.message.starts_with("Node.Recognition.") {
            self.telemetry.maa_reco_events += 1;
            if let Some(rec) = &ev.recognition {
                if rec.hit {
                    self.telemetry.maa_reco_hits += 1;
                    let best_text = rec
                        .detail
                        .get("best")
                        .and_then(|b| b.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    let best_score = rec
                        .detail
                        .get("best")
                        .and_then(|b| b.get("score"))
                        .and_then(|s| s.as_f64())
                        .unwrap_or(1.0);
                    let mut all_texts = Vec::new();
                    if let Some(arr) = rec.detail.get("all").and_then(|v| v.as_array()) {
                        for item in arr {
                            let sc = item.get("score").and_then(|s| s.as_f64()).unwrap_or(1.0);
                            if sc >= 0.45 {
                                if let Some(txt) = item.get("text").and_then(|t| t.as_str()) {
                                    let trimmed = txt.trim();
                                    if !trimmed.is_empty() {
                                        all_texts.push(trimmed.to_owned());
                                    }
                                }
                            }
                        }
                    }
                    let all_joined = all_texts.join(" ");
                    let frame_seq = ev.frame.as_ref().map(|f| f.seq as i64).unwrap_or(0);

                    out.push(
                        Event::new(
                            EventSource::MaaFramework,
                            &self.game,
                            "maa.recognition.hit",
                            t_s,
                        )
                        .with_field("node", rec.node_name.clone())
                        .with_field("algorithm", rec.algorithm.clone())
                        .with_field("text", best_text.clone())
                        .with_field("all_text", all_joined.clone())
                        .with_field("score", best_score)
                        .with_field("frame_seq", frame_seq)
                        .with_field("callback_us", ev.callback_us as i64)
                        .with_field("capture_unix_ms", ev.timestamp_ms as i64),
                    );

                    // Also bridge MAA's own OCR results into normalized `ocr_hit` / `ocr_hud`
                    // so OCR-based formulaic rules fire with ZERO extra capture/OCR!
                    let ocr_text = if !best_text.is_empty() {
                        best_text.clone()
                    } else {
                        all_joined.clone()
                    };
                    if !ocr_text.is_empty() {
                        let roi_name = infer_maa_roi_name(
                            &self.game,
                            rec.rect,
                            ev.frame.as_ref().map(|f| (f.src_width, f.src_height)),
                        );
                        let lines_for_hud = if !all_texts.is_empty() {
                            all_texts.clone()
                        } else {
                            vec![ocr_text.clone()]
                        };
                        let list_val = FieldValue::List(
                            lines_for_hud
                                .iter()
                                .cloned()
                                .map(FieldValue::String)
                                .collect(),
                        );
                        out.push(
                            Event::new(EventSource::MaaFramework, &self.game, "ocr_hit", t_s)
                                .with_field("roi_name", roi_name.to_owned())
                                .with_field("text", ocr_text)
                                .with_field("lines", list_val)
                                .with_field("node", rec.node_name.clone())
                                .with_field("from_maa", true)
                                .with_field("conf", best_score)
                                .with_field("capture_unix_ms", ev.timestamp_ms as i64),
                        );

                        let hud_fields = self.hud_tracker.update_roi(roi_name, lines_for_hud);
                        if !hud_fields.is_empty() {
                            let mut hud_ev = Event::new(
                                EventSource::MaaFramework,
                                &self.game,
                                "ocr_hud",
                                t_s,
                            )
                            .with_field("from_maa", true)
                            .with_field("capture_unix_ms", ev.timestamp_ms as i64);
                            for (k, v) in hud_fields {
                                hud_ev.fields.insert(k, v);
                            }
                            out.push(hud_ev);
                        }
                    }
                }
            }
            return;
        }

        if ev.message == "Node.Action.Succeeded" {
            self.telemetry.maa_action_events += 1;
            if let Some(act) = &ev.action {
                out.push(
                    Event::new(EventSource::MaaFramework, &self.game, "maa.action.done", t_s)
                        .with_field("node", act.node_name.clone())
                        .with_field("action", act.action.clone())
                        .with_field("success", act.success)
                        .with_field("capture_unix_ms", ev.timestamp_ms as i64),
                );
            }
        }
    }
}

fn infer_maa_roi_name(game: &str, rect: [i32; 4], frame_size: Option<(u32, u32)>) -> &'static str {
    let Some((fw, fh)) = frame_size else {
        return "maa_ocr";
    };
    if fw == 0 || fh == 0 || (rect[2] <= 0 && rect[3] <= 0) {
        return "maa_ocr";
    }
    let cx = (rect[0] as f32 + rect[2] as f32 * 0.5) / fw as f32;
    let cy = (rect[1] as f32 + rect[3] as f32 * 0.5) / fh as f32;
    match game {
        "endfield" => {
            if cy <= 0.18 && (0.18..=0.82).contains(&cx) {
                "top_boss"
            } else if cx >= 0.76 {
                "right_squad"
            } else if cy >= 0.74 {
                "bottom_hud"
            } else {
                "center_action"
            }
        }
        "arknights" => {
            if cy <= 0.15 && (0.30..=0.72).contains(&cx) {
                "top_hud"
            } else if cy <= 0.16 && cx > 0.72 {
                "top_right"
            } else if cy >= 0.66 && cx >= 0.76 {
                "bottom_right"
            } else if cy >= 0.74 {
                "bottom_bar"
            } else {
                "center_banner"
            }
        }
        _ => "maa_ocr",
    }
}

impl SignalSource for MaaSignalSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn source_kind(&self) -> EventSource {
        EventSource::MaaFramework
    }

    fn capabilities(&self) -> SignalCapabilities {
        SignalCapabilities {
            zero_extra_capture: true,
            push_driven: true,
            provides_ocr: true,
            game_filter: Some(self.game.clone()),
        }
    }

    fn start(&mut self) -> Result<(), SignalError> {
        let rx = MaaPipeReceiver::start(&self.pipe_name, &self.shm_name)
            .map_err(|e| SignalError::Unavailable(format!("MAA pipe server start failed: {e}")))?;
        self.receiver = Some(rx);
        self.start_instant = Instant::now();
        info!(
            "MAA plugin signal receiver listening on pipe='{}' shm='{}' (zero standalone capture/OCR)",
            self.pipe_name, self.shm_name
        );
        Ok(())
    }

    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError> {
        let mut raw_events = Vec::new();
        {
            let Some(rx) = self.receiver.as_ref() else {
                return Ok(0);
            };
            loop {
                match rx.receiver().try_recv() {
                    Ok(ev) => raw_events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        return Err(SignalError::Disconnected(
                            "MAA pipe receiver thread exited".to_owned(),
                        ));
                    }
                }
            }
        }
        let before = out.len();
        for ev in &raw_events {
            self.map_plugin_event(ev, out);
        }
        Ok(out.len() - before)
    }

    fn stop(&mut self) -> Result<(), SignalError> {
        if let Some(mut rx) = self.receiver.take() {
            rx.stop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmc_maa_plugin::{MaaActionDetail, MaaFrameRef, MaaRecognitionDetail};

    #[test]
    fn maa_source_maps_events_with_zero_capture_and_zero_ocr() {
        let mut src = MaaSignalSource::new("endfield", r"\\.\pipe\test", r"Local\test");
        assert!(src.capabilities().zero_extra_capture);

        let plugin_ev = MaaPluginEvent {
            seq: 1,
            timestamp_ms: 1_700_000_000_000,
            pid: 1234,
            scope: "context".into(),
            message: "Node.Recognition.Succeeded".into(),
            details: serde_json::json!({}),
            recognition: Some(MaaRecognitionDetail {
                reco_id: 42,
                node_name: "VisitFriendsEntry".into(),
                algorithm: "OCR".into(),
                hit: true,
                rect: [980, 300, 120, 40],
                detail: serde_json::json!({
                    "best": { "text": "注意闪开", "score": 0.99 },
                    "all": [{ "text": "注意闪开", "score": 0.99 }]
                }),
            }),
            action: None,
            frame: Some(MaaFrameRef {
                shm_name: "Local\\test".into(),
                seq: 1,
                slot: 0,
                width: 1280,
                height: 720,
                channels: 3,
                cv_type: 16,
                byte_len: 1280 * 720 * 3,
                roi_x: 0,
                roi_y: 0,
                src_width: 1280,
                src_height: 720,
                fingerprint: 12345,
                reused: false,
            }),
            callback_us: 150,
            dropped_total: 0,
        };

        let mut out = Vec::new();
        src.map_plugin_event(&plugin_ev, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].kind, "maa.recognition.hit");
        assert_eq!(out[0].source, EventSource::MaaFramework);
        assert_eq!(out[1].kind, "ocr_hit");
        assert_eq!(out[1].field("roi_name"), Some(&FieldValue::String("right_squad".into())));
        assert_eq!(out[1].field("from_maa"), Some(&FieldValue::Bool(true)));

        let act_ev = MaaPluginEvent {
            seq: 2,
            timestamp_ms: 1_700_000_000_100,
            pid: 1234,
            scope: "context".into(),
            message: "Node.Action.Succeeded".into(),
            details: serde_json::json!({}),
            recognition: None,
            action: Some(MaaActionDetail {
                action_id: 9,
                node_name: "ClaimDaily".into(),
                action: "Click".into(),
                success: true,
                rect: [100, 100, 50, 50],
                detail: serde_json::json!({}),
            }),
            frame: None,
            callback_us: 20,
            dropped_total: 0,
        };
        src.map_plugin_event(&act_ev, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].kind, "maa.action.done");

        let snap = src.telemetry_snapshot();
        assert!(!snap.standalone_capture_initialized);
        assert!(!snap.standalone_ocr_initialized);
        assert_eq!(snap.capture_frames_arrived, 0);
        assert_eq!(snap.ocr_calls, 0);
        assert_eq!(snap.maa_events_received, 2);
        assert_eq!(snap.maa_reco_hits, 1);
        assert_eq!(snap.maa_action_events, 1);
    }

    #[test]
    fn split_speaker_and_text_separates_arknights_left_name() {
        let lines = vec![
            OcrLine {
                text: "阿米娅".into(),
                confidence: 0.99,
                box_px: [200, 20, 80, 30],
            },
            OcrLine {
                text: "博士，前面就是撤离通道了！".into(),
                confidence: 0.98,
                box_px: [340, 22, 420, 32],
            },
        ];
        // crop starts at x=64 on 1280px wide frame -> speaker right edge = (64+280)/1280 = 0.268 <= 0.285
        let (spk, txt, conf) =
            split_speaker_and_text(&lines, 64, 150, 0.0, 1280.0, 0.285, 0.62, 0.35);
        assert_eq!(spk, "阿米娅");
        assert_eq!(txt, "博士，前面就是撤离通道了！");
        assert!(conf > 0.97);
    }
}
