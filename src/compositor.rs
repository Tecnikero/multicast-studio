//! Compositor en GPU (wgpu): dibuja la escena activa en una textura de programa a FPS fijos,
//! independiente de la interfaz (sigue funcionando con la ventana minimizada), y la convierte
//! a NV12 en la GPU para enviarla a FFmpeg sin conversiones en CPU.

use crate::config::{Item, SourceKind};
use crate::output::OutputHub;
use crate::sources::SourceManager;
use crate::state::{CompStats, Preview, SharedRef};
use bytemuck::{Pod, Zeroable};
use eframe::wgpu;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SLOT: u64 = 256; // alineación de offsets dinámicos de uniformes
const MAX_DRAWS: u64 = 256;
const PROGRAM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniform {
    dst: [f32; 4],
    uv: [f32; 4],
    tint: [f32; 4],
    canvas: [f32; 4],
    _pad: [f32; 48], // completa 256 bytes
}

struct SrcTex {
    fmt: u8,
    bind: wgpu::BindGroup,
    size: (u32, u32),
    seq: u64,
    tex: wgpu::Texture,
}

struct Targets {
    w: u32,
    h: u32,
    _program: wgpu::Texture,
    program_bind: wgpu::BindGroup,
    temp_view: wgpu::TextureView,
    temp_bind: wgpu::BindGroup,
    program_view: wgpu::TextureView,
    y_tex: wgpu::Texture,
    y_view: wgpu::TextureView,
    uv_tex: wgpu::Texture,
    uv_view: wgpu::TextureView,
    y_buf: wgpu::Buffer,
    uv_buf: wgpu::Buffer,
    padded: u32,
}

pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    quad: wgpu::RenderPipeline,
    pipe_y: wgpu::RenderPipeline,
    pipe_uv: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    uniform_bind: wgpu::BindGroup,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white_bind: wgpu::BindGroup,
    textures: HashMap<u64, SrcTex>,
    targets: Option<Targets>,
    generation: u64,
}

struct Draw {
    bind: DrawBind,
    u: Uniform,
}

#[derive(Clone, Copy)]
enum DrawBind {
    White,
    Src(u64),
    Temp,
}

enum Pass {
    Scene { target_temp: bool, draws: std::ops::Range<usize> },
}

impl Compositor {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compositor"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compositor.wgsl").into()),
        });
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("uniform"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(SLOT),
                },
                count: None,
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tex"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("compositor"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let make = |vs: &str, fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let over = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let quad = make("vs_quad", "fs_quad", PROGRAM_FORMAT, Some(over));
        let pipe_y = make("vs_full", "fs_y", wgpu::TextureFormat::R8Unorm, None);
        let pipe_uv = make("vs_full", "fs_uv", wgpu::TextureFormat::Rg8Unorm, None);

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: SLOT * MAX_DRAWS,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("uniforms"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(SLOT),
                }),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let mut me = Self {
            white_bind: uniform_bind.clone(), // se reemplaza abajo
            device,
            queue,
            quad,
            pipe_y,
            pipe_uv,
            uniform_buf,
            uniform_bind,
            tex_layout,
            sampler,
            textures: HashMap::new(),
            targets: None,
            generation: 0,
        };
        let (_t, white_bind) = me.make_src_texture(1, 1, Some(&[255, 255, 255, 255]));
        me.white_bind = white_bind;
        std::mem::forget(_t); // la textura blanca vive toda la ejecución
        me
    }

    fn make_src_texture(&self, w: u32, h: u32, data: Option<&[u8]>) -> (wgpu::Texture, wgpu::BindGroup) {
        self.make_tex(w, h, wgpu::TextureFormat::Rgba8Unorm, data)
    }

    fn make_tex(&self, w: u32, h: u32, format: wgpu::TextureFormat, data: Option<&[u8]>) -> (wgpu::Texture, wgpu::BindGroup) {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("source"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        if let Some(d) = data {
            self.upload(&tex, w, h, d);
        }
        let view = tex.create_view(&Default::default());
        let bind = self.tex_bind(&view);
        (tex, bind)
    }

    fn tex_bind(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tex"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }

    fn upload(&self, tex: &wgpu::Texture, w: u32, h: u32, data: &[u8]) {
        let bpp = tex.format().block_copy_size(None).unwrap_or(4);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpp * w), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    fn ensure_targets(&mut self, w: u32, h: u32, preview: &Mutex<Preview>) {
        if let Some(t) = &self.targets
            && t.w == w
            && t.h == h
        {
            return;
        }
        let d = &self.device;
        let mk = |label, format, w, h, usage| {
            d.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let rt = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
        let program = mk("program", PROGRAM_FORMAT, w, h, rt);
        let temp = mk("temp", PROGRAM_FORMAT, w, h, rt);
        let mk_plain = |label, format, w, h| {
            d.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let y_tex = mk_plain("y", wgpu::TextureFormat::R8Unorm, w, h);
        let uv_tex = mk_plain("uv", wgpu::TextureFormat::Rg8Unorm, w / 2, h / 2);
        let padded = w.div_ceil(256) * 256; // Y: w bytes/fila; UV: (w/2)*2 bytes/fila
        let mkbuf = |label, size: u64| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let y_buf = mkbuf("y_read", padded as u64 * h as u64);
        let uv_buf = mkbuf("uv_read", padded as u64 * (h / 2) as u64);
        let program_view = program.create_view(&Default::default());
        let temp_view = temp.create_view(&Default::default());
        // egui espera texturas Rgba8Unorm (no sRGB): mismo formato que el programa
        let preview_view = program.create_view(&Default::default());
        let program_bind = self.tex_bind(&program_view);
        let temp_bind = self.tex_bind(&temp_view);
        self.targets = Some(Targets {
            w,
            h,
            program_bind,
            temp_bind,
            temp_view,
            program_view,
            y_view: y_tex.create_view(&Default::default()),
            uv_view: uv_tex.create_view(&Default::default()),
            _program: program,
            y_tex,
            uv_tex,
            y_buf,
            uv_buf,
            padded,
        });
        self.generation += 1;
        let mut p = preview.lock();
        p.generation = self.generation;
        p.view = Some(preview_view);
        p.size = (w, h);
    }

    fn item_draw(&mut self, item: &Item, canvas: [f32; 4], alpha: f32, sources: &SourceManager) -> Option<Draw> {
        if !item.visible || item.w <= 0.0 || item.h <= 0.0 {
            return None;
        }
        let op = (item.opacity * alpha).clamp(0.0, 1.0);
        if op <= 0.0 {
            return None;
        }
        let uv = if item.flip_h { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
        let mut u = Uniform {
            dst: [item.x, item.y, item.w, item.h],
            uv,
            tint: [1.0; 4],
            canvas: [canvas[0], canvas[1], op, 0.0],
            _pad: [0.0; 48],
        };
        match &item.kind {
            SourceKind::Color { rgba } => {
                u.tint = rgba.map(|c| c as f32 / 255.0);
                Some(Draw { bind: DrawBind::White, u })
            }
            _ => {
                let feed = sources.feed(item.id)?;
                feed.touch();
                // la textura va con la fuente (no con el elemento): varias escenas con la misma fuente
                // comparten textura y la copia en RAM se puede soltar tras subirla
                self.feed_draw(Arc::as_ptr(&feed) as usize as u64, &feed, u)
            }
        }
    }

    /// Sube el frame nuevo del feed (si lo hay) y devuelve el dibujo.
    fn feed_draw(&mut self, id: u64, feed: &crate::sources::Feed, mut u: Uniform) -> Option<Draw> {
        let last = self.textures.get(&id).map(|t| t.seq).unwrap_or(0);
        if let Some((seq, frame)) = feed.take_if_newer(last) {
            // fmt 3 = YUVA 4:2:0 en una textura R8 de w × 2,5·h (Y, U, V, A una tras otra)
            let (tw, th, format) = if frame.fmt == 3 {
                (frame.width, frame.height * 5 / 2, wgpu::TextureFormat::R8Unorm)
            } else {
                (frame.width, frame.height, wgpu::TextureFormat::Rgba8Unorm)
            };
            let bpp = if frame.fmt == 3 { 1 } else { 4 };
            if frame.rgba.len() == (tw * th * bpp) as usize {
                let need_new = self.textures.get(&id).map(|t| t.size != (tw, th) || (t.fmt == 3) != (frame.fmt == 3)).unwrap_or(true);
                if need_new {
                    let (tex, bind) = self.make_tex(tw, th, format, None);
                    self.textures.insert(id, SrcTex { fmt: frame.fmt, tex, bind, size: (tw, th), seq: 0 });
                }
                let t = self.textures.get_mut(&id).unwrap();
                t.seq = seq;
                t.fmt = frame.fmt;
                let tex = t.tex.clone();
                self.upload(&tex, tw, th, &frame.rgba);
                drop(frame);
                feed.release(seq);
            }
        }
        let t = self.textures.get(&id)?;
        u.canvas[3] = t.fmt as f32;
        Some(Draw { bind: DrawBind::Src(id), u })
    }

    /// Renderiza un frame. Devuelve NV12 si `want_nv12`.
    fn render(&mut self, shared: &SharedRef, sources: &Mutex<SourceManager>, preview: &Mutex<Preview>, want_nv12: bool) -> Option<Vec<u8>> {
        let (w, h, scenes_to_draw, fade, stinger) = {
            let mut s = shared.lock();
            let (w, h) = (s.cfg.settings.width.max(2) & !1, s.cfg.settings.height.max(2) & !1);
            let mut fade = None;
            let mut done = false;
            let mut stinger = None;
            if let Some(tr) = &s.transition
                && let Some((feed, fin, point)) = &tr.stinger
            {
                let el = tr.start.elapsed();
                if fin.load(Ordering::Acquire) || el > Duration::from_secs(15) {
                    done = true;
                } else {
                    stinger = Some((feed.clone(), if el < *point { tr.from } else { tr.to }));
                }
            } else if let Some(tr) = &s.transition {
                let t = (tr.start.elapsed().as_secs_f32() / tr.dur.as_secs_f32().max(0.001)).clamp(0.0, 1.0);
                if t >= 1.0 {
                    done = true;
                } else {
                    fade = Some((tr.from, tr.to, t));
                }
            }
            if done {
                s.transition = None;
            }
            let collect = |id: u64| s.cfg.scene(id).map(|sc| sc.items.clone()).unwrap_or_default();
            let scenes = match (fade, &stinger) {
                (Some((from, to, _)), _) => vec![collect(from), collect(to)],
                (None, Some((_, sc))) => vec![collect(*sc)],
                _ => vec![collect(s.cfg.active_scene)],
            };
            (w, h, scenes, fade.map(|f| f.2), stinger.map(|s| s.0))
        };
        self.ensure_targets(w, h, preview);
        let canvas = [w as f32, h as f32, 1.0, 0.0];

        // 1) preparar lista de dibujo y subir texturas nuevas
        let mut draws: Vec<Draw> = Vec::new();
        let mut passes: Vec<Pass> = Vec::new();
        {
            let src = sources.lock();
            for (i, items) in scenes_to_draw.iter().enumerate() {
                let start = draws.len();
                for it in items {
                    if let Some(d) = self.item_draw(it, canvas, 1.0, &src) {
                        draws.push(d);
                    }
                }
                if i == 0
                    && let Some(feed) = &stinger
                {
                    let u = Uniform { dst: [0.0, 0.0, w as f32, h as f32], uv: [0.0, 0.0, 1.0, 1.0], tint: [1.0; 4], canvas: [canvas[0], canvas[1], 1.0, 0.0], _pad: [0.0; 48] };
                    if let Some(d) = self.feed_draw(crate::stinger::STINGER_ID, feed, u) {
                        draws.push(d);
                    }
                }
                passes.push(Pass::Scene { target_temp: i == 1, draws: start..draws.len() });
            }
        }
        let fade_draw = fade.map(|t| {
            draws.push(Draw {
                bind: DrawBind::Temp,
                u: Uniform {
                    dst: [0.0, 0.0, w as f32, h as f32],
                    uv: [0.0, 0.0, 1.0, 1.0],
                    tint: [1.0; 4],
                    canvas: [canvas[0], canvas[1], t, 0.0],
                    _pad: [0.0; 48],
                },
            });
            draws.len() - 1
        });
        draws.truncate(MAX_DRAWS as usize);
        if !draws.is_empty() {
            let bytes: Vec<u8> = draws.iter().flat_map(|d| bytemuck::bytes_of(&d.u).to_vec()).collect();
            self.queue.write_buffer(&self.uniform_buf, 0, &bytes);
        }

        let t = self.targets.as_ref().unwrap();
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let clear = wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store };
        let bind_for = |b: DrawBind| -> &wgpu::BindGroup {
            match b {
                DrawBind::White => &self.white_bind,
                DrawBind::Src(id) => &self.textures[&id].bind,
                DrawBind::Temp => &t.temp_bind,
            }
        };
        for pass in &passes {
            let Pass::Scene { target_temp, draws: range } = pass;
            let view = if *target_temp { &t.temp_view } else { &t.program_view };
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: clear })],
                ..Default::default()
            });
            rp.set_pipeline(&self.quad);
            for i in range.clone() {
                if i >= draws.len() {
                    break;
                }
                rp.set_bind_group(0, &self.uniform_bind, &[(i as u64 * SLOT) as u32]);
                rp.set_bind_group(1, bind_for(draws[i].bind), &[]);
                rp.draw(0..6, 0..1);
            }
        }
        if let Some(i) = fade_draw
            && i < draws.len()
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fade"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.program_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.set_pipeline(&self.quad);
            rp.set_bind_group(0, &self.uniform_bind, &[(i as u64 * SLOT) as u32]);
            rp.set_bind_group(1, &t.temp_bind, &[]);
            rp.draw(0..6, 0..1);
        }

        if !want_nv12 {
            self.queue.submit([enc.finish()]);
            return None;
        }

        // 2) RGB -> NV12 en la GPU
        for (pipe, view) in [(&self.pipe_y, &t.y_view), (&self.pipe_uv, &t.uv_view)] {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nv12"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: clear })],
                ..Default::default()
            });
            rp.set_pipeline(pipe);
            rp.set_bind_group(0, &self.uniform_bind, &[0]);
            rp.set_bind_group(1, &t.program_bind, &[]);
            rp.draw(0..3, 0..1);
        }
        for (tex, buf, rows, tw) in [(&t.y_tex, &t.y_buf, h, w), (&t.uv_tex, &t.uv_buf, h / 2, w / 2)] {
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo {
                    buffer: buf,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(t.padded), rows_per_image: Some(rows) },
                },
                wgpu::Extent3d { width: tw, height: rows, depth_or_array_layers: 1 },
            );
        }
        self.queue.submit([enc.finish()]);

        // 3) leer de vuelta y quitar el relleno de filas
        let ok = Arc::new(AtomicBool::new(true));
        for buf in [&t.y_buf, &t.uv_buf] {
            let ok = ok.clone();
            buf.map_async(wgpu::MapMode::Read, .., move |r| {
                if r.is_err() {
                    ok.store(false, Ordering::Relaxed);
                }
            });
        }
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let mut out = Vec::with_capacity((w * h * 3 / 2) as usize);
        if ok.load(Ordering::Relaxed) {
            for (buf, rows) in [(&t.y_buf, h), (&t.uv_buf, h / 2)] {
                if let Ok(view) = buf.get_mapped_range(..) {
                    for r in 0..rows as usize {
                        let s = r * t.padded as usize;
                        out.extend_from_slice(&view[s..s + w as usize]);
                    }
                }
            }
        }
        t.y_buf.unmap();
        t.uv_buf.unmap();
        (out.len() == (w * h * 3 / 2) as usize).then_some(out)
    }

    fn gc(&mut self, shared: &SharedRef, sources: &Mutex<SourceManager>) {
        let ids: Vec<u64> = shared.lock().cfg.scenes.iter().flat_map(|sc| sc.items.iter().map(|i| i.id)).collect();
        let tr = shared.lock().transition.is_some();
        let src = sources.lock();
        let alive: std::collections::HashSet<u64> = ids.iter().filter_map(|id| src.feed(*id)).map(|f| Arc::as_ptr(&f) as usize as u64).collect();
        drop(src);
        self.textures.retain(|id, _| alive.contains(id) || (tr && *id == crate::stinger::STINGER_ID));
    }
}

/// Lanza el hilo del compositor.
pub fn spawn(
    device: wgpu::Device,
    queue: wgpu::Queue,
    shared: SharedRef,
    sources: Arc<Mutex<SourceManager>>,
    preview: Arc<Mutex<Preview>>,
    stats: Arc<Mutex<CompStats>>,
    hub: Arc<OutputHub>,
    repaint: impl Fn() + Send + 'static,
) {
    std::thread::Builder::new()
        .name("compositor".into())
        .spawn(move || {
            let mut comp = Compositor::new(device, queue);
            let mut next = Instant::now();
            let mut last_gc = Instant::now();
            let mut fps_count = 0u32;
            let mut fps_t = Instant::now();
            loop {
                let want = hub.active();
                let fps = {
                    let s = shared.lock();
                    let canvas = s.cfg.settings.fps.clamp(10, 120);
                    // sin emitir ni grabar solo hace falta la vista previa (también en transiciones:
                    // la vista previa no muestra más FPS que los suyos)
                    if want {
                        canvas
                    } else {
                        s.cfg.settings.preview_fps.clamp(5, canvas)
                    }
                };
                let frame = Duration::from_secs_f64(1.0 / fps as f64);
                let t0 = Instant::now();
                if let Some(nv12) = comp.render(&shared, &sources, &preview, want) {
                    hub.push(Arc::new(nv12));
                }
                let ms = t0.elapsed().as_secs_f32() * 1000.0;
                fps_count += 1;
                {
                    let mut st = stats.lock();
                    st.render_ms = st.render_ms * 0.9 + ms * 0.1;
                    st.frames += 1;
                    if fps_t.elapsed() >= Duration::from_secs(1) {
                        st.fps = fps_count as f32 / fps_t.elapsed().as_secs_f32();
                        fps_count = 0;
                        fps_t = Instant::now();
                    }
                }
                repaint();
                if last_gc.elapsed() > Duration::from_secs(2) {
                    comp.gc(&shared, &sources);
                    last_gc = Instant::now();
                }
                next += frame;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else if now - next > frame * 4 {
                    next = now; // muy atrasados: re-sincronizar
                }
            }
        })
        .expect("no se pudo crear el hilo del compositor");
}
