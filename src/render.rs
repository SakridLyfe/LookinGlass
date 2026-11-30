//! wgpu renderer: Vulkan on Linux (native Wayland surface), D3D12/Vulkan on
//! Windows. Two tiny passes per frame:
//!   1. convert: raw capture bytes -> RGBA8 at source resolution
//!   2. blit:    RGBA8 -> swapchain, 1:1 (nearest) when the window matches the
//!      source, aspect-correct fit (bilinear) otherwise.

use crate::capture::{Frame, FrameFormat, PixelFormat, YuvMatrix};
use crate::clock::now_ns;
use anyhow::{Context, Result, anyhow};
use std::sync::Arc;
use winit::window::Window;

#[derive(Default, Clone, Copy, Debug)]
pub struct RenderTimes {
    pub t_upload: u64,
    pub t_acquire: u64,
    pub t_submit: u64,
    pub t_present: u64,
}

/// Uploaded frames kept on the GPU (A/V sync mode shows frames up to ~200 ms
/// after capture, i.e. ~12 queued at 60 fps).
pub const RING: usize = 16;

struct SourceTextures {
    format: FrameFormat,
    /// Ring of raw uploads (created on demand) and their convert bind groups.
    raw: Vec<wgpu::Texture>,
    convert_bg: Vec<wgpu::BindGroup>,
    next: usize,
    /// Slot the next render converts.
    current: usize,
    rgb: wgpu::Texture,
    blit_linear_bg: wgpu::BindGroup,
    blit_nearest_bg: wgpu::BindGroup,
}

pub struct Renderer {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    convert_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    convert_bgl: wgpu::BindGroupLayout,
    blit_bgl: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
    src: Option<SourceTextures>,
    /// Rows reserved at the top (menu bar), in physical px.
    top_inset: u32,
    pub adapter_info: String,
    pub present_mode: wgpu::PresentMode,
}

pub fn parse_present_mode(s: &str) -> Option<wgpu::PresentMode> {
    Some(match s {
        "fifo" => wgpu::PresentMode::Fifo,
        "relaxed" | "fifo-relaxed" => wgpu::PresentMode::FifoRelaxed,
        "mailbox" => wgpu::PresentMode::Mailbox,
        "immediate" => wgpu::PresentMode::Immediate,
        _ => return None,
    })
}

impl Renderer {
    pub fn new(
        instance: &wgpu::Instance,
        window: Arc<Window>,
        want_mode: wgpu::PresentMode,
        frame_latency: u32,
    ) -> Result<Self> {
        let surface = instance.create_surface(window.clone()).context("create_surface")?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .context("no suitable GPU adapter")?;
        let info = adapter.get_info();
        let adapter_info = format!("{} ({:?}, {})", info.name, info.backend, info.driver_info);
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("lookinglass"),
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: limits.max_texture_dimension_2d,
                ..wgpu::Limits::default()
            },
            ..Default::default()
        }))
        .context("request_device")?;

        let caps = surface.get_capabilities(&adapter);
        // Non-sRGB swapchain: capture data is already gamma-encoded, so we want
        // bytes to pass straight through.
        let format = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm]
            .into_iter()
            .find(|f| caps.formats.contains(f))
            .or_else(|| caps.formats.iter().copied().find(|f| !f.is_srgb()))
            .unwrap_or(caps.formats[0]);
        let present_mode = if caps.present_modes.contains(&want_mode) {
            want_mode
        } else {
            log::warn!(
                "present mode {want_mode:?} unsupported (have {:?}); using Fifo",
                caps.present_modes
            );
            wgpu::PresentMode::Fifo
        };
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes[0]
        };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: frame_latency,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &config);
        log::info!(
            "GPU {adapter_info}; surface {format:?} {present_mode:?} latency {frame_latency} \
             (available {:?})",
            caps.present_modes
        );

        let common = include_str!("common.wgsl");
        let convert_sm = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("convert"),
            source: wgpu::ShaderSource::Wgsl(format!("{common}\n{}", include_str!("convert.wgsl")).into()),
        });
        let blit_sm = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit"),
            source: wgpu::ShaderSource::Wgsl(format!("{common}\n{}", include_str!("blit.wgsl")).into()),
        });

        let convert_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("convert"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blit"),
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

        let pipeline = |label, sm: &wgpu::ShaderModule, fs, bgl: &wgpu::BindGroupLayout, target| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(bgl)],
                ..Default::default()
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: sm,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: sm,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let convert_pipeline =
            pipeline("convert", &convert_sm, "fs_convert", &convert_bgl, wgpu::TextureFormat::Rgba8Unorm);
        let blit_pipeline = pipeline("blit", &blit_sm, "fs_blit", &blit_bgl, format);

        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = |f| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: f,
                min_filter: f,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                ..Default::default()
            })
        };
        let linear = sampler(wgpu::FilterMode::Linear);
        let nearest = sampler(wgpu::FilterMode::Nearest);

        Ok(Renderer {
            window,
            surface,
            device,
            queue,
            config,
            convert_pipeline,
            blit_pipeline,
            convert_bgl,
            blit_bgl,
            params,
            linear,
            nearest,
            src: None,
            top_inset: 0,
            adapter_info,
            present_mode,
        })
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || (w == self.config.width && h == self.config.height) {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
    }

    fn ensure_textures(&mut self, f: FrameFormat) {
        if self.src.as_ref().is_some_and(|s| s.format == f) {
            return;
        }
        let rgb = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rgb"),
            size: wgpu::Extent3d { width: f.width, height: f.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let rgb_view = rgb.create_view(&Default::default());
        let blit_bg = |s: &wgpu::Sampler| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("blit"),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&rgb_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(s) },
                ],
            })
        };
        let blit_linear_bg = blit_bg(&self.linear);
        let blit_nearest_bg = blit_bg(&self.nearest);
        let p: [u32; 8] = [
            f.width,
            f.height,
            match f.pixel {
                PixelFormat::Bgr24 => 0,
                PixelFormat::Yuyv => 1,
            },
            f.full_range as u32,
            match f.matrix {
                YuvMatrix::Bt601 => 0,
                YuvMatrix::Bt709 => 1,
            },
            0,
            0,
            0,
        ];
        let bytes: Vec<u8> = p.iter().flat_map(|v| v.to_ne_bytes()).collect();
        self.queue.write_buffer(&self.params, 0, &bytes);
        log::info!("renderer: source textures for {f}");
        self.src = Some(SourceTextures {
            format: f,
            raw: Vec::new(),
            convert_bg: Vec::new(),
            next: 0,
            current: 0,
            rgb,
            blit_linear_bg,
            blit_nearest_bg,
        });
    }

    /// Create ring slot `i` (raw texture + bind group) if it doesn't exist.
    fn ensure_slot(&mut self, i: usize) {
        let s = self.src.as_mut().unwrap();
        while s.raw.len() <= i {
            let f = s.format;
            let raw = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("raw"),
                size: wgpu::Extent3d { width: f.stride, height: f.height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Uint,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = raw.create_view(&Default::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("convert"),
                layout: &self.convert_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: self.params.as_entire_binding() },
                ],
            });
            s.raw.push(raw);
            s.convert_bg.push(bg);
        }
    }

    /// Show this uploaded frame on the next render.
    pub fn select(&mut self, slot: usize) {
        if let Some(s) = self.src.as_mut() {
            if slot < s.raw.len() {
                s.current = slot;
            }
        }
    }

    /// Copy the frame into the next ring slot and return the slot. The
    /// caller can drop the frame (returning the V4L2 buffer) right after.
    /// `ring` slots are used round-robin (1 = always the same slot).
    pub fn upload(&mut self, frame: &Frame, ring: usize) -> usize {
        self.ensure_textures(frame.format);
        let slot = {
            let s = self.src.as_mut().unwrap();
            let slot = s.next % ring.clamp(1, RING);
            s.next = slot + 1;
            slot
        };
        self.ensure_slot(slot);
        let s = self.src.as_ref().unwrap();
        let f = s.format;
        let data = frame.data.bytes();
        let need = (f.stride * f.height) as usize;
        if data.len() < need {
            log::warn!("short frame: {} < {need} bytes", data.len());
            return slot;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &s.raw[slot],
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data[..need],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(f.stride), rows_per_image: Some(f.height) },
            wgpu::Extent3d { width: f.stride, height: f.height, depth_or_array_layers: 1 },
        );
        slot
    }

    /// Viewport rectangle (x, y, w, h) and whether it is an exact 1:1 copy.
    pub fn set_top_inset(&mut self, px: u32) {
        self.top_inset = px.min(self.config.height.saturating_sub(1));
    }

    fn viewport(&self, f: &FrameFormat) -> (f32, f32, f32, f32, bool) {
        // The picture goes in the area below any reserved top rows.
        let top = self.top_inset as f32;
        let (ww, wh) = (self.config.width as f32, (self.config.height - self.top_inset) as f32);
        let (sw, sh) = (f.width as f32, f.height as f32);
        if self.config.width == f.width && self.config.height - self.top_inset == f.height {
            return (0.0, top, ww, wh, true);
        }
        let scale = (ww / sw).min(wh / sh);
        let (vw, vh) = ((sw * scale).round(), (sh * scale).round());
        (((ww - vw) / 2.0).floor(), top + ((wh - vh) / 2.0).floor(), vw, vh, false)
    }

    /// Convert + blit + present. `before_present` runs right before
    /// `queue.present` (used to request Wayland presentation feedback for
    /// exactly this commit).
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    pub fn render(
        &mut self,
        overlay: Option<&mut crate::overlay::Overlay>,
        before_present: impl FnOnce(),
    ) -> Result<RenderTimes> {
        let mut t = RenderTimes { t_upload: now_ns(), ..Default::default() };
        let st = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(st) | wgpu::CurrentSurfaceTexture::Suboptimal(st) => st,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return Err(anyhow!("surface outdated; reconfigured"));
            }
            other => return Err(anyhow!("get_current_texture: {other:?}")),
        };
        t.t_acquire = now_ns();
        let view = st.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        if let Some(s) = self.src.as_ref().filter(|s| !s.convert_bg.is_empty()) {
            let rgb_view = s.rgb.create_view(&Default::default());
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("convert"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &rgb_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&self.convert_pipeline);
                pass.set_bind_group(0, &s.convert_bg[s.current.min(s.convert_bg.len().saturating_sub(1))], &[]);
                pass.draw(0..3, 0..1);
            }
            let (x, y, w, h, exact) = self.viewport(&s.format);
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_viewport(x, y, w, h, 0.0, 1.0);
            pass.set_pipeline(&self.blit_pipeline);
            pass.set_bind_group(0, if exact { &s.blit_nearest_bg } else { &s.blit_linear_bg }, &[]);
            pass.draw(0..3, 0..1);
        } else {
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
        }
        if let Some(o) = overlay {
            o.paint(&self.device, &self.queue, &mut enc, &view, (self.config.width, self.config.height));
        }
        self.queue.submit([enc.finish()]);
        t.t_submit = now_ns();
        self.window.pre_present_notify();
        before_present();
        self.queue.present(st);
        t.t_present = now_ns();
        Ok(t)
    }

    /// Read back the converted RGB texture and write it as a binary PPM
    /// (checks the GPU colour conversion without screenshots).
    pub fn dump_rgb(&self, path: &str) -> Result<()> {
        let s = self.src.as_ref().context("no frame yet")?;
        let (w, h) = (s.format.width, s.format.height);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &s.rgb,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .map_err(|e| anyhow!("poll: {e:?}"))?;
        let data = slice.get_mapped_range().map_err(|e| anyhow!("map: {e:?}"))?;
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        for y in 0..h as usize {
            let r = &data[y * row as usize..][..w as usize * 4];
            for px in r.chunks_exact(4) {
                out.extend_from_slice(&px[..3]);
            }
        }
        std::fs::write(path, out)?;
        Ok(())
    }
}
