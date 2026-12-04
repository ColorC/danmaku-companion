//! GPU textured-quad pipeline for RGBA PNG and animated GIF stickers.
//!
//! Uses `BlendState::ALPHA_BLENDING` with straight-alpha shader output so pixels
//! composite into a `Color::TRANSPARENT` target in exact premultiplied alpha space
//! (matching DirectComposition `CompositeAlphaMode::PreMultiplied`).

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use bytemuck::{Pod, Zeroable};
use image::codecs::gif::GifDecoder;
use image::AnimationDecoder;
use tracing::warn;

const QUAD_SHADER: &str = r#"
struct Uniforms {
    viewport: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(1) @binding(0)
var tex: texture_2d<f32>;

@group(1) @binding(1)
var tex_sampler: sampler;

struct VertexIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) opacity: f32,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) opacity: f32,
};

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    let ndc_x = (in.pos.x / u.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (in.pos.y / u.viewport.y) * 2.0;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = in.uv;
    out.opacity = in.opacity;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let c = textureSample(tex, tex_sampler, in.uv);
    return vec4<f32>(c.rgb, c.a * in.opacity);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct QuadVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    opacity: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewportUniform {
    viewport: [f32; 2],
    _pad: [f32; 2],
}

pub struct GpuFrame {
    pub bind_group: wgpu::BindGroup,
    pub delay_secs: f64,
}

pub struct CachedImage {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<GpuFrame>,
    pub total_duration: f64,
}

impl CachedImage {
    pub fn frame_for_elapsed(&self, elapsed_secs: f64) -> &wgpu::BindGroup {
        if self.frames.len() <= 1 || self.total_duration <= 0.0 {
            return &self.frames[0].bind_group;
        }
        let mut t = elapsed_secs.rem_euclid(self.total_duration);
        for f in &self.frames {
            if t <= f.delay_secs {
                return &f.bind_group;
            }
            t -= f.delay_secs;
        }
        &self.frames[self.frames.len() - 1].bind_group
    }
}

pub struct DrawQuad<'a> {
    pub path: &'a Path,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub opacity: f32,
    pub elapsed_secs: f64,
}

pub struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    texture_bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: usize,
    staging_vertices: Vec<QuadVertex>,
    cache: HashMap<PathBuf, CachedImage>,
}

impl ImagePipeline {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dmc-image-shader"),
            source: wgpu::ShaderSource::Wgsl(QUAD_SHADER.into()),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dmc-image-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dmc-image-texture-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dmc-image-pipeline-layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
            ..Default::default()
        });

        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<QuadVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 8,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 16,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32,
                },
            ],
        };

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("dmc-image-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[vertex_layout],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dmc-image-uniforms"),
            size: std::mem::size_of::<ViewportUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dmc-image-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("dmc-image-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let initial_cap = 64 * 6;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dmc-image-vertices"),
            size: (initial_cap * std::mem::size_of::<QuadVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            uniform_buffer,
            uniform_bind_group,
            texture_bind_group_layout: texture_bgl,
            sampler,
            vertex_buffer,
            vertex_capacity: initial_cap,
            staging_vertices: Vec::with_capacity(initial_cap),
            cache: HashMap::new(),
        }
    }

    pub fn update_viewport(&self, queue: &wgpu::Queue, width: f32, height: f32) {
        let u = ViewportUniform {
            viewport: [width.max(1.0), height.max(1.0)],
            _pad: [0.0, 0.0],
        };
        queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&u));
    }

    /// Ensure an image file (PNG or animated GIF) is decoded and uploaded to GPU cache.
    /// Returns its natural `(width, height)` in pixels.
    pub fn ensure_loaded(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        path: &Path,
    ) -> Option<(u32, u32)> {
        if let Some(entry) = self.cache.get(path) {
            return Some((entry.width, entry.height));
        }

        let loaded = match load_image_frames(path) {
            Ok(frames) if !frames.is_empty() => frames,
            Ok(_) => {
                warn!("image '{}' decoded with zero frames", path.display());
                return None;
            }
            Err(err) => {
                warn!("failed to decode image '{}': {err}", path.display());
                return None;
            }
        };

        let width = loaded[0].0.width();
        let height = loaded[0].0.height();
        let mut gpu_frames = Vec::with_capacity(loaded.len());
        let mut total_duration = 0.0;

        for (rgba, delay_secs) in loaded {
            let size = wgpu::Extent3d {
                width: rgba.width(),
                height: rgba.height(),
                depth_or_array_layers: 1,
            };
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("dmc-sticker-tex"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                rgba.as_raw(),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * rgba.width()),
                    rows_per_image: Some(rgba.height()),
                },
                size,
            );
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dmc-sticker-bg"),
                layout: &self.texture_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            total_duration += delay_secs;
            gpu_frames.push(GpuFrame {
                bind_group: bg,
                delay_secs,
            });
        }

        self.cache.insert(
            path.to_path_buf(),
            CachedImage {
                width,
                height,
                frames: gpu_frames,
                total_duration,
            },
        );
        Some((width, height))
    }

    /// Upload quad vertices for the current frame into the reused vertex buffer.
    /// Returns draw list `(vertex_start, path_index)` pairs.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        quads: &[DrawQuad<'_>],
    ) -> usize {
        self.staging_vertices.clear();
        let mut count = 0usize;
        for q in quads {
            if !self.cache.contains_key(q.path) {
                continue;
            }
            let x0 = q.x;
            let y0 = q.y;
            let x1 = q.x + q.w;
            let y1 = q.y + q.h;
            let op = q.opacity.clamp(0.0, 1.0);
            self.staging_vertices.extend_from_slice(&[
                QuadVertex { pos: [x0, y0], uv: [0.0, 0.0], opacity: op },
                QuadVertex { pos: [x1, y0], uv: [1.0, 0.0], opacity: op },
                QuadVertex { pos: [x1, y1], uv: [1.0, 1.0], opacity: op },
                QuadVertex { pos: [x0, y0], uv: [0.0, 0.0], opacity: op },
                QuadVertex { pos: [x1, y1], uv: [1.0, 1.0], opacity: op },
                QuadVertex { pos: [x0, y1], uv: [0.0, 1.0], opacity: op },
            ]);
            count += 1;
        }

        if self.staging_vertices.is_empty() {
            return 0;
        }

        if self.staging_vertices.len() > self.vertex_capacity {
            self.vertex_capacity = self.staging_vertices.len().next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dmc-image-vertices"),
                size: (self.vertex_capacity * std::mem::size_of::<QuadVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(
            &self.vertex_buffer,
            0,
            bytemuck::cast_slice(&self.staging_vertices),
        );
        count
    }

    pub fn render<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, quads: &[DrawQuad<'_>]) {
        if self.staging_vertices.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));

        let mut vert_offset = 0u32;
        for q in quads {
            if let Some(entry) = self.cache.get(q.path) {
                let bg = entry.frame_for_elapsed(q.elapsed_secs);
                pass.set_bind_group(1, bg, &[]);
                pass.draw(vert_offset..vert_offset + 6, 0..1);
                vert_offset += 6;
            }
        }
    }
}

fn load_image_frames(path: &Path) -> Result<Vec<(image::RgbaImage, f64)>, String> {
    let is_gif = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"));

    if is_gif {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let decoder = GifDecoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        let frames = decoder
            .into_frames()
            .collect_frames()
            .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            let (num, den) = f.delay().numer_denom_ms();
            let ms = if den == 0 { 100.0 } else { (num as f64 / den as f64).max(20.0) };
            out.push((f.into_buffer(), ms / 1000.0));
        }
        return Ok(out);
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    Ok(vec![(img, 0.0)])
}
