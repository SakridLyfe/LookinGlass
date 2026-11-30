//! Pop-out windows (Input ▸ Controllers…, Keyboard & mouse ▸ Key map…): separate
//! native windows (so they can sit beside the game or on another display),
//! each with its own egui and surface on LookinGlass's GPU device.

use crate::overlay::{InputInfo, KeymapState, MenuAction, controllers_ui, keymap_ui};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PanelKind {
    Controllers,
    KeyMap,
}

impl PanelKind {
    fn title(self) -> &'static str {
        match self {
            Self::Controllers => "LookinGlass — Controllers",
            Self::KeyMap => "LookinGlass — Key map",
        }
    }
    fn size(self) -> (f64, f64) {
        match self {
            Self::Controllers => (560.0, 520.0),
            Self::KeyMap => (440.0, 760.0),
        }
    }
    /// Live refresh interval.
    fn refresh(self) -> Duration {
        match self {
            Self::Controllers => Duration::from_millis(250),
            Self::KeyMap => Duration::from_millis(50),
        }
    }
}
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

pub struct PanelWindow {
    pub kind: PanelKind,
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    last_paint: Option<Instant>,
    dirty: bool,
    /// Sized to fit its contents once (the user can resize after).
    fitted: bool,
    /// Frames to let the layout settle before fitting.
    settle: u8,
    /// What the size was fitted for: (control list, editing names).
    fitted_for: (String, bool),
    keymap: KeymapState,
    /// Last pointer position (physical px).
    pointer: (f64, f64),
}

impl PanelWindow {
    pub fn open(
        kind: PanelKind,
        el: &ActiveEventLoop,
        instance: &wgpu::Instance,
        gpu: &wgpu::Adapter,
        device: &wgpu::Device,
    ) -> Result<Self> {
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title(kind.title())
                    .with_inner_size(winit::dpi::LogicalSize::new(kind.size().0, kind.size().1))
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
        Ok(Self { kind, window, surface, config, ctx, state, renderer, last_paint: None, dirty: true, fitted: false, settle: 3, fitted_for: Default::default(), keymap: Default::default(), pointer: (0.0, 0.0) })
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
        if let WindowEvent::CursorMoved { position, .. } = ev {
            self.pointer = (position.x, position.y);
        }
        // A key or button meant for the binding being set doesn't reach egui.
        if !self.learn(ev) {
            let _ = self.state.on_window_event(&self.window, ev);
        }
        self.dirty = true;
        self.window.request_redraw();
        false
    }

    /// While the Key map waits for a key: take the press. These are this
    /// focused window's own events, so nothing typed elsewhere is involved.
    fn learn(&mut self, ev: &WindowEvent) -> bool {
        use winit::event::{ElementState, MouseButton};
        use winit::platform::scancode::PhysicalKeyExtScancode;
        if self.keymap.learning.is_none() {
            return false;
        }
        let code = match ev {
            WindowEvent::Focused(false) => {
                self.keymap.learning = None;
                return false;
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                if event.state != ElementState::Pressed || event.repeat {
                    return true;
                }
                event.physical_key.to_scancode()
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                let ppp = self.ctx.pixels_per_point();
                let at = egui::pos2(self.pointer.0 as f32 / ppp, self.pointer.1 as f32 / ppp);
                if self.keymap.cancel_rect.is_some_and(|r| r.contains(at)) {
                    return false;
                }
                match button {
                    MouseButton::Left => Some(272),
                    MouseButton::Right => Some(273),
                    MouseButton::Middle => Some(274),
                    MouseButton::Back => Some(275),
                    MouseButton::Forward => Some(276),
                    MouseButton::Other(c) => Some(*c as u32),
                }
            }
            _ => return false,
        };
        if let Some(c) = code.and_then(|c| u16::try_from(c).ok()) {
            self.keymap.pressed = Some(c);
        }
        true
    }

    /// Repaint if something changed, or every 250 ms for the live status.
    pub fn due(&self) -> bool {
        self.dirty || self.last_paint.is_none_or(|t| t.elapsed() > self.kind.refresh())
    }

    /// Grow/shrink the window once to fit its contents (no scroll bar),
    /// within the display's height.
    fn fit_to(&mut self, content: Option<egui::Vec2>, info: &InputInfo) {
        // Other columns: fit again.
        let what = (info.controls.clone(), self.keymap.editing);
        if self.kind == PanelKind::KeyMap && self.fitted_for != what {
            self.fitted_for = what;
            self.fitted = false;
            self.settle = 3;
        }
        let ready = match self.kind {
            PanelKind::KeyMap => true,
            PanelKind::Controllers => info.stats.is_some(),
        };
        let Some(c) = content.filter(|_| ready && !self.fitted) else { return };
        if self.settle > 0 {
            self.settle -= 1;
            self.dirty = true;
            return;
        }
        self.fitted = true;
        // Points -> logical pixels (zoom), plus the panel's margins.
        let zoom = self.ctx.zoom_factor();
        let margin = 2.0 * 8.0 + 4.0;
        let (mut w, mut h) = ((c.x + margin) * zoom, (c.y + margin) * zoom);
        if let Some(m) = self.window.current_monitor() {
            let sf = m.scale_factor();
            let (mw, mh) = (m.size().width as f64 / sf, m.size().height as f64 / sf);
            w = w.min(mw as f32 - 40.0);
            h = h.min(mh as f32 - 80.0);
        }
        let _ = self.window.request_inner_size(winit::dpi::LogicalSize::new(w.max(360.0) as f64, h.max(200.0) as f64));
        self.dirty = true;
    }

    pub fn paint(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, info: &InputInfo) -> Vec<MenuAction> {
        self.dirty = false;
        self.last_paint = Some(Instant::now());
        // The window may have been resized without a Resized event reaching
        // us yet (our own fit-to-contents request): match the surface to the
        // window's real size, or the compositor stretches the old one.
        let sz = self.window.inner_size();
        if (sz.width.max(1), sz.height.max(1)) != (self.config.width, self.config.height) {
            self.config.width = sz.width.max(1);
            self.config.height = sz.height.max(1);
            self.surface.configure(device, &self.config);
        }
        let mut actions = Vec::new();
        let raw = self.state.take_egui_input(&self.window);
        let mut content = None;
        let out = self.ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let o = egui::ScrollArea::vertical().show(ui, |ui| match self.kind {
                    PanelKind::Controllers => controllers_ui(ui, info, &mut actions),
                    PanelKind::KeyMap => keymap_ui(ui, info, &mut self.keymap, &mut actions),
                });
                content = Some(o.content_size);
            });
        });
        self.fit_to(content, info);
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
