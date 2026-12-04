//! wgpu renderer: Vulkan on Linux (native Wayland surface), D3D12/Vulkan on
//! Windows. Per frame:
//!   1. convert: raw capture bytes -> 10-bit RGB at source resolution
//!      (SDR as is; HDR10 passed through as PQ, or tonemapped to SDR when
//!      the swapchain can't do HDR)
//!   2. blit:    -> swapchain, 1:1 (nearest) when the window matches the
//!      source, aspect-correct fit (bilinear) otherwise
//!   3. ui:      overlay/menus (egui, RGBA8 offscreen) blended on top,
//!      converted to PQ at SDR white on an HDR10 swapchain
//!
//! HDR output: an `Rgb10a2Unorm` swapchain in `Bt2100Pq` (HDR10) when the
//! source is HDR10 and the surface supports it (KWin + NVIDIA does).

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

/// Intermediate (converted) picture format: 10 bits per channel, so PQ and
/// tonemapped values keep their precision.
const INTER: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;
/// egui renders into this (premultiplied, sRGB-encoded values).
pub const UI_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// How the picture is scaled to the window/display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub enum Upscaler {
    /// Bilinear (nearest when exactly 1:1).
    #[cfg_attr(test, default)]
    Smooth,
    /// FSR 1 (EASU + RCAS) when enlarging; bilinear otherwise.
    Fsr,
    /// Nearest neighbour (pixel art, retro consoles).
    Pixel,
    /// A RetroArch slang shader preset, run by librashader.
    Shader,
}

impl Upscaler {
    pub fn as_str(self) -> &'static str {
        match self {
            Upscaler::Smooth => "smooth",
            Upscaler::Fsr => "fsr",
            Upscaler::Pixel => "pixel",
            Upscaler::Shader => "shader",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "smooth" => Upscaler::Smooth,
            "fsr" => Upscaler::Fsr,
            "pixel" => Upscaler::Pixel,
            "shader" => Upscaler::Shader,
            _ => return None,
        })
    }
}

/// SDR reference white on HDR output (ITU-R BT.2408).
const SDR_WHITE_NITS: f32 = 203.0;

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
    /// EASU reads the converted picture through this.
    easu_bg: wgpu::BindGroup,
}

pub struct Renderer {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    gpu: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    convert_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    convert_bgl: wgpu::BindGroupLayout,
    blit_bgl: wgpu::BindGroupLayout,
    blit_sm: wgpu::ShaderModule,
    ui_sm: wgpu::ShaderModule,
    ui_bgl: wgpu::BindGroupLayout,
    ui_pipeline: wgpu::RenderPipeline,
    ui_params: wgpu::Buffer,
    /// Offscreen UI target (sized to the swapchain) and its bind group.
    ui_target: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup, (u32, u32))>,
    /// SDR swapchain format, and whether HDR10 output is possible.
    sdr_format: wgpu::TextureFormat,
    upscaler: Upscaler,
    /// RCAS strength in stops (0 = strongest; AMD's default is 0.2).
    sharp_stops: f32,
    up_sm: wgpu::ShaderModule,
    up_bgl: wgpu::BindGroupLayout,
    easu_pipeline: wgpu::RenderPipeline,
    rcas_pipeline: wgpu::RenderPipeline,
    up_params: wgpu::Buffer,
    /// EASU output at the viewport size and RCAS's bind group reading it.
    easu_target: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup, (u32, u32))>,
    hdr_supported: bool,
    hdr_out: bool,
    /// Loaded librashader preset chain and the preset it came from.
    shader: Option<(librashader::runtime::wgpu::FilterChain, std::path::PathBuf)>,
    shader_frames: usize,
    pub shader_error: Option<String>,
    adapter: wgpu::AdapterInfo,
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

fn make_pipeline(
    device: &wgpu::Device,
    label: &str,
    sm: &wgpu::ShaderModule,
    fs: &str,
    bgl: &wgpu::BindGroupLayout,
    target: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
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
            targets: &[Some(wgpu::ColorTargetState { format: target, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl Renderer {
    /// The DXGI swap chain behind the surface, when wgpu runs on DX12 (for
    /// presentation feedback). Changes when the surface is reconfigured.
    #[cfg(windows)]
    pub fn dxgi_swap_chain(&self) -> Option<windows::Win32::Graphics::Dxgi::IDXGISwapChain3> {
        unsafe { self.surface.as_hal::<wgpu::hal::api::Dx12>() }.and_then(|s| s.swap_chain())
    }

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
            // librashader's on-disk shader cache uses pipeline caches.
            required_features: adapter.features() & wgpu::Features::PIPELINE_CACHE,
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: limits.max_texture_dimension_2d,
                ..wgpu::Limits::default()
            },
            ..Default::default()
        }))
        .context("request_device")?;

        let caps = surface.get_capabilities(&adapter);
        for fc in &caps.format_capabilities {
            log::debug!("surface format {:?}: color spaces {:?}", fc.format, fc.color_spaces);
        }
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
        // LOOKINGLASS_NO_HDR_SWAPCHAIN=1 forces the GPU tonemap path (testing).
        let hdr_supported = std::env::var_os("LOOKINGLASS_NO_HDR_SWAPCHAIN").is_none() && caps.format_capabilities.iter().any(|fc| {
            fc.format == wgpu::TextureFormat::Rgb10a2Unorm && fc.color_spaces.contains(wgpu::SurfaceColorSpaces::BT2100_PQ)
        });
        let ui_sm = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui"),
            source: wgpu::ShaderSource::Wgsl(format!("{common}\n{}", include_str!("ui.wgsl")).into()),
        });
        let ui_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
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
        let up_sm = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("upscale"),
            source: wgpu::ShaderSource::Wgsl(format!("{common}\n{}", include_str!("upscale.wgsl")).into()),
        });
        let up_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("upscale"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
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
        let up_params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("upscale params"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ui_params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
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

        let convert_pipeline = make_pipeline(&device, "convert", &convert_sm, "fs_convert", &convert_bgl, INTER, None);
        let blit_pipeline = make_pipeline(&device, "blit", &blit_sm, "fs_blit", &blit_bgl, format, None);
        let ui_pipeline = make_pipeline(
            &device,
            "ui",
            &ui_sm,
            "fs_ui",
            &ui_bgl,
            format,
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let easu_pipeline = make_pipeline(&device, "easu", &up_sm, "fs_easu", &up_bgl, INTER, None);
        let rcas_pipeline = make_pipeline(&device, "rcas", &up_sm, "fs_rcas", &up_bgl, format, None);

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
            gpu: adapter.clone(),
            device,
            queue,
            config,
            convert_pipeline,
            blit_pipeline,
            convert_bgl,
            blit_bgl,
            blit_sm,
            ui_sm,
            ui_bgl,
            ui_pipeline,
            ui_params,
            ui_target: None,
            sdr_format: format,
            upscaler: Upscaler::Smooth,
            sharp_stops: 0.2,
            up_sm,
            up_bgl,
            easu_pipeline,
            rcas_pipeline,
            up_params,
            easu_target: None,
            shader: None,
            shader_frames: 0,
            shader_error: None,
            adapter: info.clone(),
            hdr_supported,
            hdr_out: false,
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
            format: INTER,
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
        let easu_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("easu"),
            layout: &self.up_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&rgb_view) },
                wgpu::BindGroupEntry { binding: 1, resource: self.up_params.as_entire_binding() },
            ],
        });
        self.write_params(f);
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
            easu_bg,
        });
    }

    fn write_params(&self, f: FrameFormat) {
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
                YuvMatrix::Bt2020 => 2,
            },
            f.hdr as u32,
            self.hdr_out as u32,
            0,
        ];
        let bytes: Vec<u8> = p.iter().flat_map(|v| v.to_ne_bytes()).collect();
        self.queue.write_buffer(&self.params, 0, &bytes);
    }

    pub fn set_upscaler(&mut self, u: Upscaler, sharp_stops: f32) {
        if u != self.upscaler {
            log::info!("upscaler: {u:?}");
        }
        self.upscaler = u;
        self.sharp_stops = sharp_stops.clamp(0.0, 2.0);
    }

    /// Is FSR doing work right now (enlarging, not 1:1)?
    pub fn fsr_active(&self) -> bool {
        self.src.as_ref().is_some_and(|s| {
            let (_, _, w, _, exact) = self.viewport(&s.format);
            self.upscaler == Upscaler::Fsr && !exact && w > s.format.width as f32 + 0.5
        })
    }

    fn ensure_easu_target(&mut self, w: u32, h: u32) {
        if self.easu_target.as_ref().is_some_and(|t| t.3 == (w, h)) {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("easu"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: INTER,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rcas"),
            layout: &self.up_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: self.up_params.as_entire_binding() },
            ],
        });
        self.easu_target = Some((tex, view, bg, (w, h)));
    }

    /// Load (or unload, with None) a slang shader preset. Compiles every
    /// pass, so it can take a moment for big presets; results are cached.
    pub fn set_shader(&mut self, path: Option<&std::path::Path>) {
        let same = match (&self.shader, path) {
            (Some((_, cur)), Some(p)) => cur == p,
            (None, None) => true,
            _ => false,
        };
        if same && self.shader_error.is_none() {
            return;
        }
        self.shader = None;
        self.shader_error = None;
        let Some(path) = path else { return };
        let t0 = std::time::Instant::now();
        use librashader::presets::ShaderFeatures;
        let opts = librashader::runtime::wgpu::FilterChainOptions {
            force_no_mipmaps: false,
            enable_cache: self.device.features().contains(wgpu::Features::PIPELINE_CACHE),
            adapter_info: Some(self.adapter.clone()),
        };
        match librashader::runtime::wgpu::FilterChain::load_from_path(
            path,
            ShaderFeatures::ORIGINAL_ASPECT_UNIFORMS | ShaderFeatures::FRAMETIME_UNIFORMS,
            &self.device,
            &self.queue,
            Some(&opts),
        ) {
            Ok(chain) => {
                log::info!("shader preset {} loaded in {:.0} ms", path.display(), t0.elapsed().as_secs_f64() * 1000.0);
                self.shader = Some((chain, path.to_path_buf()));
            }
            Err(e) => {
                log::warn!("shader preset {}: {e}", path.display());
                self.shader_error = Some(format!("{}: {e}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                // Remember the path so we don't retry every frame.
                self.shader = None;
            }
        }
    }

    pub fn shader_loaded(&self) -> bool {
        self.shader.is_some()
    }

    pub fn hdr_supported(&self) -> bool {
        self.hdr_supported
    }

    pub fn hdr_out(&self) -> bool {
        self.hdr_out
    }

    /// Switch the swapchain between SDR and HDR10 (PQ, BT.2020). Rebuilds
    /// the pipelines that draw into it. Returns whether HDR is now on.
    pub fn set_hdr_out(&mut self, on: bool) -> bool {
        let on = on && self.hdr_supported;
        if on == self.hdr_out {
            return on;
        }
        self.hdr_out = on;
        self.config.format = if on { wgpu::TextureFormat::Rgb10a2Unorm } else { self.sdr_format };
        self.config.color_space = if on { wgpu::SurfaceColorSpace::Bt2100Pq } else { Default::default() };
        self.surface.configure(&self.device, &self.config);
        let f = self.config.format;
        self.blit_pipeline = make_pipeline(&self.device, "blit", &self.blit_sm, "fs_blit", &self.blit_bgl, f, None);
        self.ui_pipeline = make_pipeline(
            &self.device,
            "ui",
            &self.ui_sm,
            "fs_ui",
            &self.ui_bgl,
            f,
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        self.rcas_pipeline = make_pipeline(&self.device, "rcas", &self.up_sm, "fs_rcas", &self.up_bgl, f, None);
        if let Some(s) = &self.src {
            self.write_params(s.format);
        }
        log::info!("output: {}", if on { "HDR10 (Rgb10a2Unorm, BT.2100 PQ)" } else { "SDR" });
        on
    }

    /// Offscreen UI texture at the swapchain size.
    fn ensure_ui_target(&mut self) {
        let size = (self.config.width, self.config.height);
        if self.ui_target.as_ref().is_some_and(|t| t.3 == size) {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: UI_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui"),
            layout: &self.ui_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.nearest) },
                wgpu::BindGroupEntry { binding: 2, resource: self.ui_params.as_entire_binding() },
            ],
        });
        self.ui_target = Some((tex, view, bg, size));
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

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn gpu(&self) -> &wgpu::Adapter {
        &self.gpu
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
        // FSR when enlarging: prepare its target and parameters first.
        let fsr = self.fsr_active();
        if fsr {
            let f = self.src.as_ref().unwrap().format;
            let (x, y, w, h, _) = self.viewport(&f);
            self.ensure_easu_target(w as u32, h as u32);
            let p: [f32; 8] = [f.width as f32, f.height as f32, w, h, x, y, (-self.sharp_stops).exp2(), 0.0];
            let bytes: Vec<u8> = p.iter().flat_map(|v| v.to_ne_bytes()).collect();
            self.queue.write_buffer(&self.up_params, 0, &bytes);
        }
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
            let use_shader = self.upscaler == Upscaler::Shader && self.shader.is_some();
            if use_shader {
                // Clear (letterbox), then let the preset chain draw the picture
                // into the viewport.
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
            if use_shader {
                let (chain, _) = self.shader.as_mut().unwrap();
                let out = librashader::runtime::wgpu::WgpuOutputView::new_from_raw(
                    &view,
                    librashader::runtime::Size { width: self.config.width, height: self.config.height },
                    self.config.format,
                );
                let vp = librashader::runtime::Viewport {
                    x,
                    y,
                    mvp: None,
                    output: out,
                    size: librashader::runtime::Size { width: w as u32, height: h as u32 },
                };
                self.shader_frames += 1;
                if let Err(e) = chain.frame(&s.rgb, &vp, &mut enc, self.shader_frames, None) {
                    log::warn!("shader frame: {e}");
                }
            } else if fsr {
                // EASU: converted picture → viewport-sized texture.
                let (_, easu_view, rcas_bg, _) = self.easu_target.as_ref().unwrap();
                {
                    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("easu"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: easu_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(&self.easu_pipeline);
                    pass.set_bind_group(0, &s.easu_bg, &[]);
                    pass.draw(0..3, 0..1);
                }
                // RCAS: sharpen 1:1 into the viewport.
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("rcas"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.rcas_pipeline);
                pass.set_bind_group(0, rcas_bg, &[]);
                pass.draw(0..3, 0..1);
            } else {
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
                let nearest = exact || self.upscaler == Upscaler::Pixel;
                pass.set_bind_group(0, if nearest { &s.blit_nearest_bg } else { &s.blit_linear_bg }, &[]);
                pass.draw(0..3, 0..1);
            }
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
            self.ensure_ui_target();
            let (w, h) = (self.config.width, self.config.height);
            let mut up = [0u8; 16];
            up[0..4].copy_from_slice(&(self.hdr_out as u32).to_ne_bytes());
            up[4..8].copy_from_slice(&SDR_WHITE_NITS.to_ne_bytes());
            self.queue.write_buffer(&self.ui_params, 0, &up);
            let (_, ui_view, ui_bg, _) = self.ui_target.as_ref().unwrap();
            o.paint(&self.device, &self.queue, &mut enc, ui_view, (w, h));
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ui composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.ui_pipeline);
            pass.set_bind_group(0, ui_bg, &[]);
            pass.draw(0..3, 0..1);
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
                // Rgb10a2Unorm: R in bits 0-9, G 10-19, B 20-29 → 8-bit.
                let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                out.extend_from_slice(&[((v & 0x3ff) >> 2) as u8, (((v >> 10) & 0x3ff) >> 2) as u8, (((v >> 20) & 0x3ff) >> 2) as u8]);
            }
        }
        std::fs::write(path, out)?;
        Ok(())
    }
}
