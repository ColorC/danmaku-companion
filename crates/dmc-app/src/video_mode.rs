//! Video-mode playback driver (`dmc video`): follows an external mpv player via Windows Named Pipe
//! JSON IPC (`time-pos` / `pause`), looks up an offline W4 video-time -> story anchor table, and
//! dispatches synchronized fixed danmaku + AI voice clips to `dmc-overlay` and `dmc-audio`.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use dmc_audio::AudioEngine;
use dmc_core::{ContentPack, Event, EventSource, ResolvedAction, ScheduledAction, TriggerEngine};
use dmc_overlay::{
    run_overlay_loop, DanmakuMeta, FollowTarget, OverlayCommand, OverlayConfig, OverlayEvent,
    OverlayHandle, OverlaySettings,
};
use serde::Deserialize;
use tracing::{info, warn};

use crate::pack_meta::FixedMetaIndex;

/// Offline video-time -> story anchor entry (compatible with W4 `dmc-align align` `.anchors.jsonl`).
#[derive(Debug, Clone, Deserialize)]
pub struct OfflineAnchor {
    pub story_id: String,
    pub line_index: u32,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    #[serde(default)]
    pub speaker: String,
    #[serde(default)]
    pub ref_text: String,
}

impl OfflineAnchor {
    pub fn t_start_secs(&self) -> f64 {
        (self.t_start_ms as f64) / 1000.0
    }

    pub fn t_end_secs(&self) -> f64 {
        (self.t_end_ms as f64) / 1000.0
    }
}

pub fn load_offline_anchors(path: &Path) -> Result<Vec<OfflineAnchor>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read anchors '{}': {e}", path.display()))?;
    let mut anchors = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let rec: OfflineAnchor = serde_json::from_str(line).map_err(|e| {
            format!(
                "anchors JSONL parse error in '{}' line {}: {e}",
                path.display(),
                idx + 1
            )
        })?;
        anchors.push(rec);
    }
    anchors.sort_by_key(|a| (a.t_start_ms, a.line_index));
    Ok(anchors)
}

#[derive(Debug, Clone)]
pub struct VideoModeArgs {
    pub pack: PathBuf,
    pub anchors: PathBuf,
    pub mpv_pipe: String,
    pub follow: FollowTarget,
    pub game_override: Option<String>,
    pub settings: bool,
    pub no_audio: bool,
    pub no_voice: bool,
    pub no_danmaku: bool,
    pub density: Option<f32>,
    pub max_visible: Option<usize>,
    pub no_merge: bool,
    pub stop_after_secs: Option<f64>,
    pub ready_file: Option<PathBuf>,
    pub event_log: Option<PathBuf>,
    pub dry_run_range: Option<(f64, f64)>,
}

struct QueuedAction {
    action: ScheduledAction,
    seq: u64,
    anchor_valid_until: f64,
}

impl PartialEq for QueuedAction {
    fn eq(&self, other: &Self) -> bool {
        self.action.fire_at.to_bits() == other.action.fire_at.to_bits() && self.seq == other.seq
    }
}
impl Eq for QueuedAction {}

impl PartialOrd for QueuedAction {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueuedAction {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .action
            .fire_at
            .total_cmp(&self.action.fire_at)
            .then_with(|| self.action.priority.cmp(&other.action.priority))
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct MpvIpcClient {
    reader: BufReader<File>,
    writer: File,
    next_req_id: u64,
}

impl MpvIpcClient {
    fn connect_with_retry(pipe_path: &str, timeout: Duration) -> Result<Self, String> {
        let deadline = Instant::now() + timeout;
        let mut last_err = String::new();
        while Instant::now() < deadline {
            match OpenOptions::new().read(true).write(true).open(pipe_path) {
                Ok(file) => {
                    let reader_file = file
                        .try_clone()
                        .map_err(|e| format!("failed to clone mpv pipe handle: {e}"))?;
                    return Ok(Self {
                        reader: BufReader::new(reader_file),
                        writer: file,
                        next_req_id: 1,
                    });
                }
                Err(err) => {
                    last_err = err.to_string();
                    thread::sleep(Duration::from_millis(120));
                }
            }
        }
        Err(format!(
            "timed out connecting to mpv IPC pipe '{pipe_path}': {last_err}"
        ))
    }

    fn get_property(&mut self, name: &str) -> Result<Option<serde_json::Value>, String> {
        let req_id = self.next_req_id;
        self.next_req_id += 1;
        let cmd = serde_json::json!({
            "command": ["get_property", name],
            "request_id": req_id,
        });
        let mut line = cmd.to_string();
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|e| format!("mpv IPC write failed: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("mpv IPC flush failed: {e}"))?;

        let mut buf = String::new();
        for _ in 0..64 {
            buf.clear();
            let n = self
                .reader
                .read_line(&mut buf)
                .map_err(|e| format!("mpv IPC read failed: {e}"))?;
            if n == 0 {
                return Err("mpv IPC pipe closed (EOF)".to_owned());
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(buf.trim()) else {
                continue;
            };
            if val.get("request_id").and_then(|v| v.as_u64()) == Some(req_id) {
                if val.get("error").and_then(|v| v.as_str()) == Some("success") {
                    return Ok(val.get("data").cloned());
                }
                return Ok(None);
            }
        }
        Ok(None)
    }

    fn poll_playback(&mut self) -> Result<(Option<f64>, bool), String> {
        let time_pos = self.get_property("time-pos")?.and_then(|v| v.as_f64());
        let paused = self
            .get_property("pause")?
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Ok((time_pos, paused))
    }
}

/// Pure anchor-timeline cursor so seek & range handling is unit-testable without mpv/GUI.
pub struct VideoAnchorCursor {
    anchors: Vec<OfflineAnchor>,
    next_idx: usize,
    initialized: bool,
    last_time_pos: f64,
}

impl VideoAnchorCursor {
    pub fn new(anchors: Vec<OfflineAnchor>) -> Self {
        Self {
            anchors,
            next_idx: 0,
            initialized: false,
            last_time_pos: 0.0,
        }
    }

    /// Advance cursor to `time_pos` seconds. Returns `(seek_reset_happened, newly_entered_anchors)`.
    pub fn update(&mut self, time_pos: f64) -> (bool, Vec<&OfflineAnchor>) {
        if !self.initialized {
            self.initialized = true;
            self.last_time_pos = time_pos;
            // Skip anchors that already finished before our initial start position.
            self.next_idx = self
                .anchors
                .partition_point(|a| a.t_end_secs() < time_pos - 0.15);
            let mut due = Vec::new();
            while self.next_idx < self.anchors.len()
                && self.anchors[self.next_idx].t_start_secs() <= time_pos + 0.05
            {
                due.push(&self.anchors[self.next_idx]);
                self.next_idx += 1;
            }
            return (false, due);
        }

        let delta = time_pos - self.last_time_pos;
        self.last_time_pos = time_pos;

        // Backward seek > 1.5s or forward jump > 3.5s -> resync cursor cleanly.
        if delta < -1.5 || delta > 3.5 {
            self.next_idx = self
                .anchors
                .partition_point(|a| a.t_end_secs() < time_pos - 0.15);
            let mut due = Vec::new();
            while self.next_idx < self.anchors.len()
                && self.anchors[self.next_idx].t_start_secs() <= time_pos + 0.05
            {
                due.push(&self.anchors[self.next_idx]);
                self.next_idx += 1;
            }
            return (true, due);
        }

        let mut due = Vec::new();
        while self.next_idx < self.anchors.len()
            && self.anchors[self.next_idx].t_start_secs() <= time_pos + 0.02
        {
            due.push(&self.anchors[self.next_idx]);
            self.next_idx += 1;
        }
        (false, due)
    }

    /// Next upcoming anchor start timestamp (if any), used to bound danmaku deferral windows.
    pub fn next_anchor_start_secs(&self) -> Option<f64> {
        self.anchors
            .get(self.next_idx)
            .map(OfflineAnchor::t_start_secs)
    }
}

pub fn run_video_mode(args: VideoModeArgs) -> Result<(), String> {
    let pack = ContentPack::load_dir(&args.pack).map_err(|e| e.to_string())?;
    pack.validate_assets().map_err(|e| e.to_string())?;
    let anchors = load_offline_anchors(&args.anchors)?;
    let game = args
        .game_override
        .clone()
        .unwrap_or_else(|| pack.manifest.game.clone());

    info!(
        "video mode loaded pack '{}' ({} fixed danmaku, {} voice lines) and {} offline anchors",
        pack.manifest.name,
        pack.fixed_danmaku.len(),
        pack.voice_lines.len(),
        anchors.len()
    );

    if let Some((start_s, end_s)) = args.dry_run_range {
        return run_dry_run(&pack, &anchors, &game, start_s, end_s, &args);
    }

    let mut engine = TriggerEngine::new();
    engine.load_pack(&pack);
    engine.set_fixed_danmaku_enabled(!args.no_danmaku);
    engine.set_voice_enabled(!args.no_voice);
    let initial_rules = engine.rule_statuses();

    let mut initial_settings = OverlaySettings::default();
    initial_settings.audio_muted = args.no_audio;
    initial_settings.rules = initial_rules;
    if let Some(d) = args.density {
        initial_settings.layout.density = d.clamp(0.1, 1.0);
    }
    if let Some(cap) = args.max_visible {
        initial_settings.layout.max_visible_override = Some(cap.clamp(1, 200));
    }
    if args.no_merge {
        initial_settings.layout.merge_duplicates = false;
    }

    let config = OverlayConfig {
        follow: args.follow.clone(),
        open_settings_on_start: args.settings,
        initial_settings,
    };

    run_overlay_loop(config, move |handle, ev_rx| {
        thread::spawn(move || {
            run_video_driver(pack, anchors, game, engine, handle, ev_rx, args);
        });
    })
}

fn run_dry_run(
    pack: &ContentPack,
    anchors: &[OfflineAnchor],
    game: &str,
    start_s: f64,
    end_s: f64,
    args: &VideoModeArgs,
) -> Result<(), String> {
    let mut engine = TriggerEngine::new();
    engine.load_pack(pack);
    engine.set_fixed_danmaku_enabled(!args.no_danmaku);
    engine.set_voice_enabled(!args.no_voice);

    let mut cursor = VideoAnchorCursor::new(anchors.to_vec());
    let mut danmaku_cnt = 0usize;
    let mut voice_cnt = 0usize;
    let mut anchor_cnt = 0usize;

    let mut t = start_s;
    while t <= end_s + 1e-6 {
        let (_seek, due) = cursor.update(t);
        for a in due {
            anchor_cnt += 1;
            let ev = Event::new(EventSource::VideoIpc, game, "story_line", a.t_start_secs())
                .with_field("story_id", a.story_id.clone())
                .with_field("line_index", a.line_index as i64);
            let acts = engine.process(&ev);
            println!(
                "[video={:7.2}s] ANCHOR {}#{} ({}) -> {} action(s)",
                a.t_start_secs(),
                a.story_id,
                a.line_index,
                a.speaker,
                acts.len()
            );
            for act in acts {
                match &act.action {
                    ResolvedAction::Danmaku(d) => {
                        danmaku_cnt += 1;
                        println!("   +@{:7.2}s DANMAKU({:?}) \"{}\"", act.fire_at, d.mode, d.text);
                    }
                    ResolvedAction::Audio(aud) => {
                        voice_cnt += 1;
                        println!("   +@{:7.2}s VOICE {}", act.fire_at, aud.asset);
                    }
                    ResolvedAction::Image(img) => {
                        println!("   +@{:7.2}s IMAGE {}", act.fire_at, img.asset);
                    }
                    ResolvedAction::CancelPending(_) => {}
                }
            }
        }
        t += 0.1;
    }
    println!(
        "video dry-run [{start_s:.1}s..{end_s:.1}s]: 命中 {anchor_cnt} 锚点，产出 {danmaku_cnt} 条弹幕、{voice_cnt} 条台词配音。"
    );
    Ok(())
}

fn write_log_line(log_file: &mut Option<File>, obj: &serde_json::Value) {
    if let Some(f) = log_file.as_mut() {
        let _ = writeln!(f, "{obj}");
        let _ = f.flush();
    }
}

fn run_video_driver(
    pack: ContentPack,
    anchors: Vec<OfflineAnchor>,
    game: String,
    mut engine: TriggerEngine,
    overlay: OverlayHandle,
    ev_rx: Receiver<OverlayEvent>,
    args: VideoModeArgs,
) {
    let mut log_file = args.event_log.as_ref().and_then(|p| {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        File::create(p).ok()
    });

    // Wait briefly for overlay window readiness.
    let wait_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < wait_deadline {
        match ev_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(OverlayEvent::Ready {
                overlay_hwnd,
                settings_hwnd,
                ex_style,
            }) => {
                if let Some(path) = &args.ready_file {
                    let payload = serde_json::json!({
                        "overlay_hwnd": overlay_hwnd,
                        "overlay_hwnd_hex": format!("0x{overlay_hwnd:X}"),
                        "settings_hwnd": settings_hwnd,
                        "ex_style": ex_style,
                        "ex_style_hex": format!("0x{ex_style:08X}"),
                        "click_through_and_noactivate": dmc_overlay::win32::has_required_overlay_styles(ex_style),
                    });
                    if let Err(err) = std::fs::write(path, payload.to_string()) {
                        warn!("failed to write ready_file '{}': {err}", path.display());
                    }
                }
                break;
            }
            Ok(_) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
        }
    }

    let mut mpv = match MpvIpcClient::connect_with_retry(&args.mpv_pipe, Duration::from_secs(20)) {
        Ok(c) => {
            info!("connected to mpv IPC pipe '{}'", args.mpv_pipe);
            c
        }
        Err(err) => {
            warn!("{err}; shutting down video mode");
            let _ = overlay.send(OverlayCommand::Shutdown);
            return;
        }
    };

    let mut audio = if args.no_audio {
        AudioEngine::disabled()
    } else {
        AudioEngine::new()
    };

    let mut cursor = VideoAnchorCursor::new(anchors);
    let mut fixed_meta = FixedMetaIndex::load_from_pack(&pack);
    info!(
        "fixed danmaku heat metadata loaded (explicit_weight_or_merged={})",
        fixed_meta.has_explicit_meta()
    );
    let mut pending_actions: BinaryHeap<QueuedAction> = BinaryHeap::new();
    let mut seq = 0u64;
    let wall_start = Instant::now();

    loop {
        if let Some(limit) = args.stop_after_secs {
            if wall_start.elapsed().as_secs_f64() >= limit {
                info!("video mode reached --stop-after {limit:.1}s; shutting down cleanly");
                break;
            }
        }

        // Drain UI events from settings window.
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                OverlayEvent::RuleToggled { rule_id, enabled } => {
                    engine.set_rule_enabled(&rule_id, enabled);
                }
                OverlayEvent::AudioMuteChanged(muted) => {
                    audio.set_muted(muted);
                }
                OverlayEvent::SettingsChanged(_) | OverlayEvent::Ready { .. } => {}
            }
        }

        let (time_pos_opt, paused) = match mpv.poll_playback() {
            Ok(v) => v,
            Err(err) => {
                info!("mpv IPC disconnected ({err}); exiting video mode");
                break;
            }
        };

        if let Some(time_pos) = time_pos_opt {
            if !paused {
                let (seek_reset, due_anchors) = cursor.update(time_pos);
                let due_anchors: Vec<OfflineAnchor> = due_anchors.into_iter().cloned().collect();
                let next_anchor_t = cursor.next_anchor_start_secs();
                if seek_reset {
                    pending_actions.clear();
                    audio.stop_track(dmc_core::AudioTrackKind::Voice);
                    engine.reset_session(Some(&game));
                    info!("mpv seek detected -> resynced anchor timeline to {time_pos:.2}s");
                }

                for anchor in &due_anchors {
                    let ev = Event::new(EventSource::VideoIpc, &game, "story_line", time_pos)
                        .with_field("story_id", anchor.story_id.clone())
                        .with_field("line_index", anchor.line_index as i64);
                    let actions = engine.process(&ev);
                    // Anchor validity window: until the line finishes / next line starts + 1.5s reaction grace.
                    let anchor_end = next_anchor_t
                        .unwrap_or(anchor.t_end_secs())
                        .max(anchor.t_end_secs())
                        .max(time_pos + 2.0);
                    let anchor_valid_until = anchor_end + 1.5;
                    info!(
                        "[mpv={:.2}s] anchor {}#{} ({}) -> {} action(s)",
                        time_pos,
                        anchor.story_id,
                        anchor.line_index,
                        anchor.speaker,
                        actions.len()
                    );
                    write_log_line(
                        &mut log_file,
                        &serde_json::json!({
                            "wall_s": (wall_start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                            "video_s": (time_pos * 1000.0).round() / 1000.0,
                            "kind": "anchor",
                            "story_id": anchor.story_id,
                            "line_index": anchor.line_index,
                            "speaker": anchor.speaker,
                            "ref_text": anchor.ref_text,
                            "actions_scheduled": actions.len(),
                        }),
                    );
                    for act in actions {
                        seq += 1;
                        pending_actions.push(QueuedAction {
                            action: act,
                            seq,
                            anchor_valid_until,
                        });
                    }
                }

                while let Some(top) = pending_actions.peek() {
                    if top.action.fire_at > time_pos {
                        break;
                    }
                    let queued = pending_actions.pop().unwrap();
                    match queued.action.action {
                        ResolvedAction::Danmaku(d) => {
                            let heat = fixed_meta.take_for_rule(&queued.action.rule_id, &d.text);
                            let max_delay = (queued.anchor_valid_until - time_pos).clamp(0.4, 2.5);
                            let meta = DanmakuMeta {
                                merged_count: heat.merged_count,
                                weight: heat.weight,
                                priority: queued.action.priority,
                                max_delay_secs: Some(max_delay),
                                anchor_id: Some(queued.action.rule_id.clone()),
                            };
                            write_log_line(
                                &mut log_file,
                                &serde_json::json!({
                                    "wall_s": (wall_start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                                    "video_s": (time_pos * 1000.0).round() / 1000.0,
                                    "kind": "danmaku",
                                    "rule_id": queued.action.rule_id,
                                    "text": d.text,
                                    "weight": meta.weight,
                                    "merged_count": meta.merged_count,
                                }),
                            );
                            if overlay
                                .send(OverlayCommand::SpawnDanmakuWithMeta { action: d, meta })
                                .is_err()
                            {
                                audio.stop_all();
                                return;
                            }
                        }
                        ResolvedAction::Image(img) => match pack.resolve_asset(&img.asset) {
                            Ok(resolved_path) => {
                                if overlay
                                    .send(OverlayCommand::SpawnImage {
                                        action: img,
                                        resolved_path,
                                    })
                                    .is_err()
                                {
                                    audio.stop_all();
                                    return;
                                }
                            }
                            Err(err) => warn!("invalid image asset '{}': {err}", img.asset),
                        },
                        ResolvedAction::Audio(aud) => match pack.resolve_asset(&aud.asset) {
                            Ok(resolved_path) => {
                                write_log_line(
                                    &mut log_file,
                                    &serde_json::json!({
                                        "wall_s": (wall_start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                                        "video_s": (time_pos * 1000.0).round() / 1000.0,
                                        "kind": "voice",
                                        "rule_id": queued.action.rule_id,
                                        "asset": aud.asset,
                                    }),
                                );
                                if let Err(err) = audio.play_action(&aud, &resolved_path) {
                                    warn!("audio play failed for '{}': {err}", aud.asset);
                                }
                            }
                            Err(err) => warn!("invalid audio asset '{}': {err}", aud.asset),
                        },
                        ResolvedAction::CancelPending(cancel) => {
                            pending_actions.retain(|q| {
                                q.action.fire_at <= time_pos
                                    || (!cancel.rule_ids.is_empty()
                                        && !cancel.rule_ids.contains(&q.action.rule_id))
                            });
                            if cancel.clear_on_screen {
                                let _ = overlay.send(OverlayCommand::ClearAll);
                            }
                        }
                    }
                }
            }
        }

        audio.tick();
        thread::sleep(Duration::from_millis(45));
    }

    audio.stop_all();
    let _ = overlay.send(OverlayCommand::Shutdown);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_anchor(line: u32, start_ms: u64, end_ms: u64) -> OfflineAnchor {
        OfflineAnchor {
            story_id: "level_st_14-01".to_owned(),
            line_index: line,
            t_start_ms: start_ms,
            t_end_ms: end_ms,
            speaker: "阿米娅".to_owned(),
            ref_text: format!("line {line}"),
        }
    }

    #[test]
    fn cursor_skips_past_lines_on_mid_video_start_and_handles_seek_back() {
        let anchors = vec![
            mk_anchor(1, 10_000, 14_000),
            mk_anchor(2, 15_000, 20_000),
            mk_anchor(3, 21_000, 26_000),
            mk_anchor(4, 27_000, 32_000),
        ];
        let mut cursor = VideoAnchorCursor::new(anchors);

        // Start mid-video at 16.0s -> line 1 skipped, line 2 fires immediately
        let (reset, due) = cursor.update(16.0);
        assert!(!reset);
        assert_eq!(due.iter().map(|a| a.line_index).collect::<Vec<_>>(), vec![2]);

        // Advance smoothly in small playback steps to 21.1s -> line 3 fires without reset
        let (reset, due) = cursor.update(18.5);
        assert!(!reset);
        assert!(due.is_empty());
        let (reset, due) = cursor.update(21.1);
        assert!(!reset);
        assert_eq!(due.iter().map(|a| a.line_index).collect::<Vec<_>>(), vec![3]);

        // Forward jump > 3.5s -> triggers seek reset and fires line 4
        let (reset, due) = cursor.update(27.5);
        assert!(reset);
        assert_eq!(due.iter().map(|a| a.line_index).collect::<Vec<_>>(), vec![4]);

        // Seek back to 10.5s -> triggers seek_reset and fires line 1
        let (reset, due) = cursor.update(10.5);
        assert!(reset);
        assert_eq!(due.iter().map(|a| a.line_index).collect::<Vec<_>>(), vec![1]);
    }
}
