//! Separate decorated `egui` settings window running on the same `winit` event loop
//! and sharing the overlay's `wgpu::Device` and `wgpu::Queue`.

use std::sync::Arc;

use egui::FontDefinitions;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowAttributes, WindowId};

use crate::layout::{OverflowPolicy, PlacementArea, SpeedMode};
use crate::renderer::OverlayRuntimeInfo;
use crate::{OverlayEvent, OverlaySettings};

pub struct SettingsWindow {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    clear_requested: bool,
}

impl SettingsWindow {
    pub fn open(
        event_loop: &ActiveEventLoop,
        instance: &wgpu::Instance,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
    ) -> Result<Self, String> {
        let attrs = WindowAttributes::default()
            .with_title("弹幕伴玩 · 设置面板")
            .with_inner_size(winit::dpi::LogicalSize::new(450.0, 620.0))
            .with_resizable(true);

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("failed to create settings window: {e}"))?,
        );

        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| format!("failed to create settings surface: {e}"))?;

        let caps = surface.get_capabilities(adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
        };
        surface.configure(device, &surface_config);

        let egui_ctx = egui::Context::default();
        install_cjk_fallback_font(&egui_ctx);

        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );

        let egui_renderer = egui_wgpu::Renderer::new(
            device,
            format,
            egui_wgpu::RendererOptions::default(),
        );

        Ok(Self {
            window,
            surface,
            surface_config,
            egui_ctx,
            egui_state,
            egui_renderer,
            clear_requested: false,
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn window(&self) -> &Window {
        &self.window
    }

    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(device, &self.surface_config);
        self.window.request_redraw();
    }

    pub fn handle_event(&mut self, event: &WindowEvent) -> bool {
        let resp = self.egui_state.on_window_event(&self.window, event);
        if resp.repaint {
            self.window.request_redraw();
        }
        resp.consumed
    }

    pub fn take_clear_requested(&mut self) -> bool {
        std::mem::take(&mut self.clear_requested)
    }

    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        settings: &mut OverlaySettings,
        runtime_info: OverlayRuntimeInfo,
        emitted_events: &mut Vec<OverlayEvent>,
    ) {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(device, &self.surface_config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => return,
        };

        let raw_input = self.egui_state.take_egui_input(&self.window);
        let mut settings_changed = false;
        let mut clear_clicked = false;
        let mut toggled_rules: Vec<(String, bool)> = Vec::new();
        let prev_muted = settings.audio_muted;

        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.heading("弹幕伴玩 · 设置面板");
                ui.separator();

                // 1. Master switch & quick actions
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut settings.enabled, "总开关（启用弹幕与贴图覆盖）")
                        .changed()
                    {
                        settings_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut settings.audio_muted, "静音（音效/BGM/台词）").changed() {
                        settings_changed = true;
                    }
                    if ui.button("清空当前屏幕").clicked() {
                        clear_clicked = true;
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("密度与防重叠策略").strong());

                if ui
                    .add(
                        egui::Slider::new(&mut settings.layout.density, 0.1..=1.0)
                            .text("弹幕密度"),
                    )
                    .changed()
                {
                    settings_changed = true;
                }

                let adaptive_cap = runtime_info.adaptive_max_visible.max(2);
                let mut auto_cap = settings.layout.max_visible_override.is_none();
                if ui
                    .checkbox(
                        &mut auto_cap,
                        format!(
                            "同屏上限随窗口自适应（当前 {:.0}×{:.0} → {} 条）",
                            runtime_info.viewport_w, runtime_info.viewport_h, adaptive_cap
                        ),
                    )
                    .changed()
                {
                    settings.layout.max_visible_override = if auto_cap {
                        None
                    } else {
                        Some(adaptive_cap)
                    };
                    settings_changed = true;
                }
                if let Some(ref mut manual_cap) = settings.layout.max_visible_override {
                    let mut val = *manual_cap as u32;
                    if ui
                        .add(egui::Slider::new(&mut val, 2..=100).text("手动同屏上限（条）"))
                        .changed()
                    {
                        *manual_cap = val as usize;
                        settings_changed = true;
                    }
                }

                if ui
                    .checkbox(
                        &mut settings.layout.merge_duplicates,
                        "合并相同/近似弹幕（显示 ×N）",
                    )
                    .changed()
                {
                    settings_changed = true;
                }

                if ui
                    .add(
                        egui::Slider::new(&mut settings.opacity, 0.2..=1.0)
                            .text("整体不透明度"),
                    )
                    .changed()
                {
                    settings_changed = true;
                }

                ui.horizontal_wrapped(|ui| {
                    for policy in [
                        OverflowPolicy::OverlapEarliest,
                        OverflowPolicy::Strict,
                        OverflowPolicy::Curtain,
                    ] {
                        if ui
                            .selectable_value(&mut settings.layout.overflow, policy, policy.label())
                            .changed()
                        {
                            settings_changed = true;
                        }
                    }
                });

                ui.label(
                    egui::RichText::new(format!(
                        "当前同屏 {} / {} 条（待排 {}，已合并 {}）",
                        runtime_info.stats.active_danmaku,
                        runtime_info.effective_max_visible,
                        runtime_info.stats.pending_danmaku,
                        runtime_info.stats.total_merged,
                    ))
                    .small()
                    .weak(),
                );

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("投放方式").strong());

                ui.horizontal_wrapped(|ui| {
                    for area in [
                        PlacementArea::TopSafe,
                        PlacementArea::TopThird,
                        PlacementArea::FullScreen,
                        PlacementArea::Sidebar,
                    ] {
                        if ui
                            .selectable_value(
                                &mut settings.layout.placement_area,
                                area,
                                area.label(),
                            )
                            .changed()
                        {
                            settings_changed = true;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut settings.layout.allow_scroll, "滚动弹幕")
                        .changed()
                    {
                        settings_changed = true;
                    }
                    if ui
                        .checkbox(&mut settings.layout.allow_top, "顶部固定")
                        .changed()
                    {
                        settings_changed = true;
                    }
                    if ui
                        .checkbox(&mut settings.layout.allow_bottom, "底部固定")
                        .changed()
                    {
                        settings_changed = true;
                    }
                });

                let mut is_const_speed =
                    matches!(settings.layout.speed_mode, SpeedMode::ConstantSpeed { .. });
                ui.horizontal(|ui| {
                    ui.label("速度模型：");
                    if ui.radio_value(&mut is_const_speed, true, "等速模式").changed() {
                        settings.layout.speed_mode = SpeedMode::ConstantSpeed { px_per_sec: 220.0 };
                        settings_changed = true;
                    }
                    if ui.radio_value(&mut is_const_speed, false, "等时长模式").changed() {
                        settings.layout.speed_mode = SpeedMode::ConstantDuration { secs: 6.5 };
                        settings_changed = true;
                    }
                });
                match &mut settings.layout.speed_mode {
                    SpeedMode::ConstantSpeed { px_per_sec } => {
                        if ui
                            .add(egui::Slider::new(px_per_sec, 100.0..=480.0).text("速度 (px/s)"))
                            .changed()
                        {
                            settings_changed = true;
                        }
                    }
                    SpeedMode::ConstantDuration { secs } => {
                        if ui
                            .add(egui::Slider::new(secs, 3.0..=12.0).text("停留时长 (s)"))
                            .changed()
                        {
                            settings_changed = true;
                        }
                    }
                }

                if !settings.rules.is_empty() {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(egui::RichText::new("扳机规则逐条开关").strong());
                    egui::ScrollArea::vertical()
                        .max_height(150.0)
                        .show(ui, |ui| {
                            for rule in &mut settings.rules {
                                if ui.checkbox(&mut rule.enabled, &rule.name).changed() {
                                    toggled_rules.push((rule.id.clone(), rule.enabled));
                                }
                            }
                        });
                }
            });
        });

        self.egui_state
            .handle_platform_output(&self.window, full_output.platform_output);

        if clear_clicked {
            self.clear_requested = true;
        }
        if settings.audio_muted != prev_muted {
            emitted_events.push(OverlayEvent::AudioMuteChanged(settings.audio_muted));
        }
        for (rule_id, enabled) in toggled_rules {
            emitted_events.push(OverlayEvent::RuleToggled { rule_id, enabled });
        }
        if settings_changed {
            emitted_events.push(OverlayEvent::SettingsChanged(settings.clone()));
        }

        let paint_jobs = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);
        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point: full_output.pixels_per_point,
        };

        for (id, delta) in &full_output.textures_delta.set {
            self.egui_renderer
                .update_texture(device, queue, *id, delta);
        }

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("dmc-settings-encoder"),
        });
        let user_cmds = self.egui_renderer.update_buffers(
            device,
            queue,
            &mut encoder,
            &paint_jobs,
            &screen_desc,
        );

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        {
            let rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dmc-settings-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.11,
                            g: 0.12,
                            b: 0.14,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut rpass = rpass.forget_lifetime();
            self.egui_renderer
                .render(&mut rpass, &paint_jobs, &screen_desc);
        }

        queue.submit(user_cmds.into_iter().chain(std::iter::once(encoder.finish())));
        frame.present();

        for id in &full_output.textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
    }
}

fn install_cjk_fallback_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts.font_data.insert(
                "win_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("win_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("win_cjk".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}
