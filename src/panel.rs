//! Input ▸ Controllers…: a separate native window (so it can sit beside the
//! game or on another display), with its own egui and surface on LookinGlass's
//! GPU device.

use crate::overlay::{InputInfo, MenuAction, controllers_ui};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

pub struct PanelWindow {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    last_paint: Option<Instant>,
    dirty: bool,
}

impl PanelWindow {
    pub fn open(
        el: &ActiveEventLoop,
        instance: &wgpu::Instance,
        gpu: &wgpu::Adapter,
        device: &wgpu::Device,
    ) -> Result<Self> {
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("LookinGlass — Controllers")
                    .with_inner_size(winit::dpi::LogicalSize::new(560.0, 520.0))
                    .with_min_inner_size(winit::dpi::LogicalSize::new(420.0, 360.0)),
            )
            .context("create Controllers window")?,
        );
        let surface = instance.create_surface(window.clone()).context("Controllers surface")?;
        let caps = surface.get_capabilities(gpu);
        // egui blends in gamma space: prefer a non-sRGB format.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let sz = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: Default::default(),
            width: sz.width.max(1),
            height: sz.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(device, &config);
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        ctx.set_zoom_factor(1.25);
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let renderer = egui_wgpu::Renderer::new(device, format, Default::default());
        window.request_redraw();
        Ok(Self { window, surface, config, ctx, state, renderer, last_paint: None, dirty: true })
    }

    /// Feed one of this window's events. Returns true when it was closed.
    pub fn on_event(&mut self, device: &wgpu::Device, ev: &WindowEvent) -> bool {
        match ev {
            WindowEvent::CloseRequested => return true,
            WindowEvent::Resized(sz) => {
                self.config.width = sz.width.max(1);
                self.config.height = sz.height.max(1);
                self.surface.configure(device, &self.config);
            }
            _ => {}
        }
        let _ = self.state.on_window_event(&self.window, ev);
        self.dirty = true;
        self.window.request_redraw();
        false
    }

    /// Repaint if something changed, or every 250 ms for the live status.
    pub fn due(&self) -> bool {
        self.dirty || self.last_paint.is_none_or(|t| t.elapsed() > Duration::from_millis(250))
    }

    pub fn paint(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, info: &InputInfo) -> Vec<MenuAction> {
        self.dirty = false;
        self.last_paint = Some(Instant::now());
        let mut actions = Vec::new();
        let raw = self.state.take_egui_input(&self.window);
        let out = self.ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| controllers_ui(ui, info, &mut actions));
            });
        });
        self.state.handle_platform_output(&self.window, out.platform_output);
        if out.viewport_output.values().any(|v| v.repaint_delay.is_zero()) {
            self.dirty = true;
        }
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            _ => {
                self.surface.configure(device, &self.config);
                self.dirty = true;
                return actions;
            }
        };
        let view = frame.texture.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: out.pixels_per_point,
        };
        self.renderer.update_buffers(device, queue, &mut enc, &prims, &screen);
        {
            let bg = egui::Visuals::dark().panel_fill;
            let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("controllers window"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg.r() as f64 / 255.0,
                            g: bg.g() as f64 / 255.0,
                            b: bg.b() as f64 / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer.render(&mut pass.forget_lifetime(), &prims, &screen);
        }
        for id in &out.textures_delta.free {
            self.renderer.free_texture(id);
        }
        queue.submit([enc.finish()]);
        queue.present(frame);
        actions
    }
}
