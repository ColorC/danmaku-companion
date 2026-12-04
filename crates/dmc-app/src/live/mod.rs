//! Live in-game companion mode (`dmc live`).
//!
//! Wires signal sources (`standalone` WGC+PP-OCR or `maa` MaaFramework plugin Named Pipe),
//! online incremental story alignment (`dmc_align::StreamingAligner`), the formulaic + fixed
//! `TriggerEngine`, `dmc-overlay`, and `dmc-audio` into a single command.

pub mod custom_triggers;
pub mod entity_resolver;
pub mod hud_parser;
pub mod presets;
pub mod signal_adapters;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use crossbeam_channel::Receiver;
use dmc_align::{OcrFrame, StoryIndex, StreamingAlignConfig, StreamingAligner};
use dmc_audio::AudioEngine;
use dmc_capture::{find_window, NamedRoi, WindowSelector};
use dmc_core::{ContentPack, Event, FieldValue, ResolvedAction, ScheduledAction, TriggerEngine};
use dmc_overlay::{
    run_overlay_loop, DanmakuMeta, FollowTarget, OverlayCommand, OverlayConfig, OverlayEvent,
    OverlayHandle, OverlaySettings,
};
use dmc_signal::SignalSource;
use tracing::{error, info, warn};

use crate::live::custom_triggers::CustomTriggers;
use crate::live::entity_resolver::EntityResolver;
use crate::live::presets::GamePresetTable;
use crate::live::signal_adapters::{
    now_unix_ms, MaaSignalSource, SignalTelemetry, StandaloneSignalSource, StandaloneSourceConfig,
};
use crate::pack_meta::FixedMetaIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LiveSourceMode {
    Standalone,
    Maa,
    /// No screen capture / OCR / MAA: only custom triggers (`--ingress`, `--memory-config`).
    External,
}

#[derive(Debug, Clone)]
pub struct LiveModeArgs {
    pub source: LiveSourceMode,
    pub game: Option<String>,
    pub preset: Option<String>,
    pub presets_file: Option<PathBuf>,
    pub list_presets: bool,
    pub packs: Vec<PathBuf>,
    pub pools: Vec<PathBuf>,
    pub entity_catalog: Option<PathBuf>,
    pub story_index: Option<PathBuf>,
    pub story_id: Option<String>,
    pub model_dir: PathBuf,
    pub threads: usize,
    pub directml: bool,
    pub interval_ms: Option<u64>,
    pub rois: Vec<String>,
    pub disable_dirty_check: bool,
    pub pipe: String,
    pub shm: String,
    pub window_hwnd: Option<isize>,
    pub window_title: Option<String>,
    pub window_process: Option<String>,
    pub follow_override: Option<FollowTarget>,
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
    pub metrics_file: Option<PathBuf>,
    pub dry_run: bool,
    /// Loopback ingress address for mods/scripts (`None` = disabled).
    pub ingress: Option<String>,
    /// Read-only memory trigger configs (JSON), one sampler per file.
    pub memory_configs: Vec<PathBuf>,
}

/// Multi-pack asset & fixed-danmaku heat metadata resolver.
pub struct MultiPackAssets {
    packs: Vec<ContentPack>,
    rule_to_pack: HashMap<String, usize>,
    fixed_meta: FixedMetaIndex,
}

impl MultiPackAssets {
    pub fn load(pack_dirs: &[PathBuf]) -> Result<Self, String> {
        let mut packs = Vec::with_capacity(pack_dirs.len());
        let mut rule_to_pack = HashMap::new();
        let mut fixed_meta = FixedMetaIndex::default();

        for dir in pack_dirs {
            let pack = ContentPack::load_dir(dir)
                .map_err(|e| format!("failed to load pack '{}': {e}", dir.display()))?;
            pack.validate_assets()
                .map_err(|e| format!("pack '{}' asset validation failed: {e}", dir.display()))?;
            let pack_idx = packs.len();
            for rule in &pack.rules {
                rule_to_pack.insert(rule.id.clone(), pack_idx);
            }
            for voice in &pack.voice_lines {
                rule_to_pack.insert(
                    format!("voice:{}:{}", voice.story_id, voice.line_index),
                    pack_idx,
                );
            }
            fixed_meta.merge_from_pack(&pack);
            packs.push(pack);
        }

        Ok(Self {
            packs,
            rule_to_pack,
            fixed_meta,
        })
    }

    pub fn packs(&self) -> &[ContentPack] {
        &self.packs
    }

    pub fn resolve_asset(&self, rule_id: &str, relative: &str) -> Result<PathBuf, String> {
        if let Some(&idx) = self.rule_to_pack.get(rule_id) {
            if let Ok(p) = self.packs[idx].resolve_asset(relative) {
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
        for pack in &self.packs {
            if let Ok(p) = pack.resolve_asset(relative) {
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
        Err(format!(
            "asset '{relative}' (rule '{rule_id}') not found in any loaded pack"
        ))
    }

    pub fn take_heat_meta(&mut self, rule_id: &str, text: &str) -> crate::pack_meta::FixedHeatMeta {
        self.fixed_meta.take_for_rule(rule_id, text)
    }
}

struct QueuedAction {
    action: ScheduledAction,
    seq: u64,
    anchor_valid_until: Option<f64>,
    origin_capture_unix_ms: Option<u64>,
    is_story_action: bool,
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

enum ActiveSignalSource {
    Standalone(StandaloneSignalSource),
    Maa(MaaSignalSource),
    /// `--source external`: no primary source, custom triggers only.
    None,
}

impl ActiveSignalSource {
    fn start(&mut self) -> Result<(), dmc_signal::SignalError> {
        match self {
            Self::Standalone(s) => s.start(),
            Self::Maa(s) => s.start(),
            Self::None => Ok(()),
        }
    }

    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, dmc_signal::SignalError> {
        match self {
            Self::Standalone(s) => s.poll(out),
            Self::Maa(s) => s.poll(out),
            Self::None => Ok(0),
        }
    }

    fn stop(&mut self) -> Result<(), dmc_signal::SignalError> {
        match self {
            Self::Standalone(s) => s.stop(),
            Self::Maa(s) => s.stop(),
            Self::None => Ok(()),
        }
    }

    fn telemetry(&self) -> SignalTelemetry {
        match self {
            Self::Standalone(s) => s.telemetry_snapshot(),
            Self::Maa(s) => s.telemetry_snapshot(),
            Self::None => SignalTelemetry {
                source_mode: "external".to_owned(),
                ..Default::default()
            },
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Standalone(s) => s.is_closed(),
            Self::Maa(_) | Self::None => false,
        }
    }
}

pub fn run_live_mode(args: LiveModeArgs) -> Result<(), String> {
    let preset_table = GamePresetTable::load_with_override(args.presets_file.as_deref())?;

    if args.list_presets {
        println!("可用游戏预设 ({} 项):", preset_table.presets.len());
        for (name, p) in &preset_table.presets {
            println!(
                "  {:24} [game={:10}] rois={} — {}",
                name,
                p.game,
                p.rois.len(),
                p.description
            );
        }
        return Ok(());
    }

    if args.packs.is_empty() {
        return Err("dmc live requires at least one --pack <dir>".to_owned());
    }

    let assets = MultiPackAssets::load(&args.packs)?;
    let default_game = assets
        .packs()
        .iter()
        .find(|p| p.manifest.game != "generic" && p.manifest.game != "*")
        .map(|p| p.manifest.game.clone())
        .unwrap_or_else(|| "arknights".to_owned());

    let preset_name = args.preset.clone().unwrap_or_else(|| {
        let g = args.game.as_deref().unwrap_or(&default_game);
        let source_for_preset = match args.source {
            LiveSourceMode::External => LiveSourceMode::Standalone,
            other => other,
        };
        match (source_for_preset, g) {
            (LiveSourceMode::Maa, "endfield") => "endfield-maa".to_owned(),
            (LiveSourceMode::Standalone, "arknights") => {
                if args.story_index.is_some() {
                    "arknights-story".to_owned()
                } else {
                    "arknights-battle".to_owned()
                }
            }
            (LiveSourceMode::Standalone, "endfield") => "endfield-battle".to_owned(),
            (LiveSourceMode::Standalone, "starrail") => "starrail-currency-wars".to_owned(),
            (LiveSourceMode::Standalone, "limbus") => "limbus-story".to_owned(),
            _ => "arknights-battle".to_owned(),
        }
    });

    let preset = preset_table
        .get(&preset_name)
        .cloned()
        .ok_or_else(|| {
            format!(
                "unknown preset '{preset_name}'; available: {}",
                preset_table.available_names().join(", ")
            )
        })?;
    let game = args.game.clone().unwrap_or_else(|| preset.game.clone());

    let custom = CustomTriggers::build(args.ingress.as_deref(), &args.memory_configs, &game)?;
    if args.source == LiveSourceMode::External && custom.is_empty() {
        return Err("--source external needs --ingress and/or --memory-config".to_owned());
    }

    let aligner = match &args.story_index {
        Some(path) => {
            let idx = StoryIndex::load_jsonl(path)?;
            info!(
                "loaded streaming story index '{}' ({} lines)",
                path.display(),
                idx.len()
            );
            Some(
                StreamingAligner::from_index(idx, StreamingAlignConfig::default())
                    .with_story_filter(args.story_id.clone()),
            )
        }
        None => None,
    };

    // Build concrete signal source strictly respecting the zero-capture MAA invariant.
    let (signal_source, auto_follow) = match args.source {
        LiveSourceMode::Maa => {
            let src = MaaSignalSource::new(&game, &args.pipe, &args.shm);
            let follow = if let Some(ref f) = args.follow_override {
                f.clone()
            } else if let Some(h) = args.window_hwnd {
                FollowTarget::Hwnd(h)
            } else if let Some(ref p) = args.window_process {
                FollowTarget::ProcessName(p.clone())
            } else if let Some(ref t) = args.window_title {
                FollowTarget::TitleSubstring(t.clone())
            } else if let Some(proc_name) = preset.default_processes.first() {
                FollowTarget::ProcessName(proc_name.clone())
            } else if let Some(title) = preset.default_titles.first() {
                FollowTarget::TitleSubstring(title.clone())
            } else {
                FollowTarget::PrimaryMonitor
            };
            (ActiveSignalSource::Maa(src), follow)
        }
        LiveSourceMode::Standalone => {
            let win = resolve_standalone_window(&args, &preset)?;
            let extra_rois: Vec<NamedRoi> = args
                .rois
                .iter()
                .map(|r| NamedRoi::parse(r).map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            let entity_resolver = load_optional_entity_resolver(&game, args.entity_catalog.as_deref())?;
            let src = StandaloneSignalSource::new(StandaloneSourceConfig {
                game: game.clone(),
                window_hwnd: win.hwnd,
                window_process: win.process_name.clone(),
                preset: preset.clone(),
                extra_rois,
                model_dir: args.model_dir.clone(),
                threads: args.threads,
                use_directml: args.directml,
                interval_ms_override: args.interval_ms,
                disable_dirty_check: args.disable_dirty_check,
                entity_resolver,
            });
            let follow = args
                .follow_override
                .clone()
                .unwrap_or(FollowTarget::Hwnd(win.hwnd));
            (ActiveSignalSource::Standalone(src), follow)
        }
        LiveSourceMode::External => {
            let follow = if let Some(ref f) = args.follow_override {
                f.clone()
            } else if let Some(h) = args.window_hwnd {
                FollowTarget::Hwnd(h)
            } else if let Some(ref p) = args.window_process {
                FollowTarget::ProcessName(p.clone())
            } else if let Some(ref t) = args.window_title {
                FollowTarget::TitleSubstring(t.clone())
            } else if let Some(proc_name) = preset.default_processes.first() {
                FollowTarget::ProcessName(proc_name.clone())
            } else {
                FollowTarget::PrimaryMonitor
            };
            (ActiveSignalSource::None, follow)
        }
    };

    let mut engine = TriggerEngine::new();
    for pack in assets.packs() {
        engine.load_pack(pack);
    }
    for pool_path in &args.pools {
        engine
            .load_named_pools_file(pool_path)
            .map_err(|e| format!("failed to load named pools '{}': {e}", pool_path.display()))?;
    }
    engine.set_fixed_danmaku_enabled(!args.no_danmaku);
    engine.set_voice_enabled(!args.no_voice);

    info!(
        "dmc live initialized: source={:?} game={} preset={} packs={} rules={} story_aligner={}",
        args.source,
        game,
        preset_name,
        assets.packs().len(),
        engine.rule_statuses().len(),
        aligner.is_some()
    );

    if args.dry_run {
        return run_live_driver(
            signal_source,
            custom,
            assets,
            aligner,
            game,
            preset_name,
            engine,
            None,
            None,
            args,
        );
    }

    let mut initial_settings = OverlaySettings::default();
    initial_settings.audio_muted = args.no_audio;
    initial_settings.rules = engine.rule_statuses();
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
        follow: auto_follow,
        open_settings_on_start: args.settings,
        initial_settings,
    };

    run_overlay_loop(config, move |handle, ev_rx| {
        thread::spawn(move || {
            if let Err(err) = run_live_driver(
                signal_source,
                custom,
                assets,
                aligner,
                game,
                preset_name,
                engine,
                Some(handle),
                Some(ev_rx),
                args,
            ) {
                error!("dmc live driver error: {err}");
            }
        });
    })
}

fn load_optional_entity_resolver(
    game: &str,
    explicit: Option<&Path>,
) -> Result<Option<EntityResolver>, String> {
    if let Some(p) = explicit {
        return EntityResolver::load_file(p).map(Some);
    }
    if game == "arknights" {
        for cand in [
            Path::new("data/entity_pools/arknights_entity_aliases.json"),
            Path::new("examples/formulaic-arknights/entity_catalog.sample.json"),
        ] {
            if cand.is_file() {
                info!("auto-loaded entity catalog from '{}'", cand.display());
                return EntityResolver::load_file(cand).map(Some);
            }
        }
    }
    Ok(None)
}

fn resolve_standalone_window(
    args: &LiveModeArgs,
    preset: &presets::GamePreset,
) -> Result<dmc_capture::WindowInfo, String> {
    if let Some(h) = args.window_hwnd {
        return find_window(&WindowSelector::Hwnd(h)).map_err(|e| e.to_string());
    }
    if let Some(ref p) = args.window_process {
        return find_window(&WindowSelector::ProcessName(p.clone())).map_err(|e| e.to_string());
    }
    if let Some(ref t) = args.window_title {
        return find_window(&WindowSelector::TitleContains(t.clone())).map_err(|e| e.to_string());
    }
    for proc_name in &preset.default_processes {
        if let Ok(win) = find_window(&WindowSelector::ProcessName(proc_name.clone())) {
            info!(
                "auto-detected target window via preset process '{}': hwnd=0x{:X} ({})",
                proc_name, win.hwnd, win.title
            );
            return Ok(win);
        }
    }
    for title in &preset.default_titles {
        if let Ok(win) = find_window(&WindowSelector::TitleContains(title.clone())) {
            info!(
                "auto-detected target window via preset title '{}': hwnd=0x{:X} ({})",
                title, win.hwnd, win.process_name
            );
            return Ok(win);
        }
    }
    Err(format!(
        "no target window found for preset (tried processes {:?}, titles {:?}); pass --window-process / --window-title / --window-hwnd",
        preset.default_processes, preset.default_titles
    ))
}

/// Blackout etc.: wipe danmaku already scrolling on the overlay (rule action `clear_on_screen`).
fn clear_overlay_screen(overlay: Option<&OverlayHandle>, dry_run: bool, t: f64, rule_id: &str) {
    info!("[live={t:.2}s] CLEAR_SCREEN [{rule_id}] wiping on-screen danmaku");
    if dry_run {
        println!("[live={t:6.2}s] CLEAR_SCREEN [{rule_id}]");
    } else if let Some(ov) = overlay {
        let _ = ov.send(OverlayCommand::ClearAll);
    }
}

fn write_log_line(log_file: &mut Option<File>, obj: &serde_json::Value) {
    if let Some(f) = log_file.as_mut() {
        let _ = writeln!(f, "{obj}");
        let _ = f.flush();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_live_driver(
    mut signal_source: ActiveSignalSource,
    mut custom: CustomTriggers,
    mut assets: MultiPackAssets,
    mut aligner: Option<StreamingAligner>,
    game: String,
    preset_name: String,
    mut engine: TriggerEngine,
    overlay: Option<OverlayHandle>,
    ev_rx: Option<Receiver<OverlayEvent>>,
    args: LiveModeArgs,
) -> Result<(), String> {
    let mut log_file = args.event_log.as_ref().and_then(|p| {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        File::create(p).ok()
    });

    // Wait briefly for overlay readiness when running in GUI mode.
    if let Some(rx) = &ev_rx {
        let wait_deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < wait_deadline {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(OverlayEvent::Ready {
                    overlay_hwnd,
                    settings_hwnd,
                    ex_style,
                }) => {
                    if let Some(path) = &args.ready_file {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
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
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    if let Err(err) = signal_source.start() {
        let msg = format!("failed to start live signal source: {err}");
        if let Some(ov) = &overlay {
            let _ = ov.send(OverlayCommand::Shutdown);
        }
        return Err(msg);
    }
    if let Err(msg) = custom.start() {
        let _ = signal_source.stop();
        if let Some(ov) = &overlay {
            let _ = ov.send(OverlayCommand::Shutdown);
        }
        return Err(msg);
    }

    let mut audio = if args.no_audio || args.dry_run {
        AudioEngine::disabled()
    } else {
        AudioEngine::new()
    };

    let wall_start = Instant::now();
    let cpu_start_us = current_process_cpu_us();
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(1.0);
    let mut last_cpu_tick = Instant::now();
    let mut last_cpu_us = cpu_start_us;
    let mut activity_in_tick: u64 = 0;
    let mut idle_tick_single_pcts: Vec<f64> = Vec::new();
    let mut active_tick_single_pcts: Vec<f64> = Vec::new();
    let mut peak_working_set_mb: f64 = current_working_set_mb();
    let mut working_set_samples_mb: Vec<f64> = vec![peak_working_set_mb];

    let mut raw_events: Vec<Event> = Vec::with_capacity(32);
    let mut pending_actions: BinaryHeap<QueuedAction> = BinaryHeap::new();
    let mut seq: u64 = 0;

    let mut total_signals: u64 = 0;
    let mut story_anchors_emitted: u64 = 0;
    let mut rules_fired: BTreeMap<String, u64> = BTreeMap::new();
    let mut danmaku_dispatched: u64 = 0;
    let mut images_dispatched: u64 = 0;
    let mut audio_dispatched: u64 = 0;
    let mut story_e2e_ms: Vec<f64> = Vec::new();
    let mut rule_e2e_ms: Vec<f64> = Vec::new();

    write_log_line(
        &mut log_file,
        &serde_json::json!({
            "kind": "live_started",
            "source_mode": match args.source { LiveSourceMode::Standalone => "standalone", LiveSourceMode::Maa => "maa", LiveSourceMode::External => "external" },
            "ingress_addr": custom.ingress_addr(),
            "memory_sources": args.memory_configs.len(),
            "game": game,
            "preset": preset_name,
            "packs": assets.packs().iter().map(|p| p.manifest.id.clone()).collect::<Vec<_>>(),
            "has_story_aligner": aligner.is_some(),
        }),
    );

    let mut last_metrics_flush = Instant::now();
    let mut overlay_closed = false;

    loop {
        let now_s = wall_start.elapsed().as_secs_f64();
        if let Some(limit) = args.stop_after_secs {
            if now_s >= limit {
                info!("dmc live reached --stop-after {limit:.1}s; shutting down cleanly");
                break;
            }
        }

        // Periodically snapshot metrics_file so external orchestrators can observe live counters
        // and final telemetry is preserved even on early window close.
        if let Some(path) = &args.metrics_file {
            if last_metrics_flush.elapsed() >= Duration::from_secs(2) {
                last_metrics_flush = Instant::now();
                let snap = build_live_summary(
                    &signal_source,
                    &custom,
                    aligner.as_ref(),
                    &game,
                    &preset_name,
                    wall_start.elapsed().as_secs_f64(),
                    logical_cpus,
                    cpu_start_us,
                    &idle_tick_single_pcts,
                    &active_tick_single_pcts,
                    &working_set_samples_mb,
                    peak_working_set_mb,
                    total_signals,
                    story_anchors_emitted,
                    &rules_fired,
                    danmaku_dispatched,
                    images_dispatched,
                    audio_dispatched,
                    &story_e2e_ms,
                    &rule_e2e_ms,
                );
                let _ = write_json_pretty(path, &snap);
            }
        }

        // Sample per-second CPU & working-set memory.
        if last_cpu_tick.elapsed() >= Duration::from_secs(1) {
            let dt_us = last_cpu_tick.elapsed().as_micros() as f64;
            let now_cpu_us = current_process_cpu_us();
            let dcpu_us = now_cpu_us.saturating_sub(last_cpu_us) as f64;
            let single_pct = (dcpu_us / dt_us.max(1.0)) * 100.0;
            if activity_in_tick == 0 {
                idle_tick_single_pcts.push(single_pct);
            } else {
                active_tick_single_pcts.push(single_pct);
            }
            let ws_mb = current_working_set_mb();
            peak_working_set_mb = peak_working_set_mb.max(ws_mb);
            working_set_samples_mb.push(ws_mb);
            last_cpu_tick = Instant::now();
            last_cpu_us = now_cpu_us;
            activity_in_tick = 0;
        }

        // Drain settings panel events (exit cleanly if overlay window closed).
        if let Some(rx) = &ev_rx {
            loop {
                match rx.try_recv() {
                    Ok(OverlayEvent::RuleToggled { rule_id, enabled }) => {
                        engine.set_rule_enabled(&rule_id, enabled);
                    }
                    Ok(OverlayEvent::AudioMuteChanged(muted)) => {
                        audio.set_muted(muted);
                    }
                    Ok(OverlayEvent::SettingsChanged(_) | OverlayEvent::Ready { .. }) => {}
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        overlay_closed = true;
                        break;
                    }
                }
            }
        }
        if overlay_closed {
            info!("overlay window closed; exiting live driver cleanly");
            break;
        }

        // 1. Poll live signals from active source (Standalone or MAA).
        raw_events.clear();
        match signal_source.poll(&mut raw_events) {
            Ok(n) => {
                if n > 0 {
                    activity_in_tick += n as u64;
                    total_signals += n as u64;
                }
            }
            Err(err) => {
                warn!("signal source ended ({err}); exiting live loop");
                break;
            }
        }

        if signal_source.is_closed() {
            info!("target capture window closed; exiting live loop");
            break;
        }
        let primary_count = raw_events.len();
        let custom_n = custom.poll(&mut raw_events);
        if custom_n > 0 {
            activity_in_tick += custom_n as u64;
            total_signals += custom_n as u64;
        }

        // 2. Feed signals through online StreamingAligner (if story_ocr) and TriggerEngine.
        for (ev_idx, ev) in raw_events.iter().enumerate() {
            let from_custom = ev_idx >= primary_count;
            let origin_capture_ms = ev
                .field("capture_unix_ms")
                .and_then(FieldValue::as_i64)
                .and_then(|v| u64::try_from(v).ok());

            if ev.kind == "story_ocr" {
                if let Some(al) = aligner.as_mut() {
                    let speaker = ev
                        .field("speaker")
                        .and_then(FieldValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let text = ev
                        .field("text")
                        .and_then(FieldValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let conf = ev
                        .field("conf")
                        .and_then(FieldValue::as_f64)
                        .unwrap_or(0.9);
                    let t_ms = (ev.t * 1000.0).round().max(0.0) as u64;
                    let ocr_frame = OcrFrame {
                        t_ms,
                        speaker: speaker.clone(),
                        text: text.clone(),
                        conf,
                        frame_idx: None,
                    };
                    if let Some(anchor) = al.push_frame(&ocr_frame) {
                        story_anchors_emitted += 1;
                        if anchor.is_rewind {
                            engine.allow_anchor_replay(
                                &game,
                                &anchor.story_id,
                                anchor.line_index as u32,
                            );
                        }
                        let story_ev = Event::new(
                            ev.source.clone(),
                            &game,
                            "story_line",
                            wall_start.elapsed().as_secs_f64(),
                        )
                        .with_field("story_id", anchor.story_id.clone())
                        .with_field("line_index", anchor.line_index as i64)
                        .with_field("speaker", anchor.speaker.clone())
                        .with_field("ref_text", anchor.ref_text.clone())
                        .with_field("similarity", anchor.similarity);

                        let actions = engine.process(&story_ev);
                        let align_done_ms = now_unix_ms();
                        let anchor_e2e_ms = origin_capture_ms
                            .map(|c| align_done_ms.saturating_sub(c) as f64);

                        info!(
                            "[live={:.2}s] ANCHOR {}#{} ({}, sim={:.3}, {}, eval={}us, e2e={:?}ms) -> {} action(s)",
                            story_ev.t,
                            anchor.story_id,
                            anchor.line_index,
                            anchor.speaker,
                            anchor.similarity,
                            anchor.transition,
                            anchor.eval_us,
                            anchor_e2e_ms,
                            actions.len()
                        );
                        write_log_line(
                            &mut log_file,
                            &serde_json::json!({
                                "wall_s": round3(story_ev.t),
                                "kind": "anchor",
                                "story_id": anchor.story_id,
                                "line_index": anchor.line_index,
                                "visit_index": anchor.visit_index,
                                "transition": anchor.transition,
                                "similarity": anchor.similarity,
                                "speaker": anchor.speaker,
                                "ref_text": anchor.ref_text,
                                "ocr_text": anchor.ocr_text,
                                "align_eval_us": anchor.eval_us,
                                "anchor_e2e_ms": anchor_e2e_ms,
                                "actions_scheduled": actions.len(),
                            }),
                        );
                        let valid_until = Some(story_ev.t + 8.0);
                        for act in actions {
                            seq += 1;
                            pending_actions.push(QueuedAction {
                                action: act,
                                seq,
                                anchor_valid_until: valid_until,
                                origin_capture_unix_ms: origin_capture_ms,
                                is_story_action: true,
                            });
                        }
                    }
                }
                continue;
            }

            // A custom trigger (mod / script) that already knows the exact story line pushes
            // `story_line` with story_id + line_index: it is an anchor, no OCR alignment needed.
            let external_anchor = from_custom
                && ev.kind == "story_line"
                && ev.field("story_id").and_then(FieldValue::as_str).is_some()
                && ev.field("line_index").and_then(FieldValue::as_u32).is_some();
            if external_anchor {
                let story_id = ev.field("story_id").and_then(FieldValue::as_str).unwrap_or("");
                let line_index = ev.field("line_index").and_then(FieldValue::as_u32).unwrap_or(0);
                if ev.field("replay").and_then(FieldValue::as_bool) == Some(true) {
                    engine.allow_anchor_replay(&ev.game, story_id, line_index);
                }
                story_anchors_emitted += 1;
            }

            // Log non-trivial signal events for diagnosis.
            if from_custom || matches!(
                ev.kind.as_str(),
                "ocr_hit" | "ocr_hud" | "screen_state" | "maa.recognition.hit" | "maa.task.state" | "maa.action.done"
            ) {
                write_log_line(
                    &mut log_file,
                    &serde_json::json!({
                        "wall_s": round3(ev.t),
                        "kind": "signal",
                        "source": ev.source.as_str(),
                        "event_kind": ev.kind,
                        "fields": ev.fields,
                    }),
                );
            }

            // Feed unified signal directly into TriggerEngine for formulaic rules.
            let mut timed_ev = ev.clone();
            timed_ev.t = wall_start.elapsed().as_secs_f64();
            let actions = engine.process(&timed_ev);
            if external_anchor {
                write_log_line(
                    &mut log_file,
                    &serde_json::json!({
                        "wall_s": round3(timed_ev.t),
                        "kind": "anchor",
                        "story_id": timed_ev.field("story_id"),
                        "line_index": timed_ev.field("line_index"),
                        "transition": "external",
                        "source": timed_ev.source.as_str(),
                        "actions_scheduled": actions.len(),
                    }),
                );
            }
            if !actions.is_empty() {
                let mut seen_rules = std::collections::HashSet::new();
                for act in &actions {
                    if seen_rules.insert(act.rule_id.clone()) {
                        *rules_fired.entry(act.rule_id.clone()).or_insert(0) += 1;
                    }
                }
                info!(
                    "[live={:.2}s] SIGNAL {}/{} -> {} rule action(s)",
                    timed_ev.t,
                    timed_ev.source.as_str(),
                    timed_ev.kind,
                    actions.len()
                );
                for act in actions {
                    if let ResolvedAction::CancelPending(ref cancel) = act.action {
                        if act.delay_secs <= 0.001 {
                            let cutoff = timed_ev.t;
                            let before_len = pending_actions.len();
                            pending_actions.retain(|q| {
                                q.action.fire_at <= cutoff
                                    || (!cancel.rule_ids.is_empty()
                                        && !cancel.rule_ids.contains(&q.action.rule_id))
                            });
                            let dropped = before_len.saturating_sub(pending_actions.len());
                            if dropped > 0 {
                                info!(
                                    "[live={:.2}s] CANCEL_PENDING [{}] dropped {} delayed action(s)",
                                    cutoff, act.rule_id, dropped
                                );
                            }
                            if cancel.clear_on_screen {
                                clear_overlay_screen(overlay.as_ref(), args.dry_run, cutoff, &act.rule_id);
                            }
                            continue;
                        }
                    }
                    seq += 1;
                    pending_actions.push(QueuedAction {
                        action: act,
                        seq,
                        anchor_valid_until: external_anchor.then_some(timed_ev.t + 8.0),
                        origin_capture_unix_ms: origin_capture_ms,
                        is_story_action: external_anchor,
                    });
                }
            }
        }

        // 3. Dispatch due scheduled actions to overlay & audio.
        let dispatch_now_s = wall_start.elapsed().as_secs_f64();
        while let Some(top) = pending_actions.peek() {
            if top.action.fire_at > dispatch_now_s {
                break;
            }
            let queued = pending_actions.pop().unwrap();
            let now_ms = now_unix_ms();
            // Measure end-to-end latency only on immediate (delay_secs == 0) actions so intentional
            // fixed-danmaku offset_secs doesn't distort latency measurement.
            let e2e_ms = if queued.action.delay_secs <= 0.001 {
                queued.origin_capture_unix_ms.map(|c| {
                    let lat = now_ms.saturating_sub(c) as f64;
                    if queued.is_story_action {
                        story_e2e_ms.push(lat);
                    } else {
                        rule_e2e_ms.push(lat);
                    }
                    lat
                })
            } else {
                None
            };

            match queued.action.action {
                ResolvedAction::Danmaku(d) => {
                    danmaku_dispatched += 1;
                    let heat = assets.take_heat_meta(&queued.action.rule_id, &d.text);
                    let max_delay = queued
                        .anchor_valid_until
                        .map(|u| (u - dispatch_now_s).clamp(0.4, 2.5));
                    let meta = DanmakuMeta {
                        merged_count: heat.merged_count,
                        weight: heat.weight,
                        priority: queued.action.priority,
                        max_delay_secs: max_delay,
                        anchor_id: Some(queued.action.rule_id.clone()),
                    };
                    write_log_line(
                        &mut log_file,
                        &serde_json::json!({
                            "wall_s": round3(dispatch_now_s),
                            "kind": "danmaku",
                            "rule_id": queued.action.rule_id,
                            "text": d.text,
                            "mode": d.mode,
                            "weight": meta.weight,
                            "merged_count": meta.merged_count,
                            "e2e_ms": e2e_ms,
                        }),
                    );
                    if args.dry_run {
                        println!(
                            "[live={:6.2}s] DANMAKU [{}] \"{}\" (e2e={:?}ms)",
                            dispatch_now_s, queued.action.rule_id, d.text, e2e_ms
                        );
                    } else if let Some(ov) = &overlay {
                        if ov
                            .send(OverlayCommand::SpawnDanmakuWithMeta { action: d, meta })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                ResolvedAction::Image(img) => {
                    match assets.resolve_asset(&queued.action.rule_id, &img.asset) {
                        Ok(resolved_path) => {
                            images_dispatched += 1;
                            write_log_line(
                                &mut log_file,
                                &serde_json::json!({
                                    "wall_s": round3(dispatch_now_s),
                                    "kind": "image",
                                    "rule_id": queued.action.rule_id,
                                    "asset": img.asset,
                                    "resolved_path": resolved_path,
                                    "e2e_ms": e2e_ms,
                                }),
                            );
                            if args.dry_run {
                                println!(
                                    "[live={:6.2}s] IMAGE [{}] {} (e2e={:?}ms)",
                                    dispatch_now_s, queued.action.rule_id, img.asset, e2e_ms
                                );
                            } else if let Some(ov) = &overlay {
                                if ov
                                    .send(OverlayCommand::SpawnImage {
                                        action: img,
                                        resolved_path,
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                        Err(err) => warn!("{err}"),
                    }
                }
                ResolvedAction::Audio(aud) => {
                    match assets.resolve_asset(&queued.action.rule_id, &aud.asset) {
                        Ok(resolved_path) => {
                            audio_dispatched += 1;
                            write_log_line(
                                &mut log_file,
                                &serde_json::json!({
                                    "wall_s": round3(dispatch_now_s),
                                    "kind": "audio",
                                    "track": aud.track,
                                    "rule_id": queued.action.rule_id,
                                    "asset": aud.asset,
                                    "e2e_ms": e2e_ms,
                                }),
                            );
                            if args.dry_run {
                                println!(
                                    "[live={:6.2}s] AUDIO({:?}) [{}] {} (e2e={:?}ms)",
                                    dispatch_now_s,
                                    aud.track,
                                    queued.action.rule_id,
                                    aud.asset,
                                    e2e_ms
                                );
                            } else if let Err(err) = audio.play_action(&aud, &resolved_path) {
                                warn!("audio play failed for '{}': {err}", aud.asset);
                            }
                        }
                        Err(err) => warn!("{err}"),
                    }
                }
                ResolvedAction::CancelPending(cancel) => {
                    pending_actions.retain(|q| {
                        q.action.fire_at <= dispatch_now_s
                            || (!cancel.rule_ids.is_empty()
                                && !cancel.rule_ids.contains(&q.action.rule_id))
                    });
                    if cancel.clear_on_screen {
                        clear_overlay_screen(overlay.as_ref(), args.dry_run, dispatch_now_s, &queued.action.rule_id);
                    }
                }
            }
        }

        audio.tick();
        thread::sleep(Duration::from_millis(25));
    }

    let _ = signal_source.stop();
    custom.stop();
    audio.stop_all();
    if let Some(ov) = &overlay {
        let _ = ov.send(OverlayCommand::Shutdown);
    }

    let wall_secs = wall_start.elapsed().as_secs_f64();
    let summary = build_live_summary(
        &signal_source,
        &custom,
        aligner.as_ref(),
        &game,
        &preset_name,
        wall_secs,
        logical_cpus,
        cpu_start_us,
        &idle_tick_single_pcts,
        &active_tick_single_pcts,
        &working_set_samples_mb,
        peak_working_set_mb,
        total_signals,
        story_anchors_emitted,
        &rules_fired,
        danmaku_dispatched,
        images_dispatched,
        audio_dispatched,
        &story_e2e_ms,
        &rule_e2e_ms,
    );

    write_log_line(&mut log_file, &summary);
    if let Some(path) = &args.metrics_file {
        write_json_pretty(path, &summary)?;
    }
    let sig_tel = signal_source.telemetry();
    info!(
        "dmc live summary: wall={:.1}s signals={} anchors={} danmaku={} images={} audio={} ocr_calls={} maa_events={} peak_ram={:.1}MB",
        wall_secs,
        total_signals,
        story_anchors_emitted,
        danmaku_dispatched,
        images_dispatched,
        audio_dispatched,
        sig_tel.ocr_calls,
        sig_tel.maa_events_received,
        peak_working_set_mb
    );

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_live_summary(
    signal_source: &ActiveSignalSource,
    custom: &CustomTriggers,
    aligner: Option<&StreamingAligner>,
    game: &str,
    preset_name: &str,
    wall_secs: f64,
    logical_cpus: f64,
    cpu_start_us: u64,
    idle_tick_single_pcts: &[f64],
    active_tick_single_pcts: &[f64],
    working_set_samples_mb: &[f64],
    peak_working_set_mb: f64,
    total_signals: u64,
    story_anchors_emitted: u64,
    rules_fired: &BTreeMap<String, u64>,
    danmaku_dispatched: u64,
    images_dispatched: u64,
    audio_dispatched: u64,
    story_e2e_ms: &[f64],
    rule_e2e_ms: &[f64],
) -> serde_json::Value {
    let total_cpu_us = current_process_cpu_us().saturating_sub(cpu_start_us);
    let total_cpu_ms = total_cpu_us as f64 / 1000.0;
    let avg_single_core_pct = if wall_secs > 0.0 {
        (total_cpu_ms / (wall_secs * 1000.0)) * 100.0
    } else {
        0.0
    };
    let avg_machine_pct = avg_single_core_pct / logical_cpus;
    let idle_single_pct = mean_opt(idle_tick_single_pcts);
    let active_single_pct = mean_opt(active_tick_single_pcts);
    let avg_ws_mb = mean_opt(working_set_samples_mb).unwrap_or(peak_working_set_mb);

    let sig_tel = signal_source.telemetry();
    let align_stats = aligner.map(|a| a.stats().clone());

    let mut story_sorted = story_e2e_ms.to_vec();
    let mut rule_sorted = rule_e2e_ms.to_vec();
    story_sorted.sort_by(|a, b| a.total_cmp(b));
    rule_sorted.sort_by(|a, b| a.total_cmp(b));

    serde_json::json!({
        "kind": "live_summary",
        "source_mode": sig_tel.source_mode,
        "game": game,
        "preset": preset_name,
        "wall_secs": round3(wall_secs),
        "logical_cpus": logical_cpus as u32,
        "process_cpu_ms": round3(total_cpu_ms),
        "avg_cpu_pct_single_core": round3(avg_single_core_pct),
        "avg_cpu_pct_machine": round3(avg_machine_pct),
        "idle_ticks": idle_tick_single_pcts.len(),
        "active_ticks": active_tick_single_pcts.len(),
        "idle_cpu_pct_single_core": idle_single_pct.map(round3),
        "idle_cpu_pct_machine": idle_single_pct.map(|v| round3(v / logical_cpus)),
        "active_cpu_pct_single_core": active_single_pct.map(round3),
        "active_cpu_pct_machine": active_single_pct.map(|v| round3(v / logical_cpus)),
        "avg_working_set_mb": round3(avg_ws_mb),
        "peak_working_set_mb": round3(peak_working_set_mb),
        "signal_telemetry": sig_tel,
        "custom_trigger_telemetry": custom.telemetry(),
        "total_signals": total_signals,
        "story_anchors_emitted": story_anchors_emitted,
        "align_stats": align_stats,
        "rules_fired": rules_fired,
        "danmaku_dispatched": danmaku_dispatched,
        "images_dispatched": images_dispatched,
        "audio_dispatched": audio_dispatched,
        "story_e2e_ms": {
            "count": story_sorted.len(),
            "avg": mean_opt(&story_sorted).map(round3),
            "p50": percentile_opt(&story_sorted, 0.50).map(round3),
            "p95": percentile_opt(&story_sorted, 0.95).map(round3),
        },
        "rule_e2e_ms": {
            "count": rule_sorted.len(),
            "avg": mean_opt(&rule_sorted).map(round3),
            "p50": percentile_opt(&rule_sorted, 0.50).map(round3),
            "p95": percentile_opt(&rule_sorted, 0.95).map(round3),
        },
    })
}

fn write_json_pretty(path: &Path, val: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
        }
    }
    let text = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    std::fs::write(path, text)
        .map_err(|e| format!("failed to write metrics file '{}': {e}", path.display()))
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn mean_opt(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(xs.iter().sum::<f64>() / xs.len() as f64)
    }
}

fn percentile_opt(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    Some(sorted[idx.min(sorted.len() - 1)])
}

#[cfg(windows)]
fn current_process_cpu_us() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn ft_to_100ns(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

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
    (ft_to_100ns(kernel) + ft_to_100ns(user)) / 10
}

#[cfg(not(windows))]
fn current_process_cpu_us() -> u64 {
    0
}

#[cfg(windows)]
fn current_working_set_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, cb) };
    if !ok.as_bool() {
        return 0.0;
    }
    pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
}

#[cfg(not(windows))]
fn current_working_set_mb() -> f64 {
    0.0
}
