use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use crossbeam_channel::RecvTimeoutError;
use dmc_capture::{
    CaptureConfig, DiffConfig, NamedRoi, WgcCaptureSession, WindowSelector, find_window,
    list_capturable_windows,
};
use dmc_maa_plugin::{DEFAULT_PIPE_NAME, DEFAULT_SHM_NAME, MaaPipeReceiver, ShmFrame};
use dmc_ocr::{OcrConfig, OcrEngine, OcrResult};
use image::{ImageBuffer, Rgb};
use serde::Serialize;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

#[derive(Parser, Debug)]
#[command(
    name = "dmc-signal-probe",
    about = "Signal layer probe for danmaku-companion (MAA plugin receiver & standalone WGC+OCR)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Listen for MaaFramework plugin events over Named Pipe and read cached frames from Shared Memory.
    Maa {
        #[arg(long, default_value = DEFAULT_PIPE_NAME)]
        pipe: String,
        #[arg(long, default_value = DEFAULT_SHM_NAME)]
        shm: String,
        /// Optional directory to save unique cached frames read from shared memory as PNG.
        #[arg(long)]
        save_frames_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 8)]
        max_saved_frames: usize,
        /// Stop automatically after this many seconds (0 = run until Ctrl+C).
        #[arg(long, default_value_t = 0)]
        duration_secs: u64,
        /// Stop automatically after receiving this many events (0 = unlimited).
        #[arg(long, default_value_t = 0)]
        max_events: u64,
        /// Optional path to also write JSONL output.
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// Capture a target window via WGC, crop ROI(s), suppress static frames, and run PP-OCR ONNX.
    Standalone {
        /// Target window handle (decimal or 0x hex).
        #[arg(long)]
        hwnd: Option<String>,
        /// Target window title substring (case-insensitive).
        #[arg(long)]
        title: Option<String>,
        /// Target process executable name (e.g. Endfield.exe, LimbusCompany.exe, msedge.exe).
        #[arg(long)]
        process: Option<String>,
        /// ROI spec `[name=][px:|norm:]x,y,w,h` (repeatable; default full window).
        #[arg(long = "roi")]
        rois: Vec<String>,
        /// Minimum capture interval in milliseconds.
        #[arg(long, default_value_t = 200)]
        interval_ms: u64,
        /// Fraction of sampled pixels that must change to trigger OCR (0.0..=1.0).
        #[arg(long, default_value_t = 0.005)]
        diff_threshold: f32,
        /// Mean absolute RGB delta threshold (0..=255).
        #[arg(long, default_value_t = 1.8)]
        mad_threshold: f32,
        /// Per-pixel average RGB channel delta threshold.
        #[arg(long, default_value_t = 12)]
        pixel_delta: u8,
        /// Disable WGC dirty-region short-circuit (for A/B testing).
        #[arg(long, default_value_t = false)]
        disable_dirty_check: bool,
        /// Directory containing PP-OCR ONNX models & dictionary.
        #[arg(long, default_value = "models/ppocrv5")]
        model_dir: PathBuf,
        /// Run DBNet text detection before recognition inside each ROI (default: rec-only).
        #[arg(long, default_value_t = false)]
        detect: bool,
        /// ONNX Runtime intra-op CPU threads.
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// Request DirectML EP (requires building dmc-ocr with `--features directml`).
        #[arg(long, default_value_t = false)]
        directml: bool,
        /// Capture + frame diff only, skip OCR inference.
        #[arg(long, default_value_t = false)]
        no_ocr: bool,
        /// Stop automatically after this many seconds (0 = run until Ctrl+C).
        #[arg(long, default_value_t = 0)]
        duration_secs: u64,
        /// Optional directory to save changed ROI crops as PNGs for inspection.
        #[arg(long)]
        save_crops_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 8)]
        max_saved_crops: usize,
        /// Optional path to also write JSONL output.
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// List visible non-cloaked capturable top-level windows as JSONL.
    Windows,

    /// Run PP-OCR ONNX directly on a local PNG/JPG image (smoke test & latency benchmark).
    OcrImage {
        #[arg(long)]
        image: PathBuf,
        #[arg(long, default_value = "models/ppocrv5")]
        model_dir: PathBuf,
        #[arg(long, default_value_t = false)]
        detect: bool,
        #[arg(long)]
        roi: Option<String>,
        #[arg(long, default_value_t = 4)]
        threads: usize,
        #[arg(long, default_value_t = 1)]
        repeat: usize,
    },
}

struct JsonlSink {
    file: Option<BufWriter<File>>,
}

impl JsonlSink {
    fn new(path: Option<&Path>) -> Result<Self> {
        let file = match path {
            Some(p) => {
                if let Some(parent) = p.parent()
                    && !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                let f = File::create(p)
                    .with_context(|| format!("failed to create output file {}", p.display()))?;
                Some(BufWriter::new(f))
            }
            None => None,
        };
        Ok(Self { file })
    }

    fn emit<T: Serialize>(&mut self, value: &T) -> Result<()> {
        let line = serde_json::to_string(value)?;
        println!("{line}");
        if let Some(f) = self.file.as_mut() {
            writeln!(f, "{line}")?;
            f.flush()?;
        }
        Ok(())
    }
}

fn filetime_to_100ns(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Returns cumulative `(kernel_us + user_us)` CPU time consumed by this process.
fn current_process_cpu_us() -> u64 {
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut create,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok.is_err() {
        return 0;
    }
    (filetime_to_100ns(kernel) + filetime_to_100ns(user)) / 10
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn sha256_prefix(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn save_shm_frame_png(frame: &ShmFrame, path: &Path) -> Result<()> {
    let w = frame.width;
    let h = frame.height;
    let ch = frame.channels as usize;
    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
    match ch {
        3 => {
            // MaaFramework / OpenCV raw Mat is BGR8.
            for (src, dst) in frame
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
            }
        }
        4 => {
            // BGRA8
            for (src, dst) in frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
            }
        }
        1 => {
            for (&g, dst) in frame.data.iter().zip(rgb.as_chunks_mut::<3>().0.iter_mut()) {
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
            }
        }
        _ => bail!("unsupported channel count {ch} in ShmFrame"),
    }
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_raw(w, h, rgb)
        .ok_or_else(|| anyhow::anyhow!("failed to build ImageBuffer {w}x{h}"))?;
    img.save(path)?;
    Ok(())
}

fn save_rgb_png(rgb: &[u8], w: u32, h: u32, path: &Path) -> Result<()> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_raw(w, h, rgb.to_vec())
        .ok_or_else(|| anyhow::anyhow!("failed to build RGB ImageBuffer {w}x{h}"))?;
    img.save(path)?;
    Ok(())
}

fn parse_hwnd(s: &str) -> Result<isize> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Ok(isize::from_str_radix(hex, 16)?)
    } else {
        Ok(t.parse::<isize>()?)
    }
}

fn run_maa(
    pipe: String,
    shm: String,
    save_frames_dir: Option<PathBuf>,
    max_saved_frames: usize,
    duration_secs: u64,
    max_events: u64,
    out: Option<PathBuf>,
) -> Result<()> {
    if let Some(dir) = &save_frames_dir {
        fs::create_dir_all(dir)?;
    }
    let mut sink = JsonlSink::new(out.as_deref())?;
    let mut receiver = MaaPipeReceiver::start(&pipe, &shm)
        .map_err(|e| anyhow::anyhow!("failed to start MAA pipe server: {e}"))?;

    sink.emit(&serde_json::json!({
        "kind": "probe_started",
        "mode": "maa",
        "pipe": pipe,
        "shm": shm,
        "duration_secs": duration_secs,
        "max_events": max_events,
    }))?;

    let start = Instant::now();
    let deadline = if duration_secs > 0 {
        Some(start + Duration::from_secs(duration_secs))
    } else {
        None
    };

    let mut total_events: u64 = 0;
    let mut reco_events: u64 = 0;
    let mut action_events: u64 = 0;
    let mut task_events: u64 = 0;
    let mut ctrl_events: u64 = 0;
    let mut frames_seen: u64 = 0;
    let mut frames_unique_written: u64 = 0;
    let mut frames_reused: u64 = 0;
    let mut frames_verified_in_shm: u64 = 0;
    let mut saved_frame_seqs = HashSet::<u64>::new();
    let mut saved_paths = Vec::<String>::new();
    let mut cb_us_sum: u64 = 0;
    let mut cb_us_max: u64 = 0;
    let mut dropped_total: u64 = 0;

    loop {
        if let Some(dl) = deadline
            && Instant::now() >= dl {
                break;
            }
        if max_events > 0 && total_events >= max_events {
            break;
        }

        match receiver.receiver().recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => {
                total_events += 1;
                cb_us_sum += ev.callback_us;
                cb_us_max = cb_us_max.max(ev.callback_us);
                dropped_total = dropped_total.max(ev.dropped_total);

                if ev.message.starts_with("Node.Recognition.") {
                    reco_events += 1;
                } else if ev.message.starts_with("Node.Action.") {
                    action_events += 1;
                } else if ev.message.starts_with("Tasker.Task.") {
                    task_events += 1;
                } else if ev.message.starts_with("Controller.") {
                    ctrl_events += 1;
                }

                let mut frame_verified: Option<bool> = None;
                let mut frame_sha256: Option<String> = None;
                let mut saved_frame_path: Option<String> = None;

                if let Some(fref) = &ev.frame {
                    frames_seen += 1;
                    if fref.reused {
                        frames_reused += 1;
                    } else {
                        frames_unique_written += 1;
                    }
                    if let Some(frame) = receiver.read_frame(fref) {
                        frame_verified = Some(true);
                        frames_verified_in_shm += 1;
                        frame_sha256 = Some(sha256_prefix(&frame.data));

                        if let Some(dir) = &save_frames_dir
                            && saved_paths.len() < max_saved_frames
                                && saved_frame_seqs.insert(frame.seq)
                            {
                                let filename = format!(
                                    "maa_frame_seq{:04}_{}x{}.png",
                                    frame.seq, frame.width, frame.height
                                );
                                let path = dir.join(filename);
                                if save_shm_frame_png(&frame, &path).is_ok() {
                                    let pstr = path.to_string_lossy().into_owned();
                                    saved_paths.push(pstr.clone());
                                    saved_frame_path = Some(pstr);
                                }
                            }
                    } else {
                        frame_verified = Some(false);
                    }
                }

                sink.emit(&serde_json::json!({
                    "kind": "maa_event",
                    "event": ev,
                    "frame_verified": frame_verified,
                    "frame_sha256_prefix": frame_sha256,
                    "saved_frame_path": saved_frame_path,
                }))?;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    receiver.stop();
    let avg_cb_us = if total_events > 0 {
        cb_us_sum as f64 / total_events as f64
    } else {
        0.0
    };
    sink.emit(&serde_json::json!({
        "kind": "probe_summary",
        "mode": "maa",
        "wall_secs": start.elapsed().as_secs_f64(),
        "total_events": total_events,
        "recognition_events": reco_events,
        "action_events": action_events,
        "task_events": task_events,
        "controller_events": ctrl_events,
        "frames_seen": frames_seen,
        "frames_unique_written": frames_unique_written,
        "frames_reused": frames_reused,
        "frames_verified_in_shm": frames_verified_in_shm,
        "avg_callback_us": avg_cb_us,
        "max_callback_us": cb_us_max,
        "dropped_total": dropped_total,
        "saved_frames": saved_paths,
    }))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_standalone(
    hwnd: Option<String>,
    title: Option<String>,
    process: Option<String>,
    rois: Vec<String>,
    interval_ms: u64,
    diff_threshold: f32,
    mad_threshold: f32,
    pixel_delta: u8,
    disable_dirty_check: bool,
    model_dir: PathBuf,
    detect: bool,
    threads: usize,
    directml: bool,
    no_ocr: bool,
    duration_secs: u64,
    save_crops_dir: Option<PathBuf>,
    max_saved_crops: usize,
    out: Option<PathBuf>,
) -> Result<()> {
    let selector = if let Some(h) = hwnd {
        WindowSelector::Hwnd(parse_hwnd(&h)?)
    } else if let Some(t) = title {
        WindowSelector::TitleContains(t)
    } else if let Some(p) = process {
        WindowSelector::ProcessName(p)
    } else {
        bail!("must specify one of --hwnd, --title, or --process");
    };

    let win = find_window(&selector)?;
    let parsed_rois = if rois.is_empty() {
        vec![NamedRoi::full()]
    } else {
        rois.iter()
            .map(|r| NamedRoi::parse(r))
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    if let Some(dir) = &save_crops_dir {
        fs::create_dir_all(dir)?;
    }
    let mut sink = JsonlSink::new(out.as_deref())?;

    let mut ocr_engine = if no_ocr {
        None
    } else {
        let mut cfg = OcrConfig::from_model_dir(&model_dir, detect, threads)?;
        cfg.use_directml = directml;
        Some(OcrEngine::new(cfg)?)
    };

    let mut cap_cfg = CaptureConfig::new(win.hwnd, parsed_rois.clone());
    cap_cfg.min_interval = Duration::from_millis(interval_ms);
    cap_cfg.use_dirty_regions = !disable_dirty_check;
    cap_cfg.diff = DiffConfig {
        pixel_delta_threshold: pixel_delta,
        changed_ratio_threshold: diff_threshold,
        mad_threshold,
        sample_stride: 2,
    };

    let mut session = WgcCaptureSession::start(cap_cfg)?;

    sink.emit(&serde_json::json!({
        "kind": "probe_started",
        "mode": "standalone",
        "window": win,
        "rois": parsed_rois,
        "interval_ms": interval_ms,
        "detect": detect,
        "no_ocr": no_ocr,
        "use_dirty_regions": !disable_dirty_check,
        "duration_secs": duration_secs,
    }))?;

    let start = Instant::now();
    let deadline = if duration_secs > 0 {
        Some(start + Duration::from_secs(duration_secs))
    } else {
        None
    };

    let cpu_start_us = current_process_cpu_us();
    let mut last_tick = Instant::now();
    let mut last_tick_cpu_us = cpu_start_us;
    let mut ocr_runs_in_tick: u64 = 0;
    let mut idle_tick_cpu_pcts = Vec::<f64>::new();
    let mut active_tick_cpu_pcts = Vec::<f64>::new();

    let mut capture_ms_samples = Vec::<f64>::new();
    let mut ocr_ms_samples = Vec::<f64>::new();
    let mut det_ms_samples = Vec::<f64>::new();
    let mut rec_ms_samples = Vec::<f64>::new();
    let mut saved_crops = Vec::<String>::new();

    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(1.0);

    loop {
        if let Some(dl) = deadline
            && Instant::now() >= dl {
                break;
            }

        // Sample per-second CPU utilization to separate active vs idle (static frame) CPU %.
        if last_tick.elapsed() >= Duration::from_secs(1) {
            let dt_us = last_tick.elapsed().as_micros() as f64;
            let now_cpu_us = current_process_cpu_us();
            let dcpu_us = now_cpu_us.saturating_sub(last_tick_cpu_us) as f64;
            let single_core_pct = (dcpu_us / dt_us.max(1.0)) * 100.0;
            if ocr_runs_in_tick == 0 {
                idle_tick_cpu_pcts.push(single_core_pct);
            } else {
                active_tick_cpu_pcts.push(single_core_pct);
            }
            last_tick = Instant::now();
            last_tick_cpu_us = now_cpu_us;
            ocr_runs_in_tick = 0;
        }

        match session.receiver().recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => {
                let capture_ms = frame.capture_us as f64 / 1000.0;
                capture_ms_samples.push(capture_ms);

                let ocr: Option<OcrResult> = match ocr_engine.as_mut() {
                    Some(engine) => {
                        let res =
                            engine.run_rgb(&frame.rgb, frame.rect.width, frame.rect.height, detect)?;
                        ocr_ms_samples.push(res.total_ms);
                        det_ms_samples.push(res.det_ms);
                        rec_ms_samples.push(res.rec_ms);
                        ocr_runs_in_tick += 1;
                        Some(res)
                    }
                    None => None,
                };

                let mut saved_crop_path = None;
                if let Some(dir) = &save_crops_dir
                    && saved_crops.len() < max_saved_crops {
                        let filename = format!(
                            "crop_seq{:04}_{}_{}x{}.png",
                            frame.seq, frame.roi_name, frame.rect.width, frame.rect.height
                        );
                        let p = dir.join(filename);
                        if save_rgb_png(&frame.rgb, frame.rect.width, frame.rect.height, &p).is_ok()
                        {
                            let ps = p.to_string_lossy().into_owned();
                            saved_crops.push(ps.clone());
                            saved_crop_path = Some(ps);
                        }
                    }

                sink.emit(&serde_json::json!({
                    "kind": if ocr.is_some() { "ocr_hit" } else { "roi_change" },
                    "seq": frame.seq,
                    "timestamp_ms": frame.timestamp_ms,
                    "window_title": win.title,
                    "process_name": win.process_name,
                    "hwnd": win.hwnd,
                    "roi_name": frame.roi_name,
                    "rect": frame.rect,
                    "frame_size": [frame.frame_width, frame.frame_height],
                    "capture_ms": capture_ms,
                    "diff_ratio": frame.diff_ratio,
                    "diff_mad": frame.diff_mad,
                    "dirty_hit": frame.dirty_hit,
                    "ocr": ocr,
                    "saved_crop_path": saved_crop_path,
                }))?;
            }
            Err(RecvTimeoutError::Timeout) => {
                if session.stats().closed {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    session.stop();
    let wall_secs = start.elapsed().as_secs_f64();
    let total_cpu_us = current_process_cpu_us().saturating_sub(cpu_start_us);
    let total_cpu_ms = total_cpu_us as f64 / 1000.0;
    let avg_single_core_pct = if wall_secs > 0.0 {
        (total_cpu_ms / (wall_secs * 1000.0)) * 100.0
    } else {
        0.0
    };
    let avg_machine_pct = avg_single_core_pct / logical_cpus;

    let idle_cpu_single_core_pct = if !idle_tick_cpu_pcts.is_empty() {
        Some(idle_tick_cpu_pcts.iter().sum::<f64>() / idle_tick_cpu_pcts.len() as f64)
    } else {
        None
    };
    let idle_cpu_machine_pct = idle_cpu_single_core_pct.map(|v| v / logical_cpus);

    capture_ms_samples.sort_by(|a, b| a.total_cmp(b));
    ocr_ms_samples.sort_by(|a, b| a.total_cmp(b));

    let avg = |xs: &[f64]| -> f64 {
        if xs.is_empty() {
            0.0
        } else {
            xs.iter().sum::<f64>() / xs.len() as f64
        }
    };

    sink.emit(&serde_json::json!({
        "kind": "probe_summary",
        "mode": "standalone",
        "wall_secs": wall_secs,
        "logical_cpus": logical_cpus as u32,
        "process_cpu_ms": total_cpu_ms,
        "avg_cpu_pct_single_core": avg_single_core_pct,
        "avg_cpu_pct_machine": avg_machine_pct,
        "idle_ticks": idle_tick_cpu_pcts.len(),
        "active_ticks": active_tick_cpu_pcts.len(),
        "idle_cpu_pct_single_core": idle_cpu_single_core_pct,
        "idle_cpu_pct_machine": idle_cpu_machine_pct,
        "capture_stats": session.stats(),
        "ocr_runs": ocr_ms_samples.len(),
        "capture_ms_avg": avg(&capture_ms_samples),
        "capture_ms_p50": percentile(&capture_ms_samples, 0.50),
        "capture_ms_p95": percentile(&capture_ms_samples, 0.95),
        "ocr_ms_avg": avg(&ocr_ms_samples),
        "ocr_ms_p50": percentile(&ocr_ms_samples, 0.50),
        "ocr_ms_p95": percentile(&ocr_ms_samples, 0.95),
        "det_ms_avg": avg(&det_ms_samples),
        "rec_ms_avg": avg(&rec_ms_samples),
        "saved_crops": saved_crops,
    }))?;
    Ok(())
}

fn run_ocr_image(
    image_path: PathBuf,
    model_dir: PathBuf,
    detect: bool,
    roi: Option<String>,
    threads: usize,
    repeat: usize,
) -> Result<()> {
    let img = image::open(&image_path)
        .with_context(|| format!("failed to open image {}", image_path.display()))?
        .to_rgb8();
    let (img_w, img_h) = img.dimensions();

    let (rgb, w, h) = if let Some(spec) = roi {
        let parsed = NamedRoi::parse(&spec)?;
        let rect = parsed
            .rect
            .resolve(img_w, img_h)
            .ok_or_else(|| anyhow::anyhow!("ROI `{spec}` out of bounds for {img_w}x{img_h}"))?;
        let crop = dmc_ocr::crop_rgb(img.as_raw(), img_w, img_h, rect.x, rect.y, rect.width, rect.height)
            .ok_or_else(|| anyhow::anyhow!("crop failed"))?;
        (crop, rect.width, rect.height)
    } else {
        (img.into_raw(), img_w, img_h)
    };

    let cfg = OcrConfig::from_model_dir(&model_dir, detect, threads)?;
    let mut engine = OcrEngine::new(cfg)?;

    let mut timings = Vec::new();
    let mut last_res = None;
    for _ in 0..repeat.max(1) {
        let res = engine.run_rgb(&rgb, w, h, detect)?;
        timings.push(res.total_ms);
        last_res = Some(res);
    }

    let avg_ms = timings.iter().sum::<f64>() / timings.len() as f64;
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "kind": "ocr_image",
            "image": image_path,
            "size": [w, h],
            "detect": detect,
            "repeat": timings.len(),
            "avg_total_ms": avg_ms,
            "timings_ms": timings,
            "result": last_res,
        }))?
    );
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Maa {
            pipe,
            shm,
            save_frames_dir,
            max_saved_frames,
            duration_secs,
            max_events,
            out,
        } => run_maa(
            pipe,
            shm,
            save_frames_dir,
            max_saved_frames,
            duration_secs,
            max_events,
            out,
        ),
        Commands::Standalone {
            hwnd,
            title,
            process,
            rois,
            interval_ms,
            diff_threshold,
            mad_threshold,
            pixel_delta,
            disable_dirty_check,
            model_dir,
            detect,
            threads,
            directml,
            no_ocr,
            duration_secs,
            save_crops_dir,
            max_saved_crops,
            out,
        } => run_standalone(
            hwnd,
            title,
            process,
            rois,
            interval_ms,
            diff_threshold,
            mad_threshold,
            pixel_delta,
            disable_dirty_check,
            model_dir,
            detect,
            threads,
            directml,
            no_ocr,
            duration_secs,
            save_crops_dir,
            max_saved_crops,
            out,
        ),
        Commands::Windows => {
            for w in list_capturable_windows()? {
                println!("{}", serde_json::to_string(&w)?);
            }
            Ok(())
        }
        Commands::OcrImage {
            image,
            model_dir,
            detect,
            roi,
            threads,
            repeat,
        } => run_ocr_image(image, model_dir, detect, roi, threads, repeat),
    }
}
