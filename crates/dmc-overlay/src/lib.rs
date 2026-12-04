//! Transparent, topmost, click-through, non-activating Windows overlay + GPU
//! danmaku/image renderer + standalone `egui` settings panel.

pub mod dedup;
pub mod image_pipeline;
pub mod layout;
pub mod renderer;
pub mod scheduler;
pub mod settings_ui;
pub mod win32;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use dmc_core::{DanmakuAction, ImageAction, RuleStatus};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tracing::{error, info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

#[cfg(windows)]
use winit::platform::windows::WindowAttributesExtWindows;

pub use layout::{
    BoundingBox, ItemKind, LayoutSettings, OverflowPolicy, PlacementArea, SpeedMode, TrackedItem,
};
pub use scheduler::{DanmakuMeta, DanmakuScheduler, SchedulerEvent, SchedulerStats};
pub use win32::ScreenRect;

use crate::renderer::OverlayRenderer;
use crate::settings_ui::SettingsWindow;

/// Target window to follow on screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FollowTarget {
    /// Cover primary monitor work area (or an explicit fixed rect).
    #[default]
    PrimaryMonitor,
    /// Fixed screen rectangle.
    FixedRect(ScreenRect),
    /// Track a specific Win32 `HWND`.
    Hwnd(isize),
    /// Track the first visible top-level window whose title contains the given substring.
    TitleSubstring(String),
    /// Track the largest visible top-level window owned by the given process executable name.
    ProcessName(String),
}

/// Runtime settings edited by the settings panel and applied live to the overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySettings {
    pub enabled: bool,
    pub opacity: f32,
    pub audio_muted: bool,
    pub layout: LayoutSettings,
    pub rules: Vec<RuleStatus>,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            opacity: 0.95,
            audio_muted: false,
            layout: LayoutSettings::default(),
            rules: Vec::new(),
        }
    }
}

/// Startup configuration for [`run_overlay_loop`].
#[derive(Debug, Clone)]
pub struct OverlayConfig {
    pub follow: FollowTarget,
    pub open_settings_on_start: bool,
    pub initial_settings: OverlaySettings,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            follow: FollowTarget::PrimaryMonitor,
            open_settings_on_start: false,
            initial_settings: OverlaySettings::default(),
        }
    }
}

/// Commands pushed from application threads into the overlay event loop.
#[derive(Debug, Clone)]
pub enum OverlayCommand {
    SpawnDanmaku(DanmakuAction),
    SpawnDanmakuWithMeta {
        action: DanmakuAction,
        meta: DanmakuMeta,
    },
    SpawnImage {
        action: ImageAction,
        resolved_path: PathBuf,
    },
    SetSettings(OverlaySettings),
    SetRuleStatuses(Vec<RuleStatus>),
    SetFollowTarget(FollowTarget),
    OpenSettingsWindow,
    CloseSettingsWindow,
    DumpFrame(PathBuf),
    ClearAll,
    Shutdown,
}

/// User-interaction events emitted from the settings window back to the host app.
#[derive(Debug, Clone)]
pub enum OverlayEvent {
    SettingsChanged(OverlaySettings),
    RuleToggled { rule_id: String, enabled: bool },
    AudioMuteChanged(bool),
    Ready {
        overlay_hwnd: isize,
        settings_hwnd: Option<isize>,
        ex_style: u32,
    },
}

/// Thread-safe handle used to send commands and immediately wake an idle overlay loop.
#[derive(Clone)]
pub struct OverlayHandle {
    tx: Sender<OverlayCommand>,
    proxy: EventLoopProxy<()>,
}

impl OverlayHandle {
    pub fn send(&self, cmd: OverlayCommand) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| "overlay event loop already closed".to_owned())?;
        let _ = self.proxy.send_event(());
        Ok(())
    }
}

struct OverlayApp {
    config: OverlayConfig,
    settings: OverlaySettings,
    cmd_rx: Receiver<OverlayCommand>,
    event_tx: Option<Sender<OverlayEvent>>,
    start_instant: Instant,

    overlay_window: Option<Arc<Window>>,
    overlay_hwnd: Option<isize>,
    renderer: Option<OverlayRenderer>,
    settings_window: Option<SettingsWindow>,

    resolved_follow_hwnd: Option<isize>,
    last_rect: Option<ScreenRect>,
    last_follow_check: Instant,
    overlay_hidden: bool,
}

impl OverlayApp {
    fn now_secs(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64()
    }

    fn resolve_initial_rect(&mut self) -> ScreenRect {
        match &self.config.follow {
            FollowTarget::PrimaryMonitor => win32::primary_work_area(),
            FollowTarget::FixedRect(r) => *r,
            FollowTarget::Hwnd(hwnd) => {
                self.resolved_follow_hwnd = Some(*hwnd);
                win32::get_window_visible_rect(*hwnd).unwrap_or_else(win32::primary_work_area)
            }
            FollowTarget::TitleSubstring(sub) => {
                if let Some(hwnd) = win32::find_window_by_title(sub, self.overlay_hwnd) {
                    info!("found target window matching '{sub}': hwnd=0x{hwnd:X}");
                    self.resolved_follow_hwnd = Some(hwnd);
                    win32::get_window_visible_rect(hwnd).unwrap_or_else(win32::primary_work_area)
                } else {
                    warn!("no target window matching '{sub}' yet; starting on primary work area");
                    win32::primary_work_area()
                }
            }
            FollowTarget::ProcessName(proc_name) => {
                if let Some(hwnd) = win32::find_window_by_process(proc_name, self.overlay_hwnd) {
                    info!("found target window for process '{proc_name}': hwnd=0x{hwnd:X}");
                    self.resolved_follow_hwnd = Some(hwnd);
                    win32::get_window_visible_rect(hwnd).unwrap_or_else(win32::primary_work_area)
                } else {
                    warn!("no target window for process '{proc_name}' yet; starting on primary work area");
                    win32::primary_work_area()
                }
            }
        }
    }

    fn sync_followed_window(&mut self) {
        let Some(overlay_hwnd) = self.overlay_hwnd else {
            return;
        };
        let target_hwnd = match &self.config.follow {
            FollowTarget::PrimaryMonitor | FollowTarget::FixedRect(_) => return,
            FollowTarget::Hwnd(h) => Some(*h),
            FollowTarget::TitleSubstring(sub) => {
                if let Some(existing) = self.resolved_follow_hwnd {
                    if win32::get_window_visible_rect(existing).is_some() {
                        Some(existing)
                    } else {
                        self.resolved_follow_hwnd =
                            win32::find_window_by_title(sub, Some(overlay_hwnd));
                        self.resolved_follow_hwnd
                    }
                } else {
                    self.resolved_follow_hwnd =
                        win32::find_window_by_title(sub, Some(overlay_hwnd));
                    self.resolved_follow_hwnd
                }
            }
            FollowTarget::ProcessName(proc_name) => {
                if let Some(existing) = self.resolved_follow_hwnd {
                    if win32::get_window_visible_rect(existing).is_some() {
                        Some(existing)
                    } else {
                        self.resolved_follow_hwnd =
                            win32::find_window_by_process(proc_name, Some(overlay_hwnd));
                        self.resolved_follow_hwnd
                    }
                } else {
                    self.resolved_follow_hwnd =
                        win32::find_window_by_process(proc_name, Some(overlay_hwnd));
                    self.resolved_follow_hwnd
                }
            }
        };

        let Some(target) = target_hwnd else {
            return;
        };

        match win32::get_window_visible_rect(target) {
            Some(rect) => {
                if self.last_rect != Some(rect) || self.overlay_hidden {
                    win32::move_overlay_no_activate(overlay_hwnd, rect);
                    if let Some(renderer) = self.renderer.as_mut() {
                        let scale = self
                            .overlay_window
                            .as_ref()
                            .map(|w| w.scale_factor() as f32)
                            .unwrap_or(1.0);
                        renderer.resize(rect.width, rect.height, scale);
                    }
                    self.last_rect = Some(rect);
                    self.overlay_hidden = false;
                }
            }
            None => {
                if !self.overlay_hidden {
                    win32::hide_overlay_no_activate(overlay_hwnd);
                    self.overlay_hidden = true;
                }
            }
        }
    }

    fn drain_commands(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let mut any_visual_spawn = false;
        let mut need_flush = false;
        let now = self.now_secs();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                OverlayCommand::SpawnDanmaku(action) => {
                    if let Some(r) = self.renderer.as_mut() {
                        if r.submit_danmaku(action, DanmakuMeta::default(), now, &self.settings) {
                            any_visual_spawn = true;
                            need_flush = true;
                        }
                    }
                }
                OverlayCommand::SpawnDanmakuWithMeta { action, meta } => {
                    if let Some(r) = self.renderer.as_mut() {
                        if r.submit_danmaku(action, meta, now, &self.settings) {
                            any_visual_spawn = true;
                            need_flush = true;
                        }
                    }
                }
                OverlayCommand::SpawnImage {
                    action,
                    resolved_path,
                } => {
                    if let Some(r) = self.renderer.as_mut() {
                        if r.submit_image(action, resolved_path, now, &self.settings) {
                            any_visual_spawn = true;
                            need_flush = true;
                        }
                    }
                }
                OverlayCommand::SetSettings(s) => {
                    self.settings = s;
                    any_visual_spawn = true;
                    need_flush = true;
                }
                OverlayCommand::SetRuleStatuses(rules) => {
                    self.settings.rules = rules;
                    if let Some(sw) = self.settings_window.as_ref() {
                        sw.request_redraw();
                    }
                }
                OverlayCommand::SetFollowTarget(follow) => {
                    self.config.follow = follow;
                    self.resolved_follow_hwnd = None;
                    self.last_rect = None;
                    self.sync_followed_window();
                }
                OverlayCommand::OpenSettingsWindow => {
                    self.open_settings_if_closed(event_loop);
                }
                OverlayCommand::CloseSettingsWindow => {
                    self.settings_window = None;
                }
                OverlayCommand::DumpFrame(path) => {
                    if let Some(r) = self.renderer.as_mut() {
                        r.request_frame_dump(path);
                        any_visual_spawn = true;
                    }
                }
                OverlayCommand::ClearAll => {
                    if let Some(r) = self.renderer.as_mut() {
                        r.clear_all();
                        any_visual_spawn = true;
                    }
                }
                OverlayCommand::Shutdown => {
                    info!("overlay received shutdown command");
                    self.settings_window = None;
                    event_loop.exit();
                    return false;
                }
            }
        }
        if need_flush {
            if let Some(r) = self.renderer.as_mut() {
                if r.flush_pending(now, &self.settings) {
                    any_visual_spawn = true;
                }
            }
        }
        any_visual_spawn
    }

    fn open_settings_if_closed(&mut self, event_loop: &ActiveEventLoop) {
        if self.settings_window.is_some() {
            return;
        }
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        match SettingsWindow::open(
            event_loop,
            &renderer.gpu.instance,
            &renderer.gpu.adapter,
            &renderer.gpu.device,
        ) {
            Ok(sw) => {
                sw.request_redraw();
                self.settings_window = Some(sw);
            }
            Err(err) => {
                error!("failed to open settings window: {err}");
            }
        }
    }
}

impl ApplicationHandler<()> for OverlayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.overlay_window.is_some() {
            return;
        }

        let initial_rect = self.resolve_initial_rect();

        let mut attrs = WindowAttributes::default()
            .with_title("danmaku-companion-overlay")
            .with_decorations(false)
            .with_transparent(true)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_active(false)
            .with_position(PhysicalPosition::new(initial_rect.x, initial_rect.y))
            .with_inner_size(PhysicalSize::new(initial_rect.width, initial_rect.height));

        #[cfg(windows)]
        {
            attrs = attrs
                .with_skip_taskbar(true)
                .with_no_redirection_bitmap(true);
        }

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                error!("failed to create overlay window: {err}");
                event_loop.exit();
                return;
            }
        };

        let _ = window.set_cursor_hittest(false);

        let hwnd = extract_hwnd(&window).unwrap_or(0);
        let ex_style = if hwnd != 0 {
            let ex = win32::apply_overlay_styles(hwnd);
            win32::move_overlay_no_activate(hwnd, initial_rect);
            info!(
                "overlay HWND=0x{hwnd:X} ex_style=0x{ex:08X} required_ok={}",
                win32::has_required_overlay_styles(ex)
            );
            ex
        } else {
            0
        };

        match OverlayRenderer::new(Arc::clone(&window)) {
            Ok(renderer) => {
                self.overlay_window = Some(window);
                self.overlay_hwnd = Some(hwnd);
                self.last_rect = Some(initial_rect);
                self.renderer = Some(renderer);

                if self.config.open_settings_on_start {
                    self.open_settings_if_closed(event_loop);
                }
                let settings_hwnd = self
                    .settings_window
                    .as_ref()
                    .and_then(|sw| extract_hwnd(sw.window()));

                if let Some(tx) = &self.event_tx {
                    let _ = tx.send(OverlayEvent::Ready {
                        overlay_hwnd: hwnd,
                        settings_hwnd,
                        ex_style,
                    });
                }

                if let Some(w) = &self.overlay_window {
                    w.request_redraw();
                }
            }
            Err(err) => {
                error!("failed to initialize overlay renderer: {err}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: ()) {
        if self.drain_commands(event_loop) {
            if let Some(w) = &self.overlay_window {
                w.request_redraw();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if let Some(sw) = self.settings_window.as_mut() {
            if sw.id() == window_id {
                match &event {
                    WindowEvent::CloseRequested => {
                        self.settings_window = None;
                        return;
                    }
                    WindowEvent::Resized(size) => {
                        if let Some(r) = self.renderer.as_ref() {
                            sw.resize(&r.gpu.device, size.width, size.height);
                        }
                        return;
                    }
                    WindowEvent::RedrawRequested => {
                        let now = self.start_instant.elapsed().as_secs_f64();
                        let mut out_events = Vec::new();
                        if let Some(r) = self.renderer.as_ref() {
                            let info = r.runtime_info(now, &self.settings);
                            sw.render(
                                &r.gpu.device,
                                &r.gpu.queue,
                                &mut self.settings,
                                info,
                                &mut out_events,
                            );
                        }
                        let clear_req = sw.take_clear_requested();
                        if clear_req {
                            if let Some(r) = self.renderer.as_mut() {
                                r.clear_all();
                            }
                            if let Some(w) = &self.overlay_window {
                                w.request_redraw();
                            }
                        }
                        if let Some(tx) = &self.event_tx {
                            for ev in out_events {
                                let _ = tx.send(ev);
                            }
                        }
                        if let Some(w) = &self.overlay_window {
                            w.request_redraw();
                        }
                        return;
                    }
                    _ => {
                        sw.handle_event(&event);
                        return;
                    }
                }
            }
        }

        if self
            .overlay_window
            .as_ref()
            .is_some_and(|w| w.id() == window_id)
        {
            match event {
                WindowEvent::CloseRequested => {
                    event_loop.exit();
                }
                WindowEvent::Resized(size) => {
                    if let (Some(r), Some(w)) = (self.renderer.as_mut(), self.overlay_window.as_ref())
                    {
                        r.resize(size.width, size.height, w.scale_factor() as f32);
                        w.request_redraw();
                    }
                }
                WindowEvent::RedrawRequested => {
                    let now = self.now_secs();
                    if let Some(r) = self.renderer.as_mut() {
                        r.render(now, &self.settings);
                    }
                }
                _ => {}
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let spawned = self.drain_commands(event_loop);

        // Poll target window bounds lazily (~125ms) only when following another window.
        let is_following = matches!(
            self.config.follow,
            FollowTarget::Hwnd(_)
                | FollowTarget::TitleSubstring(_)
                | FollowTarget::ProcessName(_)
        );
        if is_following && self.last_follow_check.elapsed() >= Duration::from_millis(125) {
            self.last_follow_check = Instant::now();
            self.sync_followed_window();
        }

        let needs_frame = self
            .renderer
            .as_ref()
            .is_some_and(|r| r.needs_frame() || spawned);

        if needs_frame && !self.overlay_hidden {
            if let Some(w) = &self.overlay_window {
                w.request_redraw();
            }
            // Active animation: wake smoothly at ~60 Hz (present_mode Fifo vsync paces GPU).
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(16),
            ));
        } else if is_following {
            // Truly idle visually, only wake 8x/sec to track window movement (~0% CPU).
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(125),
            ));
        } else {
            // Completely idle: sleep with 0% CPU until EventLoopProxy or window event arrives!
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

fn extract_hwnd(window: &Window) -> Option<isize> {
    let handle = window.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Start the overlay event loop on the current (main) thread.
///
/// `on_ready` receives a thread-safe [`OverlayHandle`] and optional [`Receiver<OverlayEvent>`]
/// *before* the event loop blocks, allowing the caller to spawn a replay/signal driver thread.
pub fn run_overlay_loop<F>(config: OverlayConfig, on_start: F) -> Result<(), String>
where
    F: FnOnce(OverlayHandle, Receiver<OverlayEvent>),
{
    let event_loop = EventLoop::<()>::with_user_event()
        .build()
        .map_err(|e| format!("failed to create winit event loop: {e}"))?;

    let proxy = event_loop.create_proxy();
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded();

    let handle = OverlayHandle { tx: cmd_tx, proxy };
    on_start(handle, ev_rx);

    let initial_settings = config.initial_settings.clone();
    let mut app = OverlayApp {
        config,
        settings: initial_settings,
        cmd_rx,
        event_tx: Some(ev_tx),
        start_instant: Instant::now(),
        overlay_window: None,
        overlay_hwnd: None,
        renderer: None,
        settings_window: None,
        resolved_follow_hwnd: None,
        last_rect: None,
        last_follow_check: Instant::now(),
        overlay_hidden: false,
    };

    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("overlay event loop error: {e}"))
}
