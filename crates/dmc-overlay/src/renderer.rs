//! DirectComposition transparent `wgpu` overlay renderer combining:
//! - `glyphon` + `cosmic-text` (CJK + Emoji + 4-direction black outline without extra rasterization)
//! - `ImagePipeline` (RGBA PNG & animated GIF stickers)
//! - `DanmakuScheduler` (heat-ranked, duplicate-merging, strictly non-overlapping layout)

use std::path::PathBuf;
use std::sync::Arc;

use dmc_core::{DanmakuAction, DanmakuMode, ImageAction, RgbaColor};
use glyphon::{
    Attrs, Buffer, Cache, Color as GlyphonColor, ColorMode, Family, FontSystem, Metrics,
    Resolution, Shaping, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
    Weight, Wrap,
};
use tracing::{info, warn};
use winit::window::Window;

use crate::image_pipeline::{DrawQuad, ImagePipeline};
use crate::layout::LanePlacement;
use crate::scheduler::{
    DanmakuMeta, DanmakuScheduler, MeasuredText, SchedulerEvent, SchedulerStats,
};
use crate::OverlaySettings;

const OUTLINE_OFFSETS: [(f32, f32); 4] = [(-1.5, 0.0), (1.5, 0.0), (0.0, -1.5), (0.0, 1.5)];

struct ActiveDanmaku {
    id: u64,
    buffer: Buffer,
    color: RgbaColor,
    placement: LanePlacement,
}

struct ActiveSticker {
    #[allow(dead_code)]
    id: u64,
    path: PathBuf,
    width: f32,
    height: f32,
    opacity: f32,
    placement: LanePlacement,
}

/// Snapshot of runtime overlay metrics shown in the settings UI.
#[derive(Debug, Clone, Copy, Default)]
pub struct OverlayRuntimeInfo {
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub adaptive_max_visible: usize,
    pub effective_max_visible: usize,
    pub stats: SchedulerStats,
}

pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

pub struct OverlayRenderer {
    pub gpu: GpuContext,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    scale_factor: f32,

    font_system: FontSystem,
    swash_cache: SwashCache,
    _glyphon_cache: Cache,
    viewport: Viewport,
    atlas: TextAtlas,
    text_renderer: TextRenderer,
    image_pipeline: ImagePipeline,

    scheduler: DanmakuScheduler,
    danmaku: Vec<ActiveDanmaku>,
    stickers: Vec<ActiveSticker>,
    /// Reusable per-frame quad staging slice to avoid per-frame allocations.
    frame_quads_scratch: Vec<(usize, f32, f32, f64)>,
    frame_counter: u64,
    /// True when the overlay needs one more clear frame after all items expire.
    needs_clear_frame: bool,
    /// Optional one-shot path to read back the live GPU swapchain texture as RGBA PNG.
    pending_dump_path: Option<PathBuf>,
    supports_copy_src: bool,
}

impl OverlayRenderer {
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        #[cfg(windows)]
        {
            desc.backends = wgpu::Backends::DX12;
            desc.backend_options.dx12.presentation_system =
                wgpu::Dx12SwapchainKind::DxgiFromVisual;
        }
        let instance = wgpu::Instance::new(desc);

        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| format!("failed to create overlay surface: {e}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| format!("no compatible GPU adapter found: {e}"))?;

        let adapter_info = adapter.get_info();
        info!(
            "overlay GPU adapter: {} ({:?})",
            adapter_info.name, adapter_info.backend
        );

        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor::default()),
        )
        .map_err(|e| format!("failed to request GPU device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb))
            .unwrap_or(caps.formats[0]);

        let alpha_mode = if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
        {
            wgpu::CompositeAlphaMode::PostMultiplied
        } else {
            warn!(
                "surface does not advertise transparent alpha mode; available={:?}",
                caps.alpha_modes
            );
            caps.alpha_modes[0]
        };

        info!(
            "overlay surface configured: format={:?}, alpha_mode={:?}, modes={:?}",
            format, alpha_mode, caps.alpha_modes
        );

        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let scale_factor = window.scale_factor() as f32;

        let supports_copy_src = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let usage = if supports_copy_src {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };

        let surface_config = wgpu::SurfaceConfiguration {
            usage,
            format,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &surface_config);

        let font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let glyphon_cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &glyphon_cache);
        viewport.update(&queue, Resolution { width, height });

        let color_mode = if format.is_srgb() {
            ColorMode::Accurate
        } else {
            ColorMode::Web
        };
        let mut atlas =
            TextAtlas::with_color_mode(&device, &queue, &glyphon_cache, format, color_mode);
        let text_renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);

        let image_pipeline = ImagePipeline::new(&device, format);
        image_pipeline.update_viewport(&queue, width as f32 / scale_factor, height as f32 / scale_factor);

        let logical_w = width as f32 / scale_factor;
        let logical_h = height as f32 / scale_factor;

        Ok(Self {
            gpu: GpuContext {
                instance,
                adapter,
                device,
                queue,
            },
            surface,
            surface_config,
            scale_factor,
            font_system,
            swash_cache,
            _glyphon_cache: glyphon_cache,
            viewport,
            atlas,
            text_renderer,
            image_pipeline,
            scheduler: DanmakuScheduler::new(logical_w, logical_h),
            danmaku: Vec::with_capacity(64),
            stickers: Vec::with_capacity(16),
            frame_quads_scratch: Vec::with_capacity(16),
            frame_counter: 0,
            needs_clear_frame: true,
            pending_dump_path: None,
            supports_copy_src,
        })
    }

    pub fn request_frame_dump(&mut self, path: PathBuf) {
        self.pending_dump_path = Some(path);
        self.needs_clear_frame = true;
    }

    pub fn resize(&mut self, width: u32, height: u32, scale_factor: f32) {
        if width == 0 || height == 0 {
            return;
        }
        let prev_w = self.surface_config.width;
        let prev_h = self.surface_config.height;
        let prev_scale = self.scale_factor;
        let new_scale = scale_factor.max(0.5);
        if width == prev_w && height == prev_h && (new_scale - prev_scale).abs() < 1e-4 {
            return;
        }
        self.scale_factor = new_scale;
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.gpu.device, &self.surface_config);
        self.viewport
            .update(&self.gpu.queue, Resolution { width, height });
        let logical_w = width as f32 / self.scale_factor;
        let logical_h = height as f32 / self.scale_factor;
        self.image_pipeline
            .update_viewport(&self.gpu.queue, logical_w, logical_h);
        self.scheduler.resize(logical_w, logical_h);
        self.danmaku.clear();
        self.stickers.clear();
        self.needs_clear_frame = true;
    }

    pub fn has_active_visuals(&self) -> bool {
        !self.danmaku.is_empty() || !self.stickers.is_empty() || self.scheduler.has_pending()
    }

    pub fn needs_frame(&self) -> bool {
        self.has_active_visuals() || self.needs_clear_frame
    }

    pub fn runtime_info(&self, now: f64, settings: &OverlaySettings) -> OverlayRuntimeInfo {
        let (viewport_w, viewport_h) = self.scheduler.viewport_size();
        OverlayRuntimeInfo {
            viewport_w,
            viewport_h,
            adaptive_max_visible: self.scheduler.adaptive_max_visible(&settings.layout),
            effective_max_visible: self.scheduler.effective_max_visible(&settings.layout),
            stats: self.scheduler.stats(now),
        }
    }

    pub fn clear_all(&mut self) {
        self.danmaku.clear();
        self.stickers.clear();
        self.scheduler.clear();
        self.needs_clear_frame = true;
    }

    /// Submit a danmaku item into the heat-ranked, duplicate-merging, zero-overlap scheduler.
    /// Call [`flush_pending`] after draining a command batch (or on the next render tick) to
    /// admit top-ranked waiting items onto collision-free lanes.
    pub fn submit_danmaku(
        &mut self,
        action: DanmakuAction,
        meta: DanmakuMeta,
        now: f64,
        settings: &OverlaySettings,
    ) -> bool {
        if !settings.enabled || action.text.trim().is_empty() {
            return false;
        }
        let (vp_w, _) = self.scheduler.viewport_size();
        let font_system = &mut self.font_system;
        let immediate_events =
            self.scheduler
                .enqueue_danmaku(action, meta, now, &settings.layout, |text, fs, mode| {
                    measure_text(font_system, text, fs, mode, vp_w)
                });
        let changed = self.apply_scheduler_events(immediate_events);
        changed || self.scheduler.has_pending()
    }

    /// Backward-compatible immediate single-item danmaku spawn helper.
    pub fn spawn_danmaku(
        &mut self,
        action: &DanmakuAction,
        now: f64,
        settings: &OverlaySettings,
    ) -> bool {
        let queued = self.submit_danmaku(action.clone(), DanmakuMeta::default(), now, settings);
        let flushed = self.flush_pending(now, settings);
        queued || flushed
    }

    /// Submit an image sticker (RGBA PNG or animated GIF) into the mutually-avoiding scheduler.
    pub fn submit_image(
        &mut self,
        action: ImageAction,
        resolved_path: PathBuf,
        now: f64,
        settings: &OverlaySettings,
    ) -> bool {
        if !settings.enabled {
            return false;
        }
        let Some((nat_w, nat_h)) = self.image_pipeline.ensure_loaded(
            &self.gpu.device,
            &self.gpu.queue,
            &resolved_path,
        ) else {
            return false;
        };

        let (w, h) = match (action.width, action.height) {
            (Some(w), Some(h)) => (w.max(16.0), h.max(16.0)),
            (Some(w), None) => {
                let ratio = nat_h as f32 / nat_w.max(1) as f32;
                (w.max(16.0), (w * ratio).max(16.0))
            }
            (None, Some(h)) => {
                let ratio = nat_w as f32 / nat_h.max(1) as f32;
                ((h * ratio).max(16.0), h.max(16.0))
            }
            (None, None) => (nat_w as f32, nat_h as f32),
        };

        self.scheduler
            .enqueue_image(action, resolved_path, w, h, now, &settings.layout);
        true
    }

    /// Backward-compatible immediate single-image spawn helper.
    pub fn spawn_image(
        &mut self,
        action: &ImageAction,
        resolved_path: PathBuf,
        now: f64,
        settings: &OverlaySettings,
    ) -> bool {
        if !self.submit_image(action.clone(), resolved_path, now, settings) {
            return false;
        }
        self.flush_pending(now, settings)
    }

    /// Flush pending images and highest-heat pending danmaku into collision-free lanes.
    pub fn flush_pending(&mut self, now: f64, settings: &OverlaySettings) -> bool {
        if !settings.enabled {
            return false;
        }
        let events = self.scheduler.flush(now, &settings.layout);
        self.apply_scheduler_events(events)
    }

    fn apply_scheduler_events(&mut self, events: Vec<SchedulerEvent>) -> bool {
        if events.is_empty() {
            return false;
        }
        let (vp_w, _) = self.scheduler.viewport_size();
        for ev in events {
            match ev {
                SchedulerEvent::SpawnDanmaku {
                    id,
                    text,
                    action,
                    font_size,
                    placement,
                    ..
                } => {
                    let (buffer, _) =
                        shape_text_buffer(&mut self.font_system, &text, font_size, placement.mode, vp_w);
                    self.danmaku.push(ActiveDanmaku {
                        id,
                        buffer,
                        color: action.color,
                        placement,
                    });
                }
                SchedulerEvent::UpdateDanmaku {
                    id,
                    text,
                    font_size,
                    placement,
                    ..
                } => {
                    if let Some(active) = self.danmaku.iter_mut().find(|d| d.id == id) {
                        let (buffer, _) = shape_text_buffer(
                            &mut self.font_system,
                            &text,
                            font_size,
                            placement.mode,
                            vp_w,
                        );
                        active.buffer = buffer;
                        active.placement = placement;
                    }
                }
                SchedulerEvent::SpawnImage {
                    id,
                    action,
                    resolved_path,
                    placement,
                    width,
                    height,
                } => {
                    self.stickers.push(ActiveSticker {
                        id,
                        path: resolved_path,
                        width,
                        height,
                        opacity: action.opacity.clamp(0.0, 1.0),
                        placement,
                    });
                }
            }
        }
        true
    }

    /// Prune expired danmaku & stickers. Returns true if anything changed or remains active.
    pub fn prune_expired(&mut self, now: f64) -> bool {
        let before = self.danmaku.len() + self.stickers.len();
        self.scheduler.prune_expired(now);
        self.danmaku.retain(|d| !d.placement.is_expired(now));
        self.stickers.retain(|s| !s.placement.is_expired(now));
        let after = self.danmaku.len() + self.stickers.len();
        if before > 0 && after == 0 {
            self.needs_clear_frame = true;
        }
        after > 0 || self.scheduler.has_pending() || self.needs_clear_frame
    }

    /// Render a single transparent composited frame onto the DirectComposition surface.
    pub fn render(&mut self, now: f64, settings: &OverlaySettings) {
        self.prune_expired(now);
        self.flush_pending(now, settings);

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.gpu.device, &self.surface_config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                return;
            }
        };

        let master_alpha = if settings.enabled {
            settings.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };

        // 1. Prepare sticker quads
        self.frame_quads_scratch.clear();
        if master_alpha > 0.0 {
            for (idx, s) in self.stickers.iter().enumerate() {
                let x = s.placement.x_at(now);
                let y = s.placement.y;
                let elapsed = (now - s.placement.start_time).max(0.0);
                self.frame_quads_scratch.push((idx, x, y, elapsed));
            }
        }
        let draw_quads: Vec<DrawQuad<'_>> = self
            .frame_quads_scratch
            .iter()
            .map(|&(idx, x, y, elapsed)| {
                let s = &self.stickers[idx];
                DrawQuad {
                    path: s.path.as_path(),
                    x,
                    y,
                    w: s.width,
                    h: s.height,
                    opacity: s.opacity * master_alpha,
                    elapsed_secs: elapsed,
                }
            })
            .collect();
        self.image_pipeline
            .prepare(&self.gpu.device, &self.gpu.queue, &draw_quads);

        // 2. Prepare glyphon TextAreas (4-direction black outline + foreground color)
        let phys_w = self.surface_config.width as i32;
        let phys_h = self.surface_config.height as i32;
        let bounds = TextBounds {
            left: 0,
            top: 0,
            right: phys_w,
            bottom: phys_h,
        };
        let scale = self.scale_factor;
        let mut text_areas: Vec<TextArea<'_>> =
            Vec::with_capacity(if master_alpha > 0.0 { self.danmaku.len() * 5 } else { 0 });

        if master_alpha > 0.0 {
            for d in &self.danmaku {
                let px = d.placement.x_at(now) * scale;
                let py = d.placement.y * scale;
                let fg_alpha = ((f32::from(d.color.a) * master_alpha).round() as u8).max(1);
                let outline_alpha = ((230.0 * master_alpha).round() as u8).max(1);
                let outline_color = GlyphonColor::rgba(0, 0, 0, outline_alpha);
                let fg_color = GlyphonColor::rgba(d.color.r, d.color.g, d.color.b, fg_alpha);

                for (ox, oy) in OUTLINE_OFFSETS {
                    text_areas.push(TextArea {
                        buffer: &d.buffer,
                        left: px + ox * scale,
                        top: py + oy * scale,
                        scale,
                        bounds,
                        default_color: outline_color,
                        custom_glyphs: &[],
                    });
                }
                text_areas.push(TextArea {
                    buffer: &d.buffer,
                    left: px,
                    top: py,
                    scale,
                    bounds,
                    default_color: fg_color,
                    custom_glyphs: &[],
                });
            }
        }

        if let Err(err) = self.text_renderer.prepare(
            &self.gpu.device,
            &self.gpu.queue,
            &mut self.font_system,
            &mut self.atlas,
            &self.viewport,
            text_areas,
            &mut self.swash_cache,
        ) {
            warn!("glyphon prepare error: {err:?}");
        }

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("dmc-overlay-encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dmc-overlay-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Draw stickers first, then danmaku text on top.
            self.image_pipeline.render(&mut pass, &draw_quads);
            if let Err(err) = self.text_renderer.render(&self.atlas, &self.viewport, &mut pass) {
                warn!("glyphon render error: {err:?}");
            }
        }

        let dump_job = self.pending_dump_path.take().and_then(|path| {
            if !self.supports_copy_src {
                warn!("swapchain does not support COPY_SRC; skipping frame dump");
                return None;
            }
            let w = self.surface_config.width;
            let h = self.surface_config.height;
            let unpadded_bpr = w * 4;
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_bpr = unpadded_bpr.div_ceil(align) * align;
            let readback = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dmc-frame-readback"),
                size: u64::from(padded_bpr) * u64::from(h),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &frame.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_bpr),
                        rows_per_image: Some(h),
                    },
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            Some((path, readback, w, h, padded_bpr, self.surface_config.format))
        });

        self.gpu.queue.submit(std::iter::once(encoder.finish()));

        if let Some((path, readback, w, h, padded_bpr, fmt)) = dump_job {
            save_readback_png(&self.gpu.device, &readback, w, h, padded_bpr, fmt, &path);
        }

        frame.present();

        self.needs_clear_frame = false;
        self.frame_counter += 1;
        if self.frame_counter % 180 == 0 {
            self.atlas.trim();
        }
    }
}

fn shape_text_buffer(
    font_system: &mut FontSystem,
    text: &str,
    requested_font_size: f32,
    mode: DanmakuMode,
    vp_w: f32,
) -> (Buffer, MeasuredText) {
    let mut font_size = requested_font_size.clamp(14.0, 72.0);
    let attrs = Attrs::new()
        .family(Family::SansSerif)
        .weight(Weight::BOLD);

    let shape_once = |fs: &mut FontSystem, size: f32| -> (Buffer, f32, f32) {
        let lh = (size * 1.28).ceil();
        let mut buf = Buffer::new(fs, Metrics::new(size, lh));
        buf.set_wrap(fs, Wrap::None);
        buf.set_size(fs, None, Some(lh * 2.0));
        buf.set_text(fs, text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(fs, false);
        let mut w = 0.0f32;
        for run in buf.layout_runs() {
            w = w.max(run.line_w);
        }
        (buf, w, lh)
    };

    let (mut buffer, mut measured_w, mut line_height) = shape_once(font_system, font_size);

    // Auto-fit long top/bottom pinned headlines so they stay inside the target viewport.
    if matches!(mode, DanmakuMode::Top | DanmakuMode::Bottom)
        && measured_w > vp_w * 0.90
        && measured_w > 1.0
    {
        font_size = (font_size * (vp_w * 0.90 / measured_w)).max(14.0);
        let res = shape_once(font_system, font_size);
        buffer = res.0;
        measured_w = res.1;
        line_height = res.2;
    }

    let measured = MeasuredText {
        width: (measured_w + 8.0).max(24.0),
        height: line_height,
        font_size,
    };
    (buffer, measured)
}

fn measure_text(
    font_system: &mut FontSystem,
    text: &str,
    requested_font_size: f32,
    mode: DanmakuMode,
    vp_w: f32,
) -> MeasuredText {
    let (_, measured) = shape_text_buffer(font_system, text, requested_font_size, mode, vp_w);
    measured
}

fn save_readback_png(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    width: u32,
    height: u32,
    padded_bpr: u32,
    format: wgpu::TextureFormat,
    path: &std::path::Path,
) {
    let slice = buffer.slice(..);
    let (tx, rx) = crossbeam_channel::bounded(1);
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    if rx.recv().ok().and_then(Result::ok).is_none() {
        warn!("failed to map frame readback buffer");
        return;
    }

    let is_bgra = matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    );
    let data = slice.get_mapped_range();
    let mut img = image::RgbaImage::new(width, height);
    let mut transparent_pixels = 0u64;
    let mut visible_pixels = 0u64;

    for y in 0..height {
        let row = &data[(y * padded_bpr) as usize..((y * padded_bpr) + width * 4) as usize];
        for x in 0..width {
            let i = (x * 4) as usize;
            let (r_p, g_p, b_p, a) = if is_bgra {
                (row[i + 2], row[i + 1], row[i], row[i + 3])
            } else {
                (row[i], row[i + 1], row[i + 2], row[i + 3])
            };
            if a == 0 {
                transparent_pixels += 1;
                img.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            } else {
                visible_pixels += 1;
                // Un-premultiply straight alpha for standard PNG viewers & compositors.
                let af = f32::from(a) / 255.0;
                let r = (f32::from(r_p) / af).clamp(0.0, 255.0).round() as u8;
                let g = (f32::from(g_p) / af).clamp(0.0, 255.0).round() as u8;
                let b = (f32::from(b_p) / af).clamp(0.0, 255.0).round() as u8;
                img.put_pixel(x, y, image::Rgba([r, g, b, a]));
            }
        }
    }
    drop(data);
    buffer.unmap();

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match img.save(path) {
        Ok(()) => info!(
            "dumped live GPU swapchain frame to '{}' ({}x{}, transparent_px={}, visible_px={})",
            path.display(),
            width,
            height,
            transparent_pixels,
            visible_pixels
        ),
        Err(err) => warn!("failed to save frame dump '{}': {err}", path.display()),
    }
}
