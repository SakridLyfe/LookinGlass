//! Right-click context menu (OBS-projector style), drawn with egui on top of
//! the video in the same render pass chain.
//!
//! Cost model: egui only runs on frames after pointer/keyboard input or while
//! the menu is open. Otherwise the video path is untouched, with zero extra
//! work and no extra presents.

use winit::event::WindowEvent;
use winit::window::Window;

/// What the user picked in the menu.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuAction {
    /// Fullscreen on the monitor the window is on.
    FullscreenCurrent,
    /// Fullscreen on the n-th entry of `Window::available_monitors()`.
    FullscreenOn(usize),
    /// Leave fullscreen and restore the last windowed size.
    WindowedRestore,
    /// Windowed with the video area at exactly this many physical pixels.
    WindowedContent(u32, u32),
    ToggleFullscreen,
    StartRecording,
    StopRecording,
    StartReplay,
    StopReplay,
    SaveReplay,
    OpenRecordings,
    SetCardFormat(crate::capture::PixelFormat),
    RestartCapture,
    PrintStats,
    Quit,
}

/// Recorder state shown in the menu (filled by `record.rs` on Linux).
#[derive(Clone, Debug, Default)]
pub struct RecStatus {
    pub available: bool,
    /// Seconds since the current recording started.
    pub recording: Option<f64>,
    /// Seconds since instant replay started.
    pub replay: Option<f64>,
    pub replay_secs: u32,
    pub note: Option<String>,
}

/// Snapshot of app state the menu displays.
pub struct MenuInfo {
    pub fullscreen: bool,
    pub source: Option<(u32, u32)>,
    pub window_inner: (u32, u32),
    pub pixel: Option<crate::capture::PixelFormat>,
    pub rec: RecStatus,
    /// Waiting for the card to switch to YUYV before recording starts.
    pub rec_pending: bool,
    pub format_note: Option<String>,
}

fn mmss(secs: f64) -> String {
    let s = secs as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// Common content heights with their standard names. Widths follow the
/// source's aspect ratio (16:9 gives the familiar numbers).
const PRESETS: &[(u32, &str)] = &[
    (480, "480p · SD"),
    (720, "720p · HD"),
    (1080, "1080p · Full HD"),
    (1440, "1440p · QHD"),
    (2160, "2160p · 4K UHD"),
];

pub fn content_width(h: u32, source: Option<(u32, u32)>) -> u32 {
    let (sw, sh) = source.filter(|s| s.1 > 0).unwrap_or((16, 9));
    let w = (h as f64 * sw as f64 / sh as f64).round() as u32;
    w + (w & 1) // keep it even
}

pub struct Overlay {
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    /// Input arrived since egui last ran.
    dirty: bool,
    menu_open: bool,
    /// Synthetic input queued by the test hook.
    injected: Vec<egui::Event>,
    /// Tessellated output waiting to be painted.
    pending: Option<(Vec<egui::ClippedPrimitive>, egui::TexturesDelta, f32)>,
}

impl Overlay {
    pub fn new(window: &Window, device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        ctx.set_zoom_factor(1.25);
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let renderer = egui_wgpu::Renderer::new(device, format, Default::default());
        Overlay { ctx, state, renderer, dirty: false, menu_open: false, injected: Vec::new(), pending: None }
    }

    /// Feed a window event. Returns true if egui wants it (menu is using it).
    pub fn on_event(&mut self, window: &Window, ev: &WindowEvent) -> bool {
        let r = self.state.on_window_event(window, ev);
        if matches!(
            ev,
            WindowEvent::MouseInput { .. }
                | WindowEvent::CursorMoved { .. }
                | WindowEvent::CursorLeft { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::KeyboardInput { .. }
                | WindowEvent::Resized(..)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            // Plain cursor motion only matters while the menu is open (hover).
            if self.menu_open || !matches!(ev, WindowEvent::CursorMoved { .. }) {
                self.dirty = true;
            }
        }
        r.consumed && self.menu_open && matches!(ev, WindowEvent::KeyboardInput { .. })
    }

    /// Test hook: queue a synthetic pointer action at (x, y) in points.
    /// kind: 'r' right click, 'l' left click, 'm' move.
    pub fn inject(&mut self, kind: char, x: f32, y: f32) {
        let pos = egui::pos2(x, y);
        self.injected.push(egui::Event::PointerMoved(pos));
        let button = match kind {
            'r' => Some(egui::PointerButton::Secondary),
            'l' => Some(egui::PointerButton::Primary),
            _ => None,
        };
        if let Some(button) = button {
            for pressed in [true, false] {
                self.injected.push(egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Default::default(),
                });
            }
        }
        self.dirty = true;
    }

    pub fn menu_open(&self) -> bool {
        self.menu_open
    }

    /// Does the next presented frame need an egui pass?
    pub fn wants_frame(&self) -> bool {
        self.dirty || self.menu_open || self.pending.is_some()
    }

    /// Run the UI (if needed) and return the actions picked this frame.
    pub fn run(&mut self, window: &Window, info: &MenuInfo) -> Vec<MenuAction> {
        if !(self.dirty || self.menu_open) {
            return Vec::new();
        }
        self.dirty = false;
        let mut actions = Vec::new();
        let mut open = false;
        let mut raw = self.state.take_egui_input(window);
        raw.events.append(&mut self.injected);
        // winit can report the same Wayland output more than once: keep the
        // first index per name (FullscreenOn uses that index).
        let mut monitors: Vec<(usize, winit::monitor::MonitorHandle)> = Vec::new();
        for (i, m) in window.available_monitors().enumerate() {
            if m.name().is_none() || !monitors.iter().any(|(_, o)| o.name() == m.name()) {
                monitors.push((i, m));
            }
        }
        let current = window.current_monitor().and_then(|m| m.name());
        let out = self.ctx.run_ui(raw, |ui| {
            let rect = ui.max_rect();
            let bg = ui.interact(rect, egui::Id::unique("video"), egui::Sense::click());
            if bg.double_clicked() {
                actions.push(MenuAction::ToggleFullscreen);
            }
            bg.context_menu(|ui| {
                ui.set_min_width(230.0);
                // "Fullscreen ▸": click = current display, hover = list.
                let fs = ui.menu_button("Fullscreen", |ui| {
                    for (n, (i, m)) in monitors.iter().enumerate() {
                        let i = *i;
                        let name = m.name().unwrap_or_else(|| format!("Display {}", n + 1));
                        let s = m.size();
                        let hz = m.refresh_rate_millihertz().map(|r| format!(" @ {:.0} Hz", r as f64 / 1000.0));
                        let here = current.as_deref() == Some(name.as_str());
                        let label = format!("{name}  {}×{}{}", s.width, s.height, hz.unwrap_or_default());
                        if ui.add(egui::Button::selectable(here && info.fullscreen, label)).clicked() {
                            actions.push(MenuAction::FullscreenOn(i));
                            ui.close();
                        }
                    }
                });
                if fs.response.clicked() {
                    actions.push(MenuAction::FullscreenCurrent);
                    ui.close();
                }
                // "Windowed ▸": click = previous window size, hover = content sizes.
                let win = ui.menu_button("Windowed", |ui| {
                    for &(h, name) in PRESETS {
                        let w = content_width(h, info.source);
                        let is_src = info.source == Some((w, h));
                        let is_now = !info.fullscreen && info.window_inner == (w, h);
                        let label = format!("{name}  {w}×{h}{}", if is_src { "  (source, 1:1)" } else { "" });
                        if ui.add(egui::Button::selectable(is_now, label)).clicked() {
                            actions.push(MenuAction::WindowedContent(w, h));
                            ui.close();
                        }
                    }
                    if let Some((w, h)) = info.source {
                        if !PRESETS.iter().any(|&(ph, _)| ph == h && content_width(ph, info.source) == w) {
                            ui.separator();
                            if ui.button(format!("Source size  {w}×{h}  (1:1)")).clicked() {
                                actions.push(MenuAction::WindowedContent(w, h));
                                ui.close();
                            }
                        }
                    }
                });
                if win.response.clicked() {
                    actions.push(MenuAction::WindowedRestore);
                    ui.close();
                }
                ui.separator();
                let rec = &info.rec;
                let red = egui::Color32::from_rgb(235, 70, 70);
                let rec_label = match (rec.recording, rec.replay) {
                    (Some(t), _) => egui::RichText::new(format!("Recording  {}", mmss(t))).color(red),
                    (None, Some(_)) => egui::RichText::new("Recording  (replay on)"),
                    _ => egui::RichText::new("Recording"),
                };
                ui.menu_button(rec_label, |ui| {
                    ui.set_min_width(260.0);
                    if !rec.available {
                        ui.label(rec.note.clone().unwrap_or_else(|| "Recording isn't available on this platform yet".into()));
                        return;
                    }
                    if info.rec_pending {
                        ui.label("Switching the card to YUYV…");
                    } else if let Some(t) = rec.recording {
                        if ui.button(egui::RichText::new(format!("Stop recording  {}      Alt+F9", mmss(t))).color(red)).clicked() {
                            actions.push(MenuAction::StopRecording);
                            ui.close();
                        }
                    } else if ui.button("Start recording      Alt+F9").clicked() {
                        actions.push(MenuAction::StartRecording);
                        ui.close();
                    }
                    ui.separator();
                    if rec.replay.is_some() {
                        if ui.button(format!("Save replay (last {} s)      Alt+F10", rec.replay_secs)).clicked() {
                            actions.push(MenuAction::SaveReplay);
                            ui.close();
                        }
                        if ui.button("Turn instant replay off").clicked() {
                            actions.push(MenuAction::StopReplay);
                            ui.close();
                        }
                    } else if !info.rec_pending && ui.button(format!("Turn instant replay on ({} s)", rec.replay_secs)).clicked() {
                        actions.push(MenuAction::StartReplay);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Open recordings folder").clicked() {
                        actions.push(MenuAction::OpenRecordings);
                        ui.close();
                    }
                    for note in [&info.format_note, &rec.note].into_iter().flatten() {
                        ui.separator();
                        ui.label(egui::RichText::new(note).weak());
                    }
                });
                ui.menu_button("Card format", |ui| {
                    use crate::capture::PixelFormat::*;
                    for (pf, label) in [(Bgr24, "BGR3 · full colour (4:4:4)"), (Yuyv, "YUYV · recordable (4:2:2)")] {
                        if ui.add(egui::Button::selectable(info.pixel == Some(pf), label)).clicked() {
                            actions.push(MenuAction::SetCardFormat(pf));
                            ui.close();
                        }
                    }
                    if let Some(n) = &info.format_note {
                        ui.separator();
                        ui.label(egui::RichText::new(n).weak());
                    }
                });
                ui.separator();
                if ui.button("Restart capture").clicked() {
                    actions.push(MenuAction::RestartCapture);
                    ui.close();
                }
                if ui.button("Print stats to log").clicked() {
                    actions.push(MenuAction::PrintStats);
                    ui.close();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    actions.push(MenuAction::Quit);
                    ui.close();
                }
            });
            open = bg.context_menu_opened();
        });
        if open != self.menu_open {
            log::debug!("menu {}", if open { "opened" } else { "closed" });
        }
        self.menu_open = open;
        self.state.handle_platform_output(window, out.platform_output);
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.pending = Some((prims, out.textures_delta, out.pixels_per_point));
        actions
    }

    /// Paint the pending egui output over `view`.
    pub fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        let Some((prims, textures, ppp)) = self.pending.take() else { return };
        for (id, deltas) in &textures.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [size.0, size.1], pixels_per_point: ppp };
        self.renderer.update_buffers(device, queue, encoder, &prims, &screen);
        if !prims.is_empty() {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("overlay"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            self.renderer.render(&mut pass.forget_lifetime(), &prims, &screen);
        }
        for id in &textures.free {
            self.renderer.free_texture(id);
        }
    }
}
