//! Left-edge menu, volume bar and other controls, drawn with egui on top of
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
    SetVolume(f32),
    SetLaunchMode(LaunchMode),
    ToggleMenuBar,
    ToggleHdr,
    SetUpscaler(crate::render::Upscaler),
    /// Preset path relative to the shaders folder.
    SetShader(String),
    /// RCAS sharpening in stops (0 = strongest).
    SetSharpness(f32),
    SelectProfile(String),
    AddProfile(String),
    RemoveProfile,
    /// true = force A/V sync, false = prioritize low latency.
    SetAvSync(bool),
    /// Audio frames per cycle (Settings ▸ Audio buffer).
    SetAudioQuantum(u32),
    CenterWindow,
    /// P: step the performance overlay to its next level.
    TogglePerf,
    SetPerfLevel(OverlayLevel),
    SetControllerLevel(OverlayLevel),
    /// Input ▸ Send to console (Ctrl+I).
    InputSend(bool),
    /// Forget the console and advertise for pairing.
    InputPair,
    InputForget,
    InputWake,
    InputRecenter,
    /// Measure this game's stick response from the picture / forget it.
    MeasureStick,
    ForgetStick,
    InputIdentify,
    /// Set one game-profile setting (key, value).
    SetGame(&'static str, String),
    SelectGame(String),
    AddGame(String),
    RemoveGame,
    /// Keyboard and mouse back to the desktop (true) or to the console.
    KbmRelease(bool),
    ShowControllers(bool),
    /// Key map over the picture (K), or as its own window.
    ShowKeyMap(bool),
    PopOutKeyMap,
    /// A setting that isn't per game (key, value).
    SetPref(&'static str, String),
    SetVideoDevice(String),
    /// None = match the capture card automatically.
    SetAudioInput(Option<String>),
    AudioOff,
    /// None = system default.
    SetAudioOutput(Option<String>),
    ToggleMute,
    RestartCapture,
    PrintStats,
    Quit,
}

/// Device choices for the Devices menu.
#[derive(Clone, Default)]
pub struct DeviceMenu {
    /// (path/id, name)
    pub video: Vec<(String, String)>,
    pub video_current: String,
    pub audio_in: Vec<(String, String)>,
    /// None = automatic (match the card); Some("off"); Some(id).
    pub audio_in_choice: Option<String>,
    pub audio_out: Vec<(String, String)>,
    /// None = system default.
    pub audio_out_choice: Option<String>,
    pub card_name: String,
}

/// Input menu state: the controller bridge service and this profile's settings.
#[derive(Default)]
pub struct InputInfo {
    /// The lookinglass-pad service is reachable.
    pub available: bool,
    pub stats: Option<crate::controller::ControllerStats>,
    pub gyro: bool,
    pub gyro_gain: f32,
    pub invert_pitch: bool,
    pub invert_yaw: bool,
    pub swap_ab: bool,
    /// Game profile in use, and all of them.
    pub game: String,
    pub games: Vec<String>,
    pub kbm: bool,
    /// "hybrid", "stick" or "gyro".
    pub mouse_mode: String,
    pub aim_button: String,
    pub mouse_stick_sens: f32,
    pub mouse_deadzone: f32,
    pub mouse_gyro_sens: f32,
    pub mouse_invert_y: bool,
    pub mouse_curve: f32,
    pub mouse_catchup_ms: f32,
    pub mouse_max_owed: f32,
    /// Measured stick response of this game (replaces deadzone and curve).
    pub response: Option<crate::response::Response>,
    /// Control list in use ("none" or a list id), names the user changed, and
    /// every list there is.
    pub controls: String,
    pub names: crate::controls::Names,
    pub control_lists: std::sync::Arc<Vec<crate::controls::List>>,
    /// Keyboard/mouse bindings of this game.
    pub bindings: crate::keymap::Map,
    /// Key map over the picture: shown, how solid its background is (0..1) and
    /// where it is (points from the right and top edges).
    pub keymap_open: bool,
    pub keymap_opacity: f32,
    pub keymap_pos: Option<(f32, f32)>,
}

impl InputInfo {
    /// The keyboard and mouse belong to the game right now.
    pub fn playing(&self) -> bool {
        self.stats.as_ref().is_some_and(|s| s.kbm.captured)
    }

    /// One-line status for the menu.
    pub fn status(&self) -> String {
        let Some(s) = &self.stats else { return "Bridge service not responding".into() };
        match s.state.as_str() {
            _ if !s.enabled => "Off".into(),
            "pairing" => "Pairing: on the Switch 2 open Controllers, then Pair New Controllers".into(),
            "waiting" => "Paired · press a controller button to connect".into(),
            "connecting" => "Connecting…".into(),
            "connected" => {
                let p = s.player.map(|p| format!(" · Player {p}")).unwrap_or_default();
                format!("Switch 2{p} · {:.0} ms · {}/s", s.link_ms, s.rate)
            }
            st => st.to_string(),
        }
    }
}

/// Live data for the performance overlay (oldest sample first).
#[derive(Default)]
pub struct PerfData {
    /// Capture timestamp → on screen, per frame (ms).
    pub latency: Vec<f32>,
    /// Dequeue → present submitted, per frame (ms): LookinGlass's own share.
    pub app: Vec<f32>,
    /// Interval between consecutive frames on screen (ms).
    pub interval: Vec<f32>,
    /// Source frame period (ms), the reference line for intervals.
    pub nominal: f32,
    /// Estimated audio capture → speaker latency per frame (ms; NaN = none).
    pub audio: Vec<f32>,
    /// Audio latency − video latency, p50 over the window (ms).
    pub sync_ms: Option<f32>,
    /// Label/value rows shown above the graphs.
    pub rows: Vec<(String, String)>,
    /// Switch 2 controller bridge, while it's running.
    pub controller: Option<crate::controller::ControllerStats>,
    /// Frames shown in the last second.
    pub fps: usize,
    pub level: OverlayLevel,
    pub controller_level: OverlayLevel,
}

/// How much an overlay panel shows (Settings ▸ Performance / Controller
/// overlay), like Steam's overlay levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OverlayLevel {
    #[default]
    Off,
    /// One line of key numbers.
    Compact,
    /// The numbers, no graphs.
    Text,
    /// The graphs, no table.
    Graphs,
    /// Numbers and graphs.
    Full,
}

impl OverlayLevel {
    pub const ALL: [OverlayLevel; 5] = [Self::Off, Self::Compact, Self::Text, Self::Graphs, Self::Full];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Compact => "compact",
            Self::Text => "text",
            Self::Graphs => "graphs",
            Self::Full => "full",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Compact => "Compact (one line)",
            Self::Text => "Text only",
            Self::Graphs => "Graphs only",
            Self::Full => "Full",
        }
    }
    /// The next level, for the P key (wraps to Off).
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|l| *l == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
    fn rows(self) -> bool {
        matches!(self, Self::Text | Self::Full)
    }
    fn graphs(self) -> bool {
        matches!(self, Self::Graphs | Self::Full)
    }
}

/// What LookinGlass does when it starts (Settings ▸ When LookinGlass opens).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub enum LaunchMode {
    /// Same display, fullscreen/windowed state and window size as last time.
    #[cfg_attr(test, default)]
    Remember,
    /// Fullscreen on the main display.
    Fullscreen,
    /// A window on the main display.
    Windowed,
}

impl LaunchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LaunchMode::Remember => "remember",
            LaunchMode::Fullscreen => "fullscreen",
            LaunchMode::Windowed => "windowed",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "remember" => LaunchMode::Remember,
            "fullscreen" => LaunchMode::Fullscreen,
            "windowed" => LaunchMode::Windowed,
            _ => return None,
        })
    }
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
#[cfg_attr(test, derive(Default))]
pub struct MenuInfo {
    pub fullscreen: bool,
    pub source: Option<(u32, u32)>,
    pub window_inner: (u32, u32),
    pub pixel: Option<crate::capture::PixelFormat>,
    pub rec: RecStatus,
    /// Waiting for the card to switch to YUYV before recording starts.
    pub rec_pending: bool,
    pub format_note: Option<String>,
    /// (volume 0..1, muted) when audio is running.
    pub volume: Option<(f32, bool)>,
    pub audio_note: Option<String>,
    pub launch_mode: LaunchMode,
    /// Some while either overlay panel is shown.
    pub perf: Option<PerfData>,
    pub perf_level: OverlayLevel,
    pub controller_level: OverlayLevel,
    pub input: InputInfo,
    /// Message over the picture, with a progress 0..1.
    pub banner: Option<(String, Option<f32>)>,
    pub devices: DeviceMenu,
    /// Draw the menu bar (enabled and windowed).
    pub menu_bar: bool,
    /// The menu-bar setting itself (for the Settings ▸ Menu bar tick).
    pub menu_bar_setting: bool,
    pub hdr_setting: bool,
    pub hdr_active: bool,
    pub hdr_note: Option<String>,
    /// A/V mode setting: force sync (true) or prioritize low latency.
    pub av_sync: bool,
    pub audio_quantum: u32,
    pub upscaler: crate::render::Upscaler,
    pub shader_preset: Option<String>,
    pub shader_index: std::sync::Arc<Vec<(String, Vec<String>)>>,
    pub shader_error: Option<String>,
    pub sharpness: f32,
    pub profile: String,
    pub profiles: Vec<String>,
    /// Name of the main display (KDE's primary output), for labels.
    pub main_display: Option<String>,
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
    /// Volume bar shown (mouse recently moved); egui runs every frame then.
    bar_visible: bool,
    /// Performance overlay shown: egui runs every frame then.
    perf_visible: bool,
    /// Menu bar shown: egui runs every frame then.
    menubar_visible: bool,
    /// Message shown over the picture: egui runs every frame then.
    banner_visible: bool,
    /// Pointer is over the bar or dragging its slider: keep it up.
    pub bar_hovered: bool,
    /// Left-edge menu.
    side: SideMenu,
    /// Key map over the picture.
    keymap: KeymapState,
    keymap_open: bool,
    /// Last pointer position (physical px).
    pointer: (f64, f64),
    /// Bottom of the performance panel last drawn (points).
    perf_bottom: f32,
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
        Overlay {
            ctx,
            state,
            renderer,
            dirty: false,
            menu_open: false,
            bar_visible: false,
            perf_visible: false,
            menubar_visible: false,
            banner_visible: false,
            bar_hovered: false,
            side: SideMenu::default(),
            keymap: KeymapState::default(),
            keymap_open: false,
            pointer: (0.0, 0.0),
            perf_bottom: 0.0,
            injected: Vec::new(),
            pending: None,
        }
    }

    /// Feed a window event. Returns true if egui wants it (menu is using it).
    pub fn on_event(&mut self, window: &Window, ev: &WindowEvent) -> bool {
        if let WindowEvent::CursorMoved { position, .. } = ev {
            self.pointer = (position.x, position.y);
        }
        // A key or button meant for the binding being set goes nowhere else.
        if self.keymap_open && self.keymap.learn(ev, self.pointer, self.ctx.pixels_per_point()) {
            self.dirty = true;
            return true;
        }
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
        // Typing in the key map isn't for the app's shortcuts.
        let typing = self.keymap_open && self.ctx.egui_wants_keyboard_input();
        r.consumed && (self.menu_open || typing) && matches!(ev, WindowEvent::KeyboardInput { .. })
    }

    /// Test hook: queue a synthetic pointer action at (x, y) in points.
    /// kind: 'r' right click, 'l' left click, 'm' move, 'p'/'u' left press/release.
    pub fn inject(&mut self, kind: char, x: f32, y: f32) {
        let pos = egui::pos2(x, y);
        self.injected.push(egui::Event::PointerMoved(pos));
        let button = match kind {
            'r' => Some(egui::PointerButton::Secondary),
            'l' => Some(egui::PointerButton::Primary),
            _ => None,
        };
        let phases: &[bool] = match kind {
            'p' => &[true],
            'u' => &[false],
            _ => &[true, false],
        };
        let button = if matches!(kind, 'p' | 'u') { Some(egui::PointerButton::Primary) } else { button };
        if let Some(button) = button {
            for &pressed in phases {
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

    pub fn set_bar_visible(&mut self, v: bool) {
        if v != self.bar_visible {
            log::debug!("volume bar {}", if v { "shown" } else { "hidden" });
            self.bar_visible = v;
            self.dirty = true;
            if !v {
                self.bar_hovered = false;
            }
        }
    }

    /// Is the pointer (physical px, window-relative) over the volume bar's
    /// area: the bar plus a margin, so it appears before you reach it.
    pub fn in_bar_zone(&self, pos: (f64, f64), window_px: (u32, u32), has_note: bool) -> bool {
        let ppp = self.ctx.pixels_per_point() as f64;
        let (x, y) = (pos.0 / ppp, pos.1 / ppp);
        let (w, h) = (window_px.0 as f64 / ppp, window_px.1 as f64 / ppp);
        let (half_w, bar_h) = (BAR_W as f64 / 2.0 + 60.0, if has_note { BAR_H_NOTE } else { BAR_H } as f64);
        (x - w / 2.0).abs() <= half_w && y >= h - BAR_BOTTOM as f64 - bar_h - 40.0
    }

    pub fn set_perf_visible(&mut self, v: bool) {
        if v != self.perf_visible {
            self.perf_visible = v;
            self.dirty = true;
        }
    }

    /// Menu bar height in physical pixels (reserved above the picture).
    pub fn menu_bar_px(&self) -> u32 {
        (MENUBAR_H * self.ctx.pixels_per_point()).round() as u32
    }

    pub fn set_menubar_visible(&mut self, v: bool) {
        if v != self.menubar_visible {
            self.menubar_visible = v;
            self.dirty = true;
        }
    }

    pub fn set_banner_visible(&mut self, v: bool) {
        if v != self.banner_visible {
            self.banner_visible = v;
            self.dirty = true;
        }
    }

    /// Show or hide the left-edge menu for the pointer (physical px). `idle`:
    /// seconds since it moved. Returns true when it starts to show.
    pub fn update_side(&mut self, pos: Option<(f64, f64)>, window_px: (u32, u32), idle: f64, allowed: bool, now: f64) -> bool {
        let ppp = self.ctx.pixels_per_point();
        let p = pos.map(|p| egui::pos2(p.0 as f32 / ppp, p.1 as f32 / ppp));
        let size = egui::vec2(window_px.0 as f32 / ppp, window_px.1 as f32 / ppp);
        let was = self.side.want;
        // Pointing at the menu bar isn't asking for this one.
        let allowed = allowed && !(self.menubar_visible && p.is_some_and(|p| p.y < MENUBAR_H));
        // Typing in a menu's text box or dragging a slider keeps it.
        let busy = was && (self.ctx.egui_wants_keyboard_input() || self.ctx.egui_is_using_pointer());
        self.side.update(p, size, idle, allowed && (!self.menu_open || self.side.sub_open), busy, now);
        if was != self.side.want {
            self.dirty = true;
        }
        self.side.want && !was
    }

    pub fn set_keymap_open(&mut self, v: bool) {
        if v != self.keymap_open {
            self.keymap_open = v;
            self.keymap.learning = None;
            self.dirty = true;
        }
    }

    /// The pointer is on the key map (so the wheel scrolls it).
    pub fn on_keymap(&self) -> bool {
        self.keymap_open && self.keymap.hovered
    }

    pub fn side_visible(&self) -> bool {
        self.side.want || self.side.alpha > 0.0
    }

    pub fn bar_visible(&self) -> bool {
        self.bar_visible
    }

    pub fn menu_open(&self) -> bool {
        self.menu_open
    }

    /// Does the next presented frame need an egui pass?
    pub fn wants_frame(&self) -> bool {
        self.dirty || self.menu_open || self.bar_visible || self.perf_visible || self.menubar_visible || self.banner_visible || self.keymap_open || self.side_visible() || self.pending.is_some()
    }

    /// Run the UI (if needed) and return the actions picked this frame.
    pub fn run(&mut self, window: &Window, info: &MenuInfo) -> Vec<MenuAction> {
        if !(self.dirty || self.menu_open || self.bar_visible || self.perf_visible || self.menubar_visible || self.banner_visible || self.keymap_open || self.side_visible()) {
            return Vec::new();
        }
        self.dirty = false;
        let mut actions = Vec::new();
        let mut open = false;
        let mut hovered = false;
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
        let side = &mut self.side;
        let keymap = &mut self.keymap;
        let keymap_open = self.keymap_open;
        let mut perf_bottom = 0.0;
        let last_bottom = self.perf_bottom;
        let out = self.ctx.run_ui(raw, |ui| {
            let rect = ui.max_rect();
            let bg = ui.interact(rect, egui::Id::unique("video"), egui::Sense::click());
            if bg.double_clicked() {
                actions.push(MenuAction::ToggleFullscreen);
            }
            let mut menus = Menus { info, monitors: &monitors, current: current.as_deref(), actions: &mut actions };
            // Menu bar (windowed, when enabled): same groups as the left-edge menu.
            if info.menu_bar {
                let bar = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), MENUBAR_H));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
                child.painter().rect_filled(bar, 0.0, child.visuals().panel_fill);
                egui::MenuBar::new().ui(&mut child, |ui| {
                    ui.add_space(4.0);
                    ui.menu_button("Window", |ui| menus.window(ui));
                    menus.groups(ui);
                });
            }
            open = egui::Popup::is_any_open(ui.ctx());
            side.show(ui, |ui| {
                // Everyday window commands up top, then the same groups as
                // the menu bar.
                menus.window_modes(ui);
                ui.separator();
                menus.groups(ui);
                ui.separator();
                menus.quit(ui);
            });
            open |= side.sub_open;
            if let Some(perf) = &info.perf {
                // Make way for the left-edge menu when it reaches this high.
                let shift = if last_bottom + 10.0 > side.rect.top() { side.alpha * (side.rect.right() + 6.0).max(0.0) } else { 0.0 };
                perf_bottom = perf_panel(ui, perf, if info.menu_bar { MENUBAR_H } else { 0.0 }, shift);
            }
            if keymap_open {
                keymap.show_over(ui, &info.input, if info.menu_bar { MENUBAR_H } else { 0.0 }, &mut actions);
            }
            if let Some((text, progress)) = &info.banner {
                banner(ui, text, *progress, if info.menu_bar { MENUBAR_H } else { 0.0 });
            }

            if self.bar_visible {
                log::trace!("drawing volume bar ({:?})", info.volume);
                if let Some((vol, muted)) = info.volume {
                    hovered = volume_bar(ui, vol, muted, info.audio_note.as_deref(), &mut actions);
                }
            }
        });
        self.bar_hovered = hovered;
        self.perf_bottom = perf_bottom;
        if open != self.menu_open {
            log::debug!("menu {}", if open { "opened" } else { "closed" });
        }
        self.menu_open = open;
        self.state.handle_platform_output(window, out.platform_output);
        if log::log_enabled!(log::Level::Trace) {
            let clips: Vec<_> = out.shapes.iter().take(3).map(|c| c.clip_rect).collect();
            log::trace!("egui shapes: {} clips {:?} ppp {}", out.shapes.len(), clips, out.pixels_per_point);
        }
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        log::trace!("egui: {} primitives, screen {:?}", prims.len(), self.ctx.content_rect());
        // If the previous output was never painted (A/V sync mode can run the
        // UI twice between presents), keep its texture updates: dropping them
        // loses font-atlas glyphs and letters go missing.
        let mut textures = out.textures_delta;
        if let Some((_, mut old, _)) = self.pending.take() {
            old.append(textures);
            textures = old;
        }
        self.pending = Some((prims, textures, out.pixels_per_point));
        actions
    }

    /// Paint the pending egui output into the (cleared) UI target `view`.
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
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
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

// Volume bar geometry (points).
const BAR_W: f32 = 380.0;
const BAR_H: f32 = 44.0;
const BAR_H_NOTE: f32 = 66.0;
const BAR_BOTTOM: f32 = 28.0;

/// Bottom-centre volume bar, drawn into the root UI above the video.
/// Returns true while the pointer is on it.
fn volume_bar(ui: &mut egui::Ui, vol: f32, muted: bool, note: Option<&str>, actions: &mut Vec<MenuAction>) -> bool {
    let screen = ui.max_rect();
    let size = egui::vec2(BAR_W, if note.is_some() { BAR_H_NOTE } else { BAR_H });
    let rect = egui::Rect::from_center_size(
        egui::pos2(screen.center().x, screen.bottom() - BAR_BOTTOM - size.y / 2.0),
        size,
    );
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));
    egui::Frame::new()
        .fill(egui::Color32::from_black_alpha(190))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(&mut child, |ui| {
            ui.set_min_width(rect.width() - 28.0);
            ui.horizontal(|ui| {
                if speaker_icon(ui, vol, muted)
                    .on_hover_text(if muted { "Unmute (M)" } else { "Mute (M)" })
                    .clicked()
                {
                    actions.push(MenuAction::ToggleMute);
                }
                let mut v = vol;
                ui.spacing_mut().slider_width = 240.0;
                let r = ui.add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false));
                if r.changed() {
                    actions.push(MenuAction::SetVolume(v));
                }
                ui.label(
                    egui::RichText::new(if muted { "Muted".to_string() } else { format!("{:>3.0}%", vol * 100.0) }).monospace(),
                );
            });
            if let Some(n) = note {
                ui.label(egui::RichText::new(n).small().color(egui::Color32::from_rgb(240, 190, 90)));
            }
        });
    ui.rect_contains_pointer(rect) || ui.ctx().egui_is_using_pointer()
}

/// Clickable speaker glyph (egui's bundled fonts lack the emoji): a cone,
/// plus 0-2 sound waves by volume, or an X when muted.
fn speaker_icon(ui: &mut egui::Ui, vol: f32, muted: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, 22.0), egui::Sense::click());
    let p = ui.painter();
    let col = if resp.hovered() { egui::Color32::WHITE } else { egui::Color32::from_gray(210) };
    let c = rect.center();
    let (x0, y) = (c.x - 9.0, c.y);
    let cone = vec![
        egui::pos2(x0, y - 3.0),
        egui::pos2(x0 + 4.0, y - 3.0),
        egui::pos2(x0 + 9.0, y - 8.0),
        egui::pos2(x0 + 9.0, y + 8.0),
        egui::pos2(x0 + 4.0, y + 3.0),
        egui::pos2(x0, y + 3.0),
    ];
    p.add(egui::Shape::convex_polygon(cone, col, egui::Stroke::NONE));
    let stroke = egui::Stroke::new(1.8, col);
    if muted || vol == 0.0 {
        let (a, b) = (egui::pos2(c.x + 3.0, y - 4.0), egui::pos2(c.x + 10.0, y + 4.0));
        p.line_segment([a, b], stroke);
        p.line_segment([egui::pos2(a.x, b.y), egui::pos2(b.x, a.y)], stroke);
    } else {
        let waves = if vol < 0.5 { 1 } else { 2 };
        for i in 0..waves {
            let r = 5.0 + 4.5 * i as f32;
            let pts: Vec<egui::Pos2> = (0..=8)
                .map(|k| {
                    let t = -0.9 + 1.8 * k as f32 / 8.0;
                    egui::pos2(c.x + 1.0 + r * t.cos(), y + r * t.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, stroke));
        }
    }
    resp
}

/// The look shared by everything over the picture: see-through dark, rounded.
pub fn glass_style(s: &mut egui::Style) {
    s.spacing.button_padding = egui::vec2(8.0, 4.0);
    let v = &mut s.visuals;
    // Popups: as see-through as the panels, a bit darker over detail.
    v.window_fill = egui::Color32::from_black_alpha(215);
    v.window_stroke = egui::Stroke::NONE;
    v.menu_corner_radius = 10.0.into();
    v.popup_shadow = egui::Shadow::NONE;
    v.weak_text_color = Some(egui::Color32::from_gray(160));
    v.faint_bg_color = egui::Color32::from_white_alpha(7);
}

/// Widgets on a glass panel (not in a menu, whose buttons are bare).
fn glass_widgets(s: &mut egui::Style) {
    glass_style(s);
    let v = &mut s.visuals;
    v.extreme_bg_color = egui::Color32::from_white_alpha(12);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(28));
    v.widgets.noninteractive.fg_stroke.color = egui::Color32::from_gray(215);
    for (w, a) in [
        (&mut v.widgets.inactive, 20),
        (&mut v.widgets.hovered, 45),
        (&mut v.widgets.active, 65),
        (&mut v.widgets.open, 45),
    ] {
        w.weak_bg_fill = egui::Color32::from_white_alpha(a);
        w.bg_fill = egui::Color32::from_white_alpha(a + 25);
        w.bg_stroke = egui::Stroke::NONE;
        w.corner_radius = 6.0.into();
        w.expansion = 0.0;
    }
}

/// Pop-out windows: the same look on a solid background.
pub const WINDOW_BG: egui::Color32 = egui::Color32::from_rgb(14, 16, 19);

pub fn window_style(s: &mut egui::Style) {
    glass_widgets(s);
    s.visuals.panel_fill = WINDOW_BG;
    s.visuals.window_fill = egui::Color32::from_rgb(24, 27, 31);
}

// -------------------------------------------------------------- left-edge menu

/// Gap between the window's left edge and the menu (points).
const SIDE_LEFT: f32 = 28.0;
const SIDE_W: f32 = 176.0;
/// Pointer this close to the left edge brings it up, at any height...
const SIDE_TRIGGER: f32 = 130.0;
/// ...as does being this close to where it will be, and it stays that long.
const SIDE_KEEP: f32 = 60.0;

/// The menu at the left edge: comes up when the pointer comes near, like the
/// volume bar, with its submenus opening to the right.
struct SideMenu {
    want: bool,
    /// 0 hidden .. 1 shown.
    alpha: f32,
    /// Where it is (its last known size while hidden).
    rect: egui::Rect,
    sub_open: bool,
    /// Pointer on it or on one of its submenus.
    over: bool,
    away_since: Option<f64>,
    /// Closed by a click or Esc at this time: stays away until the pointer has
    /// left, or moves there again a second later.
    dismissed: Option<f64>,
    /// Last pointer position, and when the pointer left the window by the
    /// left edge (a quick flick can skip the trigger area).
    now: f64,
    last_pos: Option<egui::Pos2>,
    left_edge_at: Option<f64>,
}

impl Default for SideMenu {
    fn default() -> Self {
        Self {
            want: false,
            alpha: 0.0,
            rect: egui::Rect::from_min_size(egui::pos2(SIDE_LEFT, 0.0), egui::vec2(SIDE_W + 24.0, 300.0)),
            sub_open: false,
            over: false,
            away_since: None,
            dismissed: None,
            now: 0.0,
            last_pos: None,
            left_edge_at: None,
        }
    }
}

impl SideMenu {
    /// Where the pointer brings it up: the left edge at any height, and around
    /// where the menu will be.
    fn near(&self, p: egui::Pos2) -> bool {
        let mut area = self.rect.expand(SIDE_KEEP);
        area.min.x = 0.0;
        (0.0..=SIDE_TRIGGER).contains(&p.x) || area.contains(p)
    }

    fn update(&mut self, pos: Option<egui::Pos2>, size: egui::Vec2, idle: f64, allowed: bool, busy: bool, now: f64) {
        self.now = now;
        match (pos, self.last_pos) {
            (Some(_), _) => self.left_edge_at = None,
            // Left the window: by the left side?
            (None, Some(l)) if l.x < size.x * 0.2 => self.left_edge_at = Some(now),
            _ => {}
        }
        self.last_pos = pos;
        if !allowed {
            self.want = false;
            self.away_since = None;
            return;
        }
        let near = match pos {
            Some(p) => self.near(p),
            None => self.left_edge_at.is_some_and(|t| now - t < 1.5),
        };
        if let Some(t) = self.dismissed {
            let again = now - t > 1.0 && idle < now - t - 0.5;
            if near && !again {
                return;
            }
            self.dismissed = None;
        }
        let over = self.over && pos.is_some();
        // A pointer parked at the edge (but not on the menu) doesn't hold it.
        if busy || over || (near && idle < 5.0) {
            self.want |= near;
            self.away_since = None;
        } else if self.want {
            // Leaving takes a moment, so the gap to a submenu can be crossed.
            let since = *self.away_since.get_or_insert(now);
            if now - since > if self.sub_open { 0.9 } else { 0.5 } {
                self.want = false;
                self.away_since = None;
            }
        }
    }

    fn show(&mut self, ui: &egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
        let ctx = ui.ctx().clone();
        let id = egui::Id::unique("side-menu");
        self.alpha = ctx.animate_bool_with_time(id.with("alpha"), self.want, 0.15);
        self.sub_open = false;
        self.over = false;
        if self.alpha <= 0.0 {
            return;
        }
        if !self.want {
            // Fading out: its submenus go at once.
            egui::containers::menu::MenuState::from_id(&ctx, id, |s| s.open_item = None);
        }
        let screen = ui.max_rect();
        // Slides in a little from the edge.
        let x = screen.left() + SIDE_LEFT - 14.0 * (1.0 - self.alpha);
        let alpha = self.alpha;
        let mut open = true;
        let r = egui::Popup::new(id, ctx.clone(), egui::pos2(x, screen.center().y), ui.layer_id())
            .kind(egui::PopupKind::Menu)
            .layout(egui::Layout::top_down_justified(egui::Align::Min))
            .align(egui::RectAlign::RIGHT)
            .align_alternatives(&[])
            .gap(0.0)
            .open_bool(&mut open)
            .interactable(self.want)
            .frame(egui::Frame::NONE)
            .style(|s: &mut egui::Style| {
                egui::containers::menu::menu_style(s);
                glass_style(s);
                s.spacing.menu_margin = egui::Margin::same(12);
            })
            .show(|ui| {
                ui.multiply_opacity(alpha);
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha(190))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(SIDE_W);
                        ui.set_max_width(SIDE_W);
                        content(ui);
                    });
            });
        if let Some(r) = r {
            self.rect = r.response.rect;
        }
        self.sub_open = self.want && !egui::containers::menu::MenuState::is_deepest_open_sub_menu(&ctx, id);
        self.over = ctx
            .pointer_hover_pos()
            .and_then(|p| ctx.layer_id_at(p))
            .is_some_and(|l| matches!(l.order, egui::Order::Foreground | egui::Order::Tooltip));
        if !open {
            self.want = false;
            self.dismissed = Some(self.now);
        }
    }
}

// ------------------------------------------------------------ controllers panel

const MEASURE_TIP: &str = "A bit over a minute: turns the camera at 25 stick positions, then nudges it up, down and diagonally, and measures how fast the picture moves, so the mouse turns the camera exactly as far as it moved. First, in the game, stand still in an open place facing a detailed, distant view with nothing moving.";

fn response_label(c: f32) -> String {
    match c {
        c if (c - 1.0).abs() < 0.01 => "Linear".into(),
        c if (c - 2.0).abs() < 0.01 => "Squared (2.0)".into(),
        c => format!("Curved ({c})"),
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum KeymapTab {
    #[default]
    Keys,
    Settings,
}

/// Key map state: the action waiting for a key, and what came in.
#[derive(Default)]
pub struct KeymapState {
    pub learning: Option<&'static str>,
    /// A key or mouse button pressed in the window while learning.
    pub pressed: Option<u16>,
    /// Where the cancel button is (points), so clicking it isn't bound.
    pub cancel_rect: Option<egui::Rect>,
    /// Editing the names in the "In game" column.
    pub editing: bool,
    /// Keys and aim button before the last bulk change, and whose they were.
    undo: Option<(String, crate::keymap::Map, String)>,
    note: String,
    tab: KeymapTab,
    /// Drawn over the picture (not in its own window).
    over: bool,
    /// The pointer is on it.
    hovered: bool,
    /// Being dragged: where it is (points from the right and top edges).
    drag: Option<(f32, f32)>,
}

impl KeymapState {
    /// While waiting for a key: take the press. These are the focused window's
    /// own events, so nothing typed elsewhere is involved. `pointer`: physical px.
    pub fn learn(&mut self, ev: &WindowEvent, pointer: (f64, f64), ppp: f32) -> bool {
        use winit::event::{ElementState, MouseButton};
        use winit::platform::scancode::PhysicalKeyExtScancode;
        if self.learning.is_none() {
            return false;
        }
        let code = match ev {
            WindowEvent::Focused(false) => {
                self.learning = None;
                return false;
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                if event.state != ElementState::Pressed || event.repeat {
                    return true;
                }
                event.physical_key.to_scancode()
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                let at = egui::pos2(pointer.0 as f32 / ppp, pointer.1 as f32 / ppp);
                if self.cancel_rect.is_some_and(|r| r.contains(at)) {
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
            self.pressed = Some(c);
        }
        true
    }

    /// What the size depends on (the pop-out window refits when it changes).
    pub fn layout_key(&self) -> (bool, bool) {
        (self.editing, self.tab == KeymapTab::Settings)
    }

    /// Over the picture: a see-through panel, dragged by any bare part, that is only
    /// looked at while the mouse belongs to the game.
    fn show_over(&mut self, ui: &egui::Ui, inp: &InputInfo, top: f32, actions: &mut Vec<MenuAction>) {
        self.over = true;
        let ctx = ui.ctx().clone();
        let screen = ui.max_rect();
        let playing = inp.playing();
        let (mut right, mut down) = self.drag.or(inp.keymap_pos).unwrap_or((28.0, 28.0 + top));
        right = right.clamp(0.0, (screen.width() - 120.0).max(0.0));
        down = down.clamp(top, (screen.height() - 80.0).max(top));
        let solid = inp.keymap_opacity.clamp(0.0, 1.0);
        let r = egui::Area::new(egui::Id::unique("keymap-over"))
            .order(egui::Order::Middle)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(egui::pos2(screen.right() - right, screen.top() + down))
            .interactable(!playing)
            // Any bare part of it is the handle.
            .sense(egui::Sense::click_and_drag())
            .show(&ctx, |ui| {
                glass_widgets(ui.style_mut());
                // The text fades too, but stays readable.
                ui.multiply_opacity(0.6 + 0.4 * solid);
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha((solid * 255.0) as u8))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        let room = (screen.bottom() - 28.0 - ui.min_rect().top()).max(160.0);
                        egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, |ui| keymap_ui(ui, inp, self, actions));
                    });
            });
        self.hovered = !playing && ctx.pointer_hover_pos().is_some_and(|p| r.response.rect.contains(p));
        let (dragged, dropped) = (r.response.drag_delta(), r.response.drag_stopped());
        if r.response.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if dragged != egui::Vec2::ZERO {
            self.drag = Some((right - dragged.x, down + dragged.y));
        }
        if dropped {
            if let Some((x, y)) = self.drag.take() {
                let (x, y) = (x.round(), y.round());
                actions.push(MenuAction::SetPref("keymap_pos", format!("{x:.0},{y:.0}")));
                // Until the setting comes back with the next frame.
                self.drag = Some((x, y));
            }
        } else if self.drag == inp.keymap_pos {
            self.drag = None;
        }
    }
}

/// A slider that reports its value when let go (and on clicks and typing), so
/// dragging doesn't save the setting dozens of times.
fn setting_slider(ui: &mut egui::Ui, label: &str, tip: &str, value: f32, range: std::ops::RangeInclusive<f32>, log: bool, fmt: impl Fn(f64) -> String) -> Option<f32> {
    let id = ui.scope_id().with(label);
    let mut v = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(value);
    ui.label(label).on_hover_text(tip);
    let r = ui.add(egui::Slider::new(&mut v, range).logarithmic(log).custom_formatter(move |v, _| fmt(v))).on_hover_text(tip);
    ui.end_row();
    if r.dragged() {
        ui.data_mut(|d| d.insert_temp(id, v));
        return None;
    }
    ui.data_mut(|d| d.remove::<f32>(id));
    ((r.changed() || r.drag_stopped()) && (v - value).abs() > 1e-6).then_some(v)
}

/// Camera speed against stick tilt, as measured.
fn response_plot(ui: &mut egui::Ui, r: &crate::response::Response) {
    let (resp, p) = ui.allocate_painter(egui::vec2(190.0, 96.0), egui::Sense::hover());
    let b = resp.rect.shrink(4.0);
    p.rect_filled(resp.rect, 6.0, egui::Color32::from_white_alpha(8));
    let at = |s: f32, v: f32| egui::pos2(b.left() + s * b.width(), b.bottom() - v.clamp(0.0, 1.0) * b.height());
    for (vertical, col) in [(false, C_PICTURE), (true, C_AUDIO)] {
        let pts = (0..=60)
            .map(|i| {
                let s = i as f32 / 60.0;
                let g = r.forward(s);
                at(s, if vertical { r.y * g.powf(r.yp) } else { g })
            })
            .collect();
        p.add(egui::Shape::line(pts, egui::Stroke::new(1.6, col)));
    }
    resp.on_hover_text("Camera speed against stick tilt");
}

/// The Settings tab: this game's mouse, stick and controller settings.
fn control_settings_ui(ui: &mut egui::Ui, inp: &InputInfo, actions: &mut Vec<MenuAction>) {
    let mut set = |k: &'static str, v: String| actions.push(MenuAction::SetGame(k, v));
    ui.set_min_width(400.0);
    ui.label(egui::RichText::new("Mouse").strong());
    ui.horizontal(|ui| {
        for (m, label) in [("hybrid", "Stick, gyro to aim"), ("stick", "Right stick"), ("gyro", "Gyro")] {
            if ui.add(egui::Button::selectable(inp.mouse_mode == m, label)).clicked() {
                set("mouse_mode", m.into());
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label("Aim button");
        for b in ["ZL", "ZR", "L", "R"] {
            if ui.add(egui::Button::selectable(inp.aim_button == b, b)).clicked() {
                set("aim_button", b.into());
            }
        }
        ui.add_space(8.0);
        if ui.add(egui::Button::selectable(inp.mouse_invert_y, "Invert vertical")).clicked() {
            set("mouse_invert_y", (!inp.mouse_invert_y).to_string());
        }
    });
    ui.spacing_mut().slider_width = 170.0;
    egui::Grid::new("control-sliders").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
        if let Some(v) = setting_slider(ui, "Camera sensitivity", "How much full-tilt turning 1000 mouse counts buy", inp.mouse_stick_sens, 0.05..=1.5, true, |v| format!("{v:.2} s")) {
            set("mouse_stick_sens2", format!("{v:.3}"));
        }
        if let Some(v) = setting_slider(ui, "Gyro aim speed", "Degrees the controller turns per mouse count", inp.mouse_gyro_sens, 0.005..=0.2, true, |v| format!("{v:.3}°")) {
            set("mouse_gyro_sens", format!("{v:.4}"));
        }
        if let Some(v) = setting_slider(ui, "Catch-up", "How quickly owed turning is sent: lower is snappier, higher is smoother", inp.mouse_catchup_ms, 3.0..=40.0, false, |v| format!("{v:.0} ms")) {
            set("mouse_catchup_ms", format!("{v:.0}"));
        }
        if let Some(v) = setting_slider(ui, "Longest catch-up", "After a very fast flick, keep turning at full tilt for at most this long", inp.mouse_max_owed, 0.1..=1.5, false, |v| format!("{v:.2} s")) {
            set("mouse_max_owed", format!("{v:.2}"));
        }
        if inp.response.is_none() {
            if let Some(v) = setting_slider(ui, "Game dead zone", "The game's own stick dead zone", inp.mouse_deadzone, 0.0..=0.4, false, |v| format!("{:.0}%", v * 100.0)) {
                set("mouse_deadzone", format!("{v:.3}"));
            }
            if let Some(v) = setting_slider(ui, "Game response", "How the game turns the stick into camera speed (1 = straight, 2 = squared)", inp.mouse_curve, 0.5..=3.0, false, |v| format!("{v:.2}")) {
                set("mouse_game_curve", format!("{v:.2}"));
            }
        }
    });
    ui.add_space(6.0);
    ui.label(egui::RichText::new("Stick response").strong());
    ui.horizontal(|ui| {
        if let Some(r) = &inp.response {
            response_plot(ui, r);
        }
        ui.vertical(|ui| {
            if let Some(r) = &inp.response {
                ui.label(format!("Dead zone {:.0}%, full at {:.0}%", r.deadzone() * 100.0, r.full_at() * 100.0));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Horizontal").color(C_PICTURE).small());
                    ui.label(egui::RichText::new(format!("Vertical {:.0}%", r.y * 100.0)).color(C_AUDIO).small());
                });
                ui.horizontal(|ui| {
                    for (axial, label) in [(false, "Round"), (true, "Separate axes")] {
                        if ui.add(egui::Button::selectable(r.axial == axial, label)).clicked() {
                            let mut v = r.clone();
                            v.axial = axial;
                            set("stick_response", v.encode());
                        }
                    }
                });
            } else {
                ui.label(egui::RichText::new("Not measured: set by hand above").weak());
            }
        });
    });
    let mut other = Vec::new();
    ui.horizontal(|ui| {
        let label = if inp.response.is_some() { "Measure again" } else { "Measure" };
        if ui.button(label).on_hover_text(MEASURE_TIP).clicked() {
            other.push(MenuAction::MeasureStick);
        }
        if inp.response.is_some() && ui.button("Forget").on_hover_text("Back to setting it by hand").clicked() {
            other.push(MenuAction::ForgetStick);
        }
    });
    ui.add_space(6.0);
    ui.label(egui::RichText::new("Controller").strong());
    ui.horizontal(|ui| {
        for (k, on, label) in [
            ("gyro", inp.gyro, "Gyro"),
            ("gyro_invert_pitch", inp.invert_pitch, "Invert up/down"),
            ("gyro_invert_yaw", inp.invert_yaw, "Invert left/right"),
            ("swap_ab", inp.swap_ab, "Xbox layout"),
        ] {
            if ui.add(egui::Button::selectable(on, label)).clicked() {
                set(k, (!on).to_string());
            }
        }
    });
    egui::Grid::new("pad-sliders").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
        if let Some(v) = setting_slider(ui, "Gyro sensitivity", "The controller's own gyro", inp.gyro_gain, 0.25..=4.0, true, |v| format!("{v:.2}x")) {
            set("gyro_gain", format!("{v:.2}"));
        }
    });
    actions.extend(other);
}

/// Input > Keyboard & mouse > Key map…: every button, what it does in this
/// game (control list or the user's own names) and its keys, lit while held.
/// "+" adds a key (press it in this window); clicking a key removes it.
pub fn keymap_ui(ui: &mut egui::Ui, inp: &InputInfo, ks: &mut KeymapState, actions: &mut Vec<MenuAction>) {
    use crate::keymap;
    ui.style_mut().interaction.selectable_labels = false;
    let st = inp.stats.clone().unwrap_or_default();
    let k = &st.kbm;
    let label = |id: &str| keymap::ACTIONS.iter().find(|a| a.0 == id).map_or("", |a| a.1);
    let list = inp.control_lists.iter().find(|l| l.id == inp.controls);
    let mut map = inp.bindings.clone();
    let mut changed = false;
    let mut aim = None;
    if ks.undo.as_ref().is_some_and(|u| u.0 != inp.game) {
        ks.undo = None;
        ks.learning = None;
        ks.note.clear();
    }
    if let (Some(code), Some(id)) = (ks.pressed.take(), ks.learning) {
        ks.learning = None;
        let name = keymap::key_name(code);
        if keymap::reserved(code) {
            ks.note = format!("{name} is reserved for releasing the keyboard and mouse");
        } else {
            ks.note = match map.insert(code, id) {
                Some(old) if old != id => format!("{name} moved from {} to {}", label(old), label(id)),
                _ => format!("{name} is now {}", label(id)),
            };
            changed = true;
        }
    }
    ks.cancel_rect = None;

    let playing = ks.over && inp.playing();
    if playing {
        ks.learning = None;
        // Compact: only to look at.
        ui.spacing_mut().button_padding = egui::vec2(6.0, 1.0);
        ui.spacing_mut().interact_size.y = 17.0;
    }
    let state = if !inp.kbm {
        "Keyboard & mouse is off for this game"
    } else if k.captured && k.mouse == "gyro" {
        "Captured: mouse is the gyro"
    } else if k.captured {
        "Captured: mouse is the right stick"
    } else {
        "Not captured: click into LookinGlass or press Right Ctrl"
    };
    ui.horizontal(|ui| {
        if playing {
            ui.label(egui::RichText::new(&inp.game).strong().size(15.0));
            return;
        }
        egui::ComboBox::from_id_salt("game").selected_text(egui::RichText::new(&inp.game).strong()).show_ui(ui, |ui| {
            for g in &inp.games {
                if ui.selectable_label(*g == inp.game, g).clicked() && *g != inp.game {
                    actions.push(MenuAction::SelectGame(g.clone()));
                }
            }
        });
        for (t, label) in [(KeymapTab::Keys, "Keys"), (KeymapTab::Settings, "Settings")] {
            if ui.add(egui::Button::selectable(ks.tab == t, label)).clicked() {
                ks.tab = t;
                ks.learning = None;
            }
        }
        if ks.over {
            ui.add_space(16.0);
            if ui.button("Pop out").on_hover_text("Open it as its own window, e.g. on another display").clicked() {
                actions.push(MenuAction::PopOutKeyMap);
                actions.push(MenuAction::ShowKeyMap(false));
            }
            if ui.button("Close  K").clicked() {
                actions.push(MenuAction::ShowKeyMap(false));
            }
        }
    });
    ui.label(egui::RichText::new(state).weak());
    if inp.available && !k.rebind {
        ui.label(
            egui::RichText::new("Changes need the updated bridge service: run ./install.sh --service")
                .color(ui.visuals().warn_fg_color),
        );
    }
    if ks.tab == KeymapTab::Settings && !playing {
        ui.add_space(6.0);
        control_settings_ui(ui, inp, actions);
        ui.add_space(6.0);
        transparency_slider(ui, inp, ks.over, actions);
        return;
    }
    // This game's settings at a glance.
    let mode = match inp.mouse_mode.as_str() {
        "stick" => "mouse: stick".into(),
        "gyro" => "mouse: gyro".into(),
        _ => format!("mouse: stick, gyro with {}", inp.aim_button),
    };
    let glance = format!("{mode}  ·  camera {:.2} s  ·  gyro {:.3}°  ·  catch-up {:.0} ms", inp.mouse_stick_sens, inp.mouse_gyro_sens, inp.mouse_catchup_ms);
    ui.label(egui::RichText::new(glance).weak().small());
    if !playing {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("controls").selected_text(list.map_or("No control list", |l| l.title.as_str())).show_ui(ui, |ui| {
            for (id, title) in std::iter::once(("none", "No control list"))
                .chain(inp.control_lists.iter().map(|l| (l.id.as_str(), l.title.as_str())))
            {
                if ui.selectable_label(inp.controls == id, title).clicked() && inp.controls != id {
                    actions.push(MenuAction::SetGame("controls", id.into()));
                }
            }
        });
        if let Some(l) = list.filter(|l| !l.keys.is_empty()) {
            let aim_same = l.aim.as_ref().is_none_or(|a| *a == inp.aim_button);
            if ui
                .add_enabled(map != l.keys || !aim_same, egui::Button::new("Use suggested keys"))
                .on_hover_text("Replace this game's keys (and aim button) with the list's layout. Undo is at the bottom.")
                .clicked()
            {
                ks.undo = Some((inp.game.clone(), map.clone(), inp.aim_button.clone()));
                map = l.keys.clone();
                aim = l.aim.clone();
                ks.learning = None;
                ks.note = match &l.aim {
                    Some(a) => format!("Suggested keys set; the mouse aims while {a} is held"),
                    None => "Suggested keys set".into(),
                };
                changed = true;
            }
        }
        ui.toggle_value(&mut ks.editing, "Edit names");
    });
    }
    ui.add_space(6.0);
    let mut names = inp.names.clone();
    let mut names_changed = false;
    let lit = egui::Color32::from_rgb(74, 222, 128);
    egui::Grid::new("keymap").num_columns(3).spacing([18.0, if playing { 2.0 } else { 4.0 }]).striped(true).show(ui, |ui| {
        for h in ["Button", "In game", "Keys"] {
            ui.label(egui::RichText::new(h).weak().small());
        }
        ui.end_row();
        for (id, what) in keymap::ACTIONS {
            let keys: Vec<u16> = map.iter().filter(|(_, a)| *a == id).map(|(c, _)| *c).collect();
            if playing && keys.is_empty() {
                continue;
            }
            let held = keys.iter().any(|c| k.held.contains(c));
            let text = egui::RichText::new(*what).size(13.0);
            ui.label(if held { text.color(lit).strong() } else { text });
            let from_list = list.and_then(|l| l.names.get(id)).map_or("", String::as_str);
            if ks.editing && !playing {
                let mut t = names.get(id).cloned().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut t).hint_text(from_list).desired_width(180.0)).changed() {
                    names.insert(id, t);
                    names_changed = true;
                }
            } else {
                let t = names.get(id).map_or(from_list, String::as_str);
                let t = egui::RichText::new(t).size(13.0);
                ui.label(if held { t.color(lit) } else { t });
            }
            ui.horizontal(|ui| {
                for c in keys {
                    let text = egui::RichText::new(keymap::key_name(c)).monospace().size(12.0);
                    let mut b = egui::Button::new(if k.held.contains(&c) { text.color(egui::Color32::BLACK) } else { text });
                    if k.held.contains(&c) {
                        b = b.fill(lit);
                    }
                    if ui.add(b).on_hover_text("Click to remove").clicked() {
                        map.remove(&c);
                        ks.note = format!("{} removed from {what}", keymap::key_name(c));
                        changed = true;
                    }
                }
                if playing {
                    return;
                }
                if ks.learning == Some(*id) {
                    let r = ui.button(egui::RichText::new("Press a key or mouse button (cancel)").color(lit).size(12.0));
                    ks.cancel_rect = Some(r.rect);
                    if r.clicked() {
                        ks.learning = None;
                    }
                } else if ui.button(egui::RichText::new("+").size(12.0)).on_hover_text("Add a key").clicked() {
                    ks.learning = Some(*id);
                    ks.note.clear();
                }
            });
            ui.end_row();
        }
        for (what, key) in [("Right stick / gyro aim", "Mouse"), ("Release / capture", "Right Ctrl"), ("Leave to the desktop", "Super, Alt+Tab")] {
            ui.label(egui::RichText::new(what).size(13.0));
            ui.label("");
            ui.label(egui::RichText::new(key).monospace().size(12.0).weak());
            ui.end_row();
        }
    });
    if playing {
        return;
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(map != keymap::defaults(), egui::Button::new("Reset to defaults")).clicked() {
            ks.undo = Some((inp.game.clone(), map.clone(), inp.aim_button.clone()));
            map = keymap::defaults();
            ks.learning = None;
            ks.note = "Default keys restored".into();
            changed = true;
        }
        if ks.undo.is_some() && ui.button("Undo").clicked() {
            if let Some((_, m, a)) = ks.undo.take() {
                map = m;
                aim = Some(a);
                ks.note = "Keys put back".into();
                changed = true;
            }
        }
        // Always there, so a note doesn't change the window's height.
        ui.label(egui::RichText::new(if ks.note.is_empty() { " " } else { &ks.note }).weak().small());
    });
    transparency_slider(ui, inp, ks.over, actions);
    if changed {
        actions.push(MenuAction::SetGame("bindings", keymap::encode(&map)));
    }
    if let Some(a) = aim {
        actions.push(MenuAction::SetGame("aim_button", a));
    }
    if names_changed {
        actions.push(MenuAction::SetGame("names", crate::controls::encode_names(&names)));
    }
}

/// How see-through the key map over the picture is (saved for all games).
fn transparency_slider(ui: &mut egui::Ui, inp: &InputInfo, over: bool, actions: &mut Vec<MenuAction>) {
    if !over {
        return;
    }
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Transparency").weak());
        let mut t = (1.0 - inp.keymap_opacity) * 100.0;
        // Straight away: the panel shows what it does.
        if ui.add(egui::Slider::new(&mut t, 0.0..=90.0).custom_formatter(|v, _| format!("{v:.0}%"))).changed() {
            actions.push(MenuAction::SetPref("keymap_opacity", format!("{:.2}", 1.0 - t / 100.0)));
        }
    });
}

/// A submenu with a text box: clicks inside don't close it (egui menus close
/// on any click by default); its items close it themselves.
fn typing_submenu(ui: &mut egui::Ui, title: String, content: impl FnOnce(&mut egui::Ui)) {
    let cfg = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::SubMenuButton::new(title).config(cfg).ui(ui, content);
}

/// A small button with a painted up/down triangle (the bundled font has no
/// arrow glyphs).
fn arrow_button(ui: &mut egui::Ui, up: bool, enabled: bool) -> egui::Response {
    let r = ui.add_enabled(enabled, egui::Button::new("").min_size(egui::vec2(26.0, 22.0)));
    let c = r.rect.center();
    let (w, h) = (5.0, 4.0);
    let pts = if up {
        vec![egui::pos2(c.x - w, c.y + h), egui::pos2(c.x + w, c.y + h), egui::pos2(c.x, c.y - h)]
    } else {
        vec![egui::pos2(c.x - w, c.y - h), egui::pos2(c.x + w, c.y - h), egui::pos2(c.x, c.y + h)]
    };
    let color = ui.style().interact(&r).fg_stroke.color;
    let color = if enabled { color } else { color.gamma_multiply(0.45) };
    ui.painter().add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
    r
}

/// Input ▸ Controllers…: player slots like Steam's controller order, drawn in
/// its own window (panel.rs) so it can sit beside the game.
pub fn controllers_ui(ui: &mut egui::Ui, inp: &InputInfo, actions: &mut Vec<MenuAction>) {
    let st = inp.stats.clone().unwrap_or_default();
    ui.style_mut().interaction.selectable_labels = false;
    if !inp.available {
        ui.label(egui::RichText::new("The controller bridge isn't running. Install it once with ./install.sh --service").weak());
        return;
    }
    ui.horizontal(|ui| {
        if ui.add(egui::Button::selectable(st.enabled, "Send to console")).clicked() {
            actions.push(MenuAction::InputSend(!st.enabled));
        }
        ui.label(egui::RichText::new(inp.status()).weak());
    });
    ui.add_space(8.0);
    ui.label(egui::RichText::new("Player slots").strong());
    for slot in 1..=4u8 {
        let dev = st.devices.get(slot as usize - 1);
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(slot.to_string()).size(22.0).strong());
                    ui.add_space(8.0);
                    match dev {
                        Some(d) => {
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(&d.name).strong());
                                let mut line = d.connection.clone();
                                if let Some(b) = d.battery {
                                    line += &format!(" · battery {b}%{}", if d.charging { " (charging)" } else { "" });
                                }
                                ui.label(egui::RichText::new(line).weak().small());
                                let sending = match (st.enabled, st.state.as_str(), st.player) {
                                    (false, ..) => "Not sending".to_string(),
                                    (_, "connected", Some(p)) => format!("Sending · Player {p} on the Switch"),
                                    (_, "connected", None) => "Sending".to_string(),
                                    _ => "Waiting for the console".to_string(),
                                };
                                ui.label(egui::RichText::new(sending).small());
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Identify").on_hover_text("Rumble and flash this controller").clicked() {
                                    actions.push(MenuAction::InputIdentify);
                                }
                                // Reordering needs a second controller (INPUT.md phase 4).
                                let tip = "Reorder players (needs more than one controller)";
                                arrow_button(ui, false, false).on_disabled_hover_text(tip);
                                arrow_button(ui, true, false).on_disabled_hover_text(tip);
                            });
                        }
                        None if slot == 1 && st.outdated => {
                            ui.label(
                                egui::RichText::new("The bridge service is out of date: run ./install.sh --service")
                                    .color(ui.visuals().warn_fg_color),
                            );
                        }
                        None if slot == 1 => {
                            ui.label(egui::RichText::new("No controller found: connect a controller to this PC").weak());
                        }
                        None => {
                            ui.label(egui::RichText::new("Empty").weak());
                        }
                    }
                });
            });
        ui.add_space(2.0);
    }
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new("The Switch numbers players in the order controllers connect. More than one controller at a time comes later.")
            .weak()
            .small(),
    );
}

// ------------------------------------------------------------ perf overlay

/// Top-left panel: key numbers plus three rolling graphs.
// One colour per graph line; the words naming a line use the same colour.
const C_PICTURE: egui::Color32 = egui::Color32::from_rgb(74, 222, 128); // green
const C_AUDIO: egui::Color32 = egui::Color32::from_rgb(192, 132, 252); // purple
const C_APP: egui::Color32 = egui::Color32::from_rgb(96, 165, 250); // blue
const C_INTERVAL: egui::Color32 = egui::Color32::from_rgb(251, 191, 36); // amber
const C_ADAPTER: egui::Color32 = egui::Color32::from_rgb(249, 115, 22); // orange
const C_PRESS: egui::Color32 = egui::Color32::from_rgb(244, 114, 182); // pink
const C_TEXT: egui::Color32 = egui::Color32::from_gray(220);
const C_DIM: egui::Color32 = egui::Color32::from_gray(150);

/// A small label made of differently coloured pieces.
fn rich(ui: &mut egui::Ui, parts: &[(&str, egui::Color32)]) {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Small.resolve(ui.style());
    for (t, c) in parts {
        job.append(t, 0.0, egui::TextFormat { font_id: font.clone(), color: *c, ..Default::default() });
    }
    ui.label(job);
}

/// Row label colour: the colour of the graph line it describes, if any.
fn row_color(label: &str) -> egui::Color32 {
    match label {
        "Capture to screen" => C_PICTURE,
        "LookinGlass share" => C_APP,
        "Frame pacing" => C_INTERVAL,
        "Audio" => C_AUDIO,
        "In the adapter" => C_ADAPTER,
        "Press to adapter" => C_PRESS,
        _ => egui::Color32::from_gray(170),
    }
}

fn panel_frame() -> egui::Frame {
    egui::Frame::new().fill(egui::Color32::from_black_alpha(200)).corner_radius(10.0).inner_margin(egui::Margin::same(12))
}

/// Top-centre message over the picture.
fn banner(ui: &mut egui::Ui, text: &str, progress: Option<f32>, top: f32) {
    let screen = ui.max_rect();
    let w = 520.0f32.min(screen.width() - 28.0);
    let rect = egui::Rect::from_min_size(egui::pos2(screen.center().x - w / 2.0, screen.top() + top + 14.0), egui::vec2(w, 100.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));
    child.style_mut().interaction.selectable_labels = false;
    panel_frame().show(&mut child, |ui| {
        ui.label(egui::RichText::new(text).color(egui::Color32::WHITE));
        if let Some(p) = progress {
            ui.add_space(4.0);
            ui.add(egui::ProgressBar::new(p).show_percentage());
        }
    });
}

/// Top-left: the performance panel and/or the controller panel, each at its
/// own level (Settings ▸ Performance overlay / Controller overlay).
fn perf_panel(ui: &mut egui::Ui, d: &PerfData, top: f32, left: f32) -> f32 {
    let screen = ui.max_rect();
    let rect = egui::Rect::from_min_max(screen.min + egui::vec2(14.0 + left, 14.0 + top), screen.max - egui::vec2(14.0, 14.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    // Plain text: selectable labels would swallow clicks meant for the picture.
    child.style_mut().interaction.selectable_labels = false;
    if d.level != OverlayLevel::Off {
        panel_frame().show(&mut child, |ui| performance_section(ui, d));
        child.add_space(8.0);
    }
    if let Some(c) = d.controller.as_ref().filter(|_| d.controller_level != OverlayLevel::Off) {
        panel_frame().show(&mut child, |ui| controller_section(ui, c, d.controller_level));
    }
    child.min_rect().bottom()
}

/// "a · b · c" in one line, each piece in its own colour.
fn compact_line(ui: &mut egui::Ui, parts: &[(String, egui::Color32)]) {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::monospace(11.0);
    for (i, (t, c)) in parts.iter().enumerate() {
        if i > 0 {
            job.append("  ·  ", 0.0, egui::TextFormat { font_id: font.clone(), color: C_DIM, ..Default::default() });
        }
        job.append(t, 0.0, egui::TextFormat { font_id: font.clone(), color: *c, ..Default::default() });
    }
    ui.label(job);
}

fn performance_section(ui: &mut egui::Ui, d: &PerfData) {
    if d.level == OverlayLevel::Compact {
        let mut parts = vec![(format!("{} fps", d.fps), C_TEXT), (format!("video {:.1} ms", p50(&d.latency)), C_PICTURE)];
        if let Some(off) = d.sync_ms {
            parts.push((format!("audio {off:+.0} ms"), C_AUDIO));
        }
        compact_line(ui, &parts);
        return;
    }
    ui.set_width(316.0);
    ui.label(egui::RichText::new("Performance").strong());
    ui.add_space(4.0);
    if d.level.rows() {
        egui::Grid::new("perf-rows").num_columns(2).spacing([12.0, 2.0]).show(ui, |ui| {
            for (k, v) in &d.rows {
                ui.label(egui::RichText::new(k).small().color(row_color(k)));
                ui.label(egui::RichText::new(v).monospace().size(10.5));
                ui.end_row();
            }
        });
    }
    if d.level.graphs() {
        if d.level.rows() {
            ui.add_space(6.0);
        }
        latency_graph(ui, d);
        ui.add_space(4.0);
        let n = d.nominal.max(1.0);
        rich(ui, &[("Frame interval on screen", C_INTERVAL), (" (ms)", C_TEXT)]);
        graph(ui, &[(&d.interval, C_INTERVAL)], n - 8.0, n + 8.0, Some(n));
    }
}

fn p50(v: &[f32]) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[s.len() / 2]
}

fn p99(v: &[f32]) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f32 * 0.99).round() as usize]
}

/// Switch 2 controller bridge: report rate and where input waits.
fn controller_section(ui: &mut egui::Ui, c: &crate::controller::ControllerStats, level: OverlayLevel) {
    let (a50, w50) = (p50(&c.adapter), p50(&c.wait));
    if level == OverlayLevel::Compact {
        let mut parts = vec![(
            if c.connected { format!("controller {}/s", c.rate) } else { "controller not connected".to_string() },
            C_TEXT,
        )];
        if c.connected && a50.is_finite() && w50.is_finite() {
            parts.push((format!("press {w50:.0} ms", ), C_PRESS));
            parts.push((format!("adapter {a50:.0} ms"), C_ADAPTER));
        }
        compact_line(ui, &parts);
        return;
    }
    ui.set_width(316.0);
    ui.label(egui::RichText::new("Controller to console").strong());
    ui.add_space(2.0);
    let rows = [
        (
            "Link",
            if c.connected {
                format!("{:.2} ms slots · {} reports/s", c.link_ms, c.rate)
            } else {
                "not connected".to_string()
            },
        ),
        (
            "Console",
            match (c.state.as_str(), c.player) {
                ("", _) => "prototype script".to_string(),
                (st, Some(p)) => format!("Player {p} · {st}"),
                (st, None) => st.to_string(),
            },
        ),
        (
            "Packets",
            match c.mode.as_str() {
                "single" => "one per report".to_string(),
                _ => "split in 3 by the kernel (--split)".to_string(),
            },
        ),
        ("DualSense", c.input.clone()),
        ("Press to adapter", format!("p50 {w50:.1} · p99 {:.1} ms", p99(&c.wait))),
        ("In the adapter", format!("p50 {a50:.1} · p99 {:.1} ms", p99(&c.adapter))),
        (
            "Press to air (est.)",
            if a50.is_finite() && w50.is_finite() { format!("~{:.0} ms", a50 + w50) } else { "-".to_string() },
        ),
    ];
    if level.rows() {
        egui::Grid::new("perf-controller").num_columns(2).spacing([12.0, 2.0]).show(ui, |ui| {
            for (k, v) in rows {
                ui.label(egui::RichText::new(k).small().color(row_color(k)));
                ui.label(egui::RichText::new(v).monospace().size(10.5));
                ui.end_row();
            }
        });
    }
    if !level.graphs() {
        return;
    }
    ui.add_space(4.0);
    let top = |v: &[f32]| (v.iter().copied().fold(0.0f32, f32::max) * 1.25).clamp(10.0, 100.0);
    rich(ui, &[("Time in the adapter", C_ADAPTER), (", per packet (ms; line = link slot)", C_TEXT)]);
    graph(ui, &[(&c.adapter, C_ADAPTER)], 0.0, top(&c.adapter), Some(c.link_ms));
    ui.add_space(4.0);
    rich(ui, &[("Button press to adapter", C_PRESS), (", per press (ms)", C_TEXT)]);
    graph(ui, &[(&c.wait, C_PRESS)], 0.0, top(&c.wait), None);
}

/// One rolling line graph with an optional reference line and min/max labels.
fn graph(ui: &mut egui::Ui, series: &[(&Vec<f32>, egui::Color32)], y0: f32, y1: f32, reference: Option<f32>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(316.0, 64.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, egui::Color32::from_white_alpha(10));
    let span = (y1 - y0).max(0.001);
    let y_of = |v: f32| rect.bottom() - ((v - y0) / span).clamp(0.0, 1.0) * rect.height();
    if let Some(r) = reference {
        let y = y_of(r);
        p.line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)], egui::Stroke::new(1.0, egui::Color32::from_white_alpha(60)));
    }
    let max_len = series.iter().map(|(s, _)| s.len()).max().unwrap_or(0).max(2);
    for (s, color) in series {
        if s.len() < 2 {
            continue;
        }
        let dx = rect.width() / (max_len - 1) as f32;
        let off = max_len - s.len();
        let pts: Vec<egui::Pos2> =
            s.iter().enumerate().map(|(i, v)| egui::pos2(rect.left() + (i + off) as f32 * dx, y_of(*v))).collect();
        p.add(egui::Shape::line(pts, egui::Stroke::new(1.4, *color)));
    }
    let font = egui::FontId::monospace(9.0);
    let dim = egui::Color32::from_gray(150);
    p.text(rect.left_top() + egui::vec2(3.0, 2.0), egui::Align2::LEFT_TOP, format!("{y1:.1}"), font.clone(), dim);
    p.text(rect.left_bottom() + egui::vec2(3.0, -2.0), egui::Align2::LEFT_BOTTOM, format!("{y0:.1}"), font, dim);
}

/// Menu-bar height in points.
pub const MENUBAR_H: f32 = 24.0;

/// The menu groups, shared by the left-edge menu and the menu bar.
struct Menus<'a> {
    info: &'a MenuInfo,
    monitors: &'a [(usize, winit::monitor::MonitorHandle)],
    current: Option<&'a str>,
    actions: &'a mut Vec<MenuAction>,
}

impl Menus<'_> {
    fn act(&mut self, ui: &mut egui::Ui, a: MenuAction) {
        self.actions.push(a);
        ui.close();
    }

    /// Fullscreen ▸ / Windowed ▸ / Center window.
    fn window_modes(&mut self, ui: &mut egui::Ui) {
        let info = self.info;
        // "Fullscreen ▸": click = current display, hover = list.
        let fs = ui.menu_button("Fullscreen", |ui| {
            for (n, (i, m)) in self.monitors.iter().enumerate() {
                let name = m.name().unwrap_or_else(|| format!("Display {}", n + 1));
                let s = m.size();
                let hz = m.refresh_rate_millihertz().map(|r| format!(" @ {:.0} Hz", r as f64 / 1000.0));
                let here = self.current == Some(name.as_str());
                let label = format!("{name}  {}×{}{}", s.width, s.height, hz.unwrap_or_default());
                if ui.add(egui::Button::selectable(here && info.fullscreen, label)).clicked() {
                    self.actions.push(MenuAction::FullscreenOn(*i));
                    ui.close();
                }
            }
        });
        if fs.response.clicked() {
            self.act(ui, MenuAction::FullscreenCurrent);
        }
        // "Windowed ▸": click = previous window size, hover = content sizes.
        let win = ui.menu_button("Windowed", |ui| {
            for &(h, name) in PRESETS {
                let w = content_width(h, info.source);
                let is_src = info.source == Some((w, h));
                let is_now = !info.fullscreen && info.window_inner == (w, h);
                let label = format!("{name}  {w}×{h}{}", if is_src { "  (source, 1:1)" } else { "" });
                if ui.add(egui::Button::selectable(is_now, label)).clicked() {
                    self.actions.push(MenuAction::WindowedContent(w, h));
                    ui.close();
                }
            }
            if let Some((w, h)) = info.source {
                if !PRESETS.iter().any(|&(ph, _)| ph == h && content_width(ph, info.source) == w) {
                    ui.separator();
                    if ui.button(format!("Source size  {w}×{h}  (1:1)")).clicked() {
                        self.actions.push(MenuAction::WindowedContent(w, h));
                        ui.close();
                    }
                }
            }
        });
        if win.response.clicked() {
            self.act(ui, MenuAction::WindowedRestore);
        }
        if ui
            .add_enabled(!info.fullscreen, egui::Button::new("Center window      C"))
            .on_hover_text("Centre the picture on this display")
            .clicked()
        {
            self.act(ui, MenuAction::CenterWindow);
        }
    }

    /// The menu groups shared by the menu bar and the left-edge menu.
    fn groups(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Picture", |ui| self.picture(ui));
        ui.menu_button("Sound", |ui| self.sound(ui));
        ui.menu_button("Source", |ui| self.source(ui));
        ui.menu_button("Input", |ui| self.input(ui));
        ui.menu_button(self.record_title(), |ui| self.record(ui));
        ui.menu_button("Settings", |ui| self.settings(ui));
    }

    /// Input: send a controller to the console through the lookinglass-pad service.
    fn input(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(300.0);
        let inp = &self.info.input;
        if !inp.available {
            ui.label(egui::RichText::new("Controller bridge isn't running").strong());
            ui.label(
                egui::RichText::new("Sends a PC controller to the Switch 2 as a Pro Controller. Install it once with:")
                    .weak()
                    .small(),
            );
            ui.label(egui::RichText::new("./install.sh --service").monospace());
            ui.label(egui::RichText::new("See INPUT.md in the LookinGlass folder.").weak().small());
            return;
        }
        let st = inp.stats.clone().unwrap_or_default();
        let on = st.enabled;
        if ui
            .add(egui::Button::selectable(on, "Send to console      Ctrl+I"))
            .on_hover_text("Send the controller to the Switch 2 as a Pro Controller 2 over this PC's Bluetooth")
            .clicked()
        {
            self.act(ui, MenuAction::InputSend(!on));
        }
        ui.label(egui::RichText::new(inp.status()).weak().small());
        ui.separator();
        self.game_menu(ui);
        if ui.button("Controllers…").clicked() {
            self.act(ui, MenuAction::ShowControllers(true));
        }
        self.kbm_menu(ui, &st);
        ui.menu_button("Console", |ui| {
            ui.set_min_width(280.0);
            let connected = st.state == "connected" || st.state == "connecting";
            if ui
                .add_enabled(on && st.bonded && !connected, egui::Button::new("Connect / wake now      Enter"))
                .on_hover_text("Same as pressing a controller button: the Switch connects, and wakes if asleep")
                .clicked()
            {
                self.act(ui, MenuAction::InputWake);
            }
            ui.menu_button("Pair new console…", |ui| {
                ui.set_min_width(300.0);
                ui.label(
                    egui::RichText::new(
                        "Forgets the paired console, then waits for a new pairing. On the Switch 2 open Controllers, then Pair New Controllers.",
                    )
                    .small(),
                );
                if ui.button("Pair a console").clicked() {
                    self.act(ui, MenuAction::InputPair);
                }
            });
            ui.add_enabled_ui(st.bonded, |ui| {
                ui.menu_button("Forget console…", |ui| {
                    ui.set_min_width(260.0);
                    ui.label(egui::RichText::new("The console will need to pair again.").small());
                    if ui.button("Forget").clicked() {
                        self.act(ui, MenuAction::InputForget);
                    }
                });
            });
            ui.separator();
            ui.label(
                egui::RichText::new(match &st.console {
                    Some(c) => format!("Paired with {c}"),
                    None => "Not paired".to_string(),
                })
                .weak()
                .small(),
            );
        });
        ui.menu_button("Motion", |ui| {
            ui.set_min_width(240.0);
            if ui.add(egui::Button::selectable(inp.gyro, "Gyro")).on_hover_text("Send the controller's motion sensors").clicked() {
                self.act(ui, MenuAction::SetGame("gyro", (!inp.gyro).to_string()));
            }
            ui.add_enabled_ui(inp.gyro, |ui| {
                if ui.add(egui::Button::selectable(inp.invert_pitch, "Invert vertical")).clicked() {
                    self.act(ui, MenuAction::SetGame("gyro_invert_pitch", (!inp.invert_pitch).to_string()));
                }
                if ui.add(egui::Button::selectable(inp.invert_yaw, "Invert horizontal")).clicked() {
                    self.act(ui, MenuAction::SetGame("gyro_invert_yaw", (!inp.invert_yaw).to_string()));
                }
                ui.menu_button(format!("Sensitivity: {:.2}×", inp.gyro_gain), |ui| {
                    for g in [0.5f32, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0] {
                        let label = if g == 1.0 { "1× (real controller)".to_string() } else { format!("{g}×") };
                        if ui.add(egui::Button::selectable((inp.gyro_gain - g).abs() < 0.01, label)).clicked() {
                            self.act(ui, MenuAction::SetGame("gyro_gain", g.to_string()));
                        }
                    }
                });
                if ui.button("Recenter").on_hover_text("The controller's current direction becomes forward").clicked() {
                    self.act(ui, MenuAction::InputRecenter);
                }
            });
        });
        ui.menu_button("Buttons", |ui| {
            ui.set_min_width(300.0);
            if ui.add(egui::Button::selectable(!inp.swap_ab, "Nintendo positions (A right, B bottom)")).clicked() {
                self.act(ui, MenuAction::SetGame("swap_ab", "false".into()));
            }
            if ui.add(egui::Button::selectable(inp.swap_ab, "Xbox-style (A bottom, B right)")).clicked() {
                self.act(ui, MenuAction::SetGame("swap_ab", "true".into()));
            }
        });
        ui.separator();
        ui.label(egui::RichText::new(format!("Controller settings saved for game \"{}\"", inp.game)).weak().small());
    }

    /// Input ▸ Game: game profiles (controller settings per game).
    fn game_menu(&mut self, ui: &mut egui::Ui) {
        let inp = &self.info.input;
        typing_submenu(ui, format!("Game: {}", inp.game), |ui| {
            ui.set_min_width(280.0);
            ui.label(
                egui::RichText::new("Keyboard & mouse, motion and button settings follow the game").weak().small(),
            );
            for g in &inp.games {
                if ui.add(egui::Button::selectable(*g == inp.game, g)).clicked() && *g != inp.game {
                    self.act(ui, MenuAction::SelectGame(g.clone()));
                }
            }
            ui.separator();
            let id = egui::Id::unique("new-game-name");
            let mut name: String = ui.data_mut(|d| d.get_temp::<String>(id).unwrap_or_default());
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text("New game (e.g. Zelda)").desired_width(170.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Add").clicked() || enter) && !name.trim().is_empty() {
                    self.actions.push(MenuAction::AddGame(name.clone()));
                    name.clear();
                    ui.close();
                }
            });
            ui.data_mut(|d| d.insert_temp(id, name));
            ui.label(egui::RichText::new("A new game starts from the current game's settings").weak().small());
            if inp.game != "Default" && ui.button(format!("Remove \"{}\"", inp.game)).clicked() {
                self.act(ui, MenuAction::RemoveGame);
            }
        });
    }

    /// Input ▸ Keyboard & mouse.
    fn kbm_menu(&mut self, ui: &mut egui::Ui, st: &crate::controller::ControllerStats) {
        let inp = &self.info.input;
        ui.menu_button("Keyboard & mouse", |ui| {
            ui.set_min_width(320.0);
            if !st.kbm.supported {
                ui.label(egui::RichText::new("Needs the updated bridge service: run ./install.sh --service").weak());
                return;
            }
            if ui
                .add(egui::Button::selectable(inp.kbm, "Use keyboard and mouse"))
                .on_hover_text("Send this PC's keyboard and mouse as the controller (alongside the controller itself)")
                .clicked()
            {
                self.act(ui, MenuAction::SetGame("kbm", (!inp.kbm).to_string()));
            }
            let status = if !inp.kbm {
                format!("{} keyboard(s), {} mouse/mice found", st.kbm.keyboards, st.kbm.mice)
            } else if st.kbm.captured {
                format!("Captured · mouse is the {} · Right Ctrl releases", if st.kbm.mouse == "gyro" { "gyro" } else { "right stick" })
            } else if st.kbm.released {
                "Released to the desktop · Right Ctrl takes them back".to_string()
            } else {
                "Captured while sending to a connected console".to_string()
            };
            ui.label(egui::RichText::new(status).weak().small());
            if st.kbm.captured && ui.button("Release to the desktop").clicked() {
                self.act(ui, MenuAction::KbmRelease(true));
            }
            if st.kbm.released && ui.button("Capture again").clicked() {
                self.act(ui, MenuAction::KbmRelease(false));
            }
            ui.separator();
            ui.label(egui::RichText::new("Mouse").weak());
            for (m, label, tip) in [
                ("hybrid", "Stick, gyro while aiming", "Right stick normally; gyro while the aim button is held (how most Switch games aim)"),
                ("stick", "Right stick", "Camera / aim through the right stick"),
                ("gyro", "Gyro", "The mouse turns the controller, 1:1, for games that aim with motion"),
            ] {
                if ui.add(egui::Button::selectable(inp.mouse_mode == m, label)).on_hover_text(tip).clicked() {
                    self.act(ui, MenuAction::SetGame("mouse_mode", m.into()));
                }
            }
            ui.menu_button(format!("Aim button: {}", inp.aim_button), |ui| {
                for b in ["ZL", "ZR", "L", "R"] {
                    if ui.add(egui::Button::selectable(inp.aim_button == b, b)).clicked() {
                        self.act(ui, MenuAction::SetGame("aim_button", b.into()));
                    }
                }
            });
            ui.label(egui::RichText::new("Right stick (camera) from the mouse").weak().small());
            ui.menu_button(format!("Mouse sensitivity: {:.2} s per 1000 counts", inp.mouse_stick_sens), |ui| {
                ui.label(
                    egui::RichText::new("How much full-tilt turning 1000 mouse counts buy. The camera turns the whole distance even after fast flicks.")
                        .weak()
                        .small(),
                );
                for v in [0.1f32, 0.15, 0.25, 0.35, 0.5, 0.75, 1.0] {
                    if ui.add(egui::Button::selectable((inp.mouse_stick_sens - v).abs() < 0.001, format!("{v} s"))).clicked() {
                        self.act(ui, MenuAction::SetGame("mouse_stick_sens2", v.to_string()));
                    }
                }
            });
            // Always clickable: if it can't start, it says why over the picture.
            let label = if inp.response.is_some() { "Measure stick response again" } else { "Measure stick response" };
            if ui.button(label).on_hover_text(MEASURE_TIP).clicked() {
                self.act(ui, MenuAction::MeasureStick);
            }
            if let Some(r) = &inp.response {
                let t = format!("Game response: measured (dead zone {:.0}%, full at {:.0}%)", r.deadzone() * 100.0, r.full_at() * 100.0);
                ui.menu_button(t, |ui| {
                    ui.label(egui::RichText::new(format!("Vertical: {:.0}% of horizontal at full tilt, {:.0}% at half speed", r.y * 100.0, r.y * 0.5f32.powf(r.yp - 1.0) * 100.0)).weak().small());
                    for (axial, label, tip) in [
                        (true, "Stick axes: separate", "The game handles horizontal and vertical by themselves. Try the other one if diagonal aiming pulls towards straight lines or curves away from them."),
                        (false, "Stick axes: round", "The game goes by how far the stick is from the centre. Try the other one if diagonal aiming pulls towards straight lines or curves away from them."),
                    ] {
                        if ui.add(egui::Button::selectable(r.axial == axial, label)).on_hover_text(tip).clicked() {
                            let mut v = r.clone();
                            v.axial = axial;
                            self.act(ui, MenuAction::SetGame("stick_response", v.encode()));
                        }
                    }
                    if ui.button("Forget it (set by hand)").clicked() {
                        self.act(ui, MenuAction::ForgetStick);
                    }
                });
            } else {
                ui.menu_button(format!("Game deadzone: {:.0}%", inp.mouse_deadzone * 100.0), |ui| {
                    ui.label(
                        egui::RichText::new("The game's own stick deadzone. Raise until the smallest mouse movement turns the camera; lower if small movements jump.")
                            .weak()
                            .small(),
                    );
                    for v in [0.0f32, 0.05, 0.08, 0.1, 0.12, 0.15, 0.18, 0.2, 0.25, 0.3] {
                        if ui.add(egui::Button::selectable((inp.mouse_deadzone - v).abs() < 0.001, format!("{:.0}%", v * 100.0))).clicked() {
                            self.act(ui, MenuAction::SetGame("mouse_deadzone", v.to_string()));
                        }
                    }
                });
                ui.menu_button(format!("Game response: {}", response_label(inp.mouse_curve)), |ui| {
                    ui.label(
                        egui::RichText::new("How the game turns the stick into camera speed. Raise if slow mouse movement turns too fast compared with fast movement.")
                            .weak()
                            .small(),
                    );
                    for v in [1.0f32, 1.3, 1.6, 2.0, 2.5, 3.0] {
                        if ui.add(egui::Button::selectable((inp.mouse_curve - v).abs() < 0.01, response_label(v))).clicked() {
                            self.act(ui, MenuAction::SetGame("mouse_game_curve", v.to_string()));
                        }
                    }
                });
            }
            ui.menu_button(format!("Catch-up: {:.0} ms", inp.mouse_catchup_ms), |ui| {
                ui.label(egui::RichText::new("How quickly owed turning is sent: lower is snappier, higher is smoother").weak().small());
                for v in [5.0f32, 8.0, 12.0, 20.0, 30.0] {
                    if ui.add(egui::Button::selectable((inp.mouse_catchup_ms - v).abs() < 0.1, format!("{v:.0} ms"))).clicked() {
                        self.act(ui, MenuAction::SetGame("mouse_catchup_ms", v.to_string()));
                    }
                }
            });
            ui.menu_button(format!("Longest catch-up: {:.2} s", inp.mouse_max_owed), |ui| {
                ui.label(egui::RichText::new("After a very fast flick, keep turning at full tilt for at most this long").weak().small());
                for v in [0.15f32, 0.25, 0.5, 0.75, 1.0] {
                    if ui.add(egui::Button::selectable((inp.mouse_max_owed - v).abs() < 0.001, format!("{v} s"))).clicked() {
                        self.act(ui, MenuAction::SetGame("mouse_max_owed", v.to_string()));
                    }
                }
            });
            ui.menu_button(format!("Gyro speed: {:.3}°/count", inp.mouse_gyro_sens), |ui| {
                for v in [0.01f32, 0.02, 0.03, 0.05, 0.075, 0.1, 0.15] {
                    if ui.add(egui::Button::selectable((inp.mouse_gyro_sens - v).abs() < 0.0001, format!("{v}°"))).clicked() {
                        self.act(ui, MenuAction::SetGame("mouse_gyro_sens", v.to_string()));
                    }
                }
            });
            if ui.add(egui::Button::selectable(inp.mouse_invert_y, "Invert mouse vertical")).clicked() {
                self.act(ui, MenuAction::SetGame("mouse_invert_y", (!inp.mouse_invert_y).to_string()));
            }
            ui.separator();
            if ui
                .add(egui::Button::selectable(inp.keymap_open, "Key map over the picture      K"))
                .on_hover_text("Every action and its keys, lit while held, and this game's settings")
                .clicked()
            {
                self.act(ui, MenuAction::ShowKeyMap(!inp.keymap_open));
            }
            if ui.button("Key map in its own window…").clicked() {
                self.act(ui, MenuAction::PopOutKeyMap);
            }
        });
    }

    /// Note under settings that are stored per input profile.
    fn per_profile(&self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new(format!("Saved for input profile \"{}\"", self.info.profile)).weak().small());
    }

    /// Scaling and HDR: how the picture is drawn.
    fn picture(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(300.0);
        ui.label(egui::RichText::new("Scaling").weak());
        use crate::render::Upscaler::*;
        for (u, label, tip) in [
            (Smooth, "Smooth (bilinear)", "Soft, no sharpening."),
            (Fsr, "Sharp: FSR 1", "AMD FidelityFX Super Resolution 1: edge-aware upscaling plus sharpening. Used when the picture is enlarged (e.g. 1440p on a 4K display); ~0.2 ms."),
            (Pixel, "Pixel (nearest neighbour)", "Crisp square pixels for retro / pixel-art sources."),
        ] {
            if ui.add(egui::Button::selectable(self.info.upscaler == u, label)).on_hover_text(tip).clicked() {
                self.act(ui, MenuAction::SetUpscaler(u));
            }
        }
        ui.separator();
        let cur = if self.info.upscaler == Shader { self.info.shader_preset.clone() } else { None };
        let title = match &cur {
            Some(p) => format!("Shader: {}", p.rsplit('/').next().unwrap_or(p).trim_end_matches(".slangp")),
            None => "Shader preset".to_string(),
        };
        ui.menu_button(title, |ui| {
            ui.set_min_width(360.0);
            if self.info.shader_index.is_empty() {
                ui.label(egui::RichText::new("No shaders installed. Run: ./install.sh --with-shaders").weak());
                return;
            }
            ui.label(egui::RichText::new("Upscalers").weak());
            for (label, rel) in CURATED_UPSCALE {
                if ui.add(egui::Button::selectable(cur.as_deref() == Some(rel), *label)).clicked() {
                    self.act(ui, MenuAction::SetShader(rel.to_string()));
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("Retro looks").weak());
            for (label, rel) in CURATED_RETRO {
                if ui.add(egui::Button::selectable(cur.as_deref() == Some(rel), *label)).clicked() {
                    self.act(ui, MenuAction::SetShader(rel.to_string()));
                }
            }
            ui.separator();
            ui.menu_button(format!("Browse all ({} presets)", self.info.shader_index.iter().map(|c| c.1.len()).sum::<usize>()), |ui| {
                let index = self.info.shader_index.clone();
                for (cat, presets) in index.iter() {
                    ui.menu_button(format!("{cat}  ({})", presets.len()), |ui| {
                        ui.set_min_width(420.0);
                        egui::ScrollArea::vertical().max_height(560.0).show(ui, |ui| {
                            for rel in presets {
                                let short = rel.strip_prefix(&format!("{cat}/")).unwrap_or(rel).trim_end_matches(".slangp");
                                if ui.add(egui::Button::selectable(cur.as_deref() == Some(rel), short)).clicked() {
                                    self.act(ui, MenuAction::SetShader(rel.clone()));
                                }
                            }
                        });
                    });
                }
            });
            if let Some(e) = &self.info.shader_error {
                ui.separator();
                ui.label(egui::RichText::new(format!("Failed to load: {e}")).weak().small());
            }
            if self.info.hdr_active {
                ui.label(egui::RichText::new("Shaders are made for SDR: with HDR output on, colours may look off.").weak().small());
            }
        });
        if self.info.upscaler == Fsr {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Sharpness");
                // 0 stops = 100 %, 2 stops = 0 %.
                let mut pct = (1.0 - self.info.sharpness / 2.0) * 100.0;
                if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).show_value(false)).changed() {
                    self.actions.push(MenuAction::SetSharpness((1.0 - pct / 100.0) * 2.0));
                }
                ui.label(egui::RichText::new(format!("{pct:>3.0}%")).monospace());
            });
        }
        ui.separator();
        let hdr_label = if self.info.hdr_active { "HDR output  (active)" } else { "HDR output" };
        if ui
            .add(egui::Button::selectable(self.info.hdr_setting, hdr_label))
            .on_hover_text("When the console sends HDR, show it as real HDR (HDR10) instead of converting it to SDR")
            .clicked()
        {
            self.act(ui, MenuAction::ToggleHdr);
        }
        if let Some(n) = &self.info.hdr_note {
            ui.label(egui::RichText::new(n).weak().small());
        }
        ui.separator();
        self.per_profile(ui);
    }

    /// Menu bar's Window menu: the same window commands as the left-edge menu.
    fn window(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(240.0);
        self.window_modes(ui);
    }

    fn sound(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(260.0);
        let d = &self.info.devices;
        match self.info.volume {
            Some((vol, muted)) => {
                if ui.add(egui::Button::selectable(muted, "Mute      M")).clicked() {
                    self.act(ui, MenuAction::ToggleMute);
                }
                ui.horizontal(|ui| {
                    ui.label("Volume");
                    let mut v = vol;
                    if ui.add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false)).changed() {
                        self.actions.push(MenuAction::SetVolume(v));
                    }
                    ui.label(egui::RichText::new(format!("{:>3.0}%", vol * 100.0)).monospace());
                });
            }
            None => {
                ui.label(egui::RichText::new("Audio is off").weak());
            }
        }
        ui.separator();
        ui.menu_button("Output device", |ui| {
            ui.set_min_width(300.0);
            if ui.add(egui::Button::selectable(d.audio_out_choice.is_none(), "System default")).clicked() {
                self.act(ui, MenuAction::SetAudioOutput(None));
            }
            for (id, name) in &d.audio_out {
                if ui.add(egui::Button::selectable(d.audio_out_choice.as_deref() == Some(id), name)).clicked() {
                    self.act(ui, MenuAction::SetAudioOutput(Some(id.clone())));
                }
            }
        });
        if let Some(n) = &self.info.audio_note {
            ui.separator();
            ui.label(egui::RichText::new(n).weak().small());
        }
    }

    fn source(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(240.0);
        let info = self.info;
        let d = &info.devices;
        typing_submenu(ui, format!("Input profile: {}", info.profile), |ui| {
            ui.set_min_width(280.0);
            ui.label(egui::RichText::new("Follow the profile: Picture scaling, HDR output, latency mode, audio buffer").weak().small());
            for p in &info.profiles {
                if ui.add(egui::Button::selectable(*p == info.profile, p)).clicked() && *p != info.profile {
                    self.act(ui, MenuAction::SelectProfile(p.clone()));
                }
            }
            ui.separator();
            let id = egui::Id::unique("new-profile-name");
            let mut name: String = ui.data_mut(|d| d.get_temp::<String>(id).unwrap_or_default());
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text("New profile (e.g. PS5)").desired_width(170.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Add").clicked() || enter) && !name.trim().is_empty() {
                    self.actions.push(MenuAction::AddProfile(name.clone()));
                    name.clear();
                    ui.close();
                }
            });
            ui.data_mut(|d| d.insert_temp(id, name));
            if info.profile != "Default" && ui.button(format!("Remove \"{}\"", info.profile)).clicked() {
                self.act(ui, MenuAction::RemoveProfile);
            }
        });
        ui.separator();
        ui.menu_button("Video device", |ui| {
            ui.set_min_width(300.0);
            if d.video.is_empty() {
                ui.label(egui::RichText::new("No capture devices found").weak());
            }
            for (path, name) in &d.video {
                let sel = *path == d.video_current;
                if ui.add(egui::Button::selectable(sel, format!("{name}  ({path})"))).clicked() && !sel {
                    self.act(ui, MenuAction::SetVideoDevice(path.clone()));
                }
            }
        });
        ui.menu_button("Audio device", |ui| {
            ui.set_min_width(300.0);
            let auto = format!("Capture card's audio (auto: {})", if d.card_name.is_empty() { "?" } else { &d.card_name });
            if ui.add(egui::Button::selectable(d.audio_in_choice.is_none(), auto)).clicked() {
                self.act(ui, MenuAction::SetAudioInput(None));
            }
            for (id, name) in &d.audio_in {
                if ui.add(egui::Button::selectable(d.audio_in_choice.as_deref() == Some(id), name)).clicked() {
                    self.act(ui, MenuAction::SetAudioInput(Some(id.clone())));
                }
            }
            ui.separator();
            if ui.add(egui::Button::selectable(d.audio_in_choice.as_deref() == Some("off"), "No audio")).clicked() {
                self.act(ui, MenuAction::AudioOff);
            }
        });
        ui.menu_button("Card format", |ui| {
            use crate::capture::PixelFormat::*;
            for (pf, label) in [(Bgr24, "BGR3 · full colour (4:4:4)"), (Yuyv, "YUYV · recordable (4:2:2)")] {
                if ui.add(egui::Button::selectable(info.pixel == Some(pf), label)).clicked() {
                    self.act(ui, MenuAction::SetCardFormat(pf));
                }
            }
            if let Some(n) = &info.format_note {
                ui.separator();
                ui.label(egui::RichText::new(n).weak());
            }
        });
        ui.separator();
        if ui.button("Restart capture      R").clicked() {
            self.act(ui, MenuAction::RestartCapture);
        }
    }

    fn record_title(&self) -> egui::RichText {
        let rec = &self.info.rec;
        match (rec.recording, rec.replay) {
            (Some(t), _) => egui::RichText::new(format!("Record  {}", mmss(t))).color(egui::Color32::from_rgb(235, 70, 70)),
            (None, Some(_)) => egui::RichText::new("Record  (replay on)"),
            _ => egui::RichText::new("Record"),
        }
    }

    fn record(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(260.0);
        let info = self.info;
        let rec = &info.rec;
        let red = egui::Color32::from_rgb(235, 70, 70);
        if !rec.available {
            ui.label(rec.note.clone().unwrap_or_else(|| "Recording isn't available on this platform yet".into()));
            return;
        }
        if info.rec_pending {
            ui.label("Switching the card to YUYV…");
        } else if let Some(t) = rec.recording {
            if ui.button(egui::RichText::new(format!("Stop recording  {}      Alt+F9", mmss(t))).color(red)).clicked() {
                self.act(ui, MenuAction::StopRecording);
            }
        } else if ui.button("Start recording      Alt+F9").clicked() {
            self.act(ui, MenuAction::StartRecording);
        }
        ui.separator();
        if rec.replay.is_some() {
            if ui.button(format!("Save replay (last {} s)      Alt+F10", rec.replay_secs)).clicked() {
                self.act(ui, MenuAction::SaveReplay);
            }
            if ui.button("Turn instant replay off").clicked() {
                self.act(ui, MenuAction::StopReplay);
            }
        } else if !info.rec_pending && ui.button(format!("Turn instant replay on ({} s)", rec.replay_secs)).clicked() {
            self.act(ui, MenuAction::StartReplay);
        }
        ui.separator();
        if ui.button("Open recordings folder").clicked() {
            self.act(ui, MenuAction::OpenRecordings);
        }
        for note in [&info.format_note, &rec.note].into_iter().flatten() {
            ui.separator();
            ui.label(egui::RichText::new(note).weak());
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(280.0);
        let info = self.info;
        ui.label(egui::RichText::new("Latency").weak());
        if ui
            .add(egui::Button::selectable(!self.info.av_sync, "Prioritize low latency"))
            .on_hover_text("Show each frame the moment it arrives. Audio trails the picture by the audio path's delay.")
            .clicked()
        {
            self.act(ui, MenuAction::SetAvSync(false));
        }
        if ui
            .add(egui::Button::selectable(self.info.av_sync, "Force A/V sync"))
            .on_hover_text("Hold each frame so it reaches the screen together with its audio. Adds the audio path's delay to the picture.")
            .clicked()
        {
            self.act(ui, MenuAction::SetAvSync(true));
        }
        ui.menu_button(format!("Audio buffer: {}", match info.audio_quantum { 256 => "Standard", 64 => "Lowest", _ => "Low" }), |ui| {
            ui.set_min_width(260.0);
            for (q, label, tip) in [
                (256, "Standard  (5.3 ms)", "Most robust against crackles."),
                (128, "Low  (2.7 ms)", "About 13 ms less audio delay than Standard. Default."),
                (64, "Lowest  (1.3 ms, may crackle)", "Another ~7 ms less, but expect occasional crackles."),
            ] {
                if ui.add(egui::Button::selectable(self.info.audio_quantum == q, label)).on_hover_text(tip).clicked() {
                    self.act(ui, MenuAction::SetAudioQuantum(q));
                }
            }
        });
        self.per_profile(ui);
        ui.separator();
        ui.label(egui::RichText::new("Interface").weak());
        if ui
            .add(egui::Button::selectable(info.menu_bar_setting, "Menu bar      Alt"))
            .on_hover_text("Show the menus as a bar at the top of the window (windowed mode)")
            .clicked()
        {
            self.act(ui, MenuAction::ToggleMenuBar);
        }
        ui.menu_button(format!("Performance overlay: {}", info.perf_level.label()), |ui| {
            ui.set_min_width(220.0);
            for l in OverlayLevel::ALL {
                if ui.add(egui::Button::selectable(info.perf_level == l, l.label())).clicked() {
                    self.act(ui, MenuAction::SetPerfLevel(l));
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("P steps through these").weak().small());
        });
        ui.menu_button(format!("Controller overlay: {}", info.controller_level.label()), |ui| {
            ui.set_min_width(220.0);
            for l in OverlayLevel::ALL {
                if ui.add(egui::Button::selectable(info.controller_level == l, l.label())).clicked() {
                    self.act(ui, MenuAction::SetControllerLevel(l));
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("Shown while the Switch 2 controller bridge runs").weak().small());
        });
        let launch_label = match info.launch_mode {
            LaunchMode::Remember => "Remember last",
            LaunchMode::Fullscreen => "Fullscreen",
            LaunchMode::Windowed => "Windowed",
        };
        ui.menu_button(format!("On launch: {launch_label}"), |ui| {
            ui.set_min_width(280.0);
            let main = info.main_display.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
            for (mode, label) in [
                (LaunchMode::Remember, "Remember last display, mode and size".to_string()),
                (LaunchMode::Fullscreen, format!("Fullscreen on main display{main}")),
                (LaunchMode::Windowed, format!("Windowed on main display{main}")),
            ] {
                if ui.add(egui::Button::selectable(info.launch_mode == mode, label)).clicked() {
                    self.act(ui, MenuAction::SetLaunchMode(mode));
                }
            }
        });
        ui.separator();
        if ui.button("Print stats to log      S").clicked() {
            self.act(ui, MenuAction::PrintStats);
        }
    }

    fn quit(&mut self, ui: &mut egui::Ui) {
        if ui.button("Quit      Q").clicked() {
            self.act(ui, MenuAction::Quit);
        }
    }
}

/// (label, colour) for an A/V offset (audio − video, ms):
/// - within ±20 ms: in sync (green)
/// - audio up to 60 ms late or 40 ms early: acceptable, the EBU R37
///   broadcast tolerance (amber)
/// - beyond that: out of sync (red)
pub fn sync_verdict(d: f32) -> (&'static str, egui::Color32) {
    if d.abs() <= 20.0 {
        ("in sync", egui::Color32::from_rgb(74, 222, 128))
    } else if (-40.0..=60.0).contains(&d) {
        ("acceptable (EBU R37)", egui::Color32::from_rgb(251, 191, 36))
    } else {
        ("out of sync", egui::Color32::from_rgb(248, 113, 113))
    }
}

/// Video and audio latency on one axis, with LookinGlass's own share, the
/// ±20 ms "in sync" band around the picture, and an A/V sync marker.
fn latency_graph(ui: &mut egui::Ui, d: &PerfData) {
    let (green, blue, purple) = (C_PICTURE, C_APP, C_AUDIO);
    rich(ui, &[("Latency: ", C_TEXT), ("video", green), (" vs ", C_TEXT), ("audio", purple), (" (ms)", C_TEXT)]);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(316.0, 96.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, egui::Color32::from_white_alpha(10));
    let finite_max = |v: &[f32]| v.iter().copied().filter(|x| x.is_finite()).fold(0.0f32, f32::max);
    let y1 = (finite_max(&d.latency).max(finite_max(&d.audio)) * 1.25).max(8.0);
    let plot = rect.shrink2(egui::vec2(0.0, 4.0));
    let y_of = |v: f32| plot.bottom() - (v / y1).clamp(0.0, 1.0) * plot.height();
    let n = d.latency.len().max(2);
    let x_of = |i: usize| plot.left() + i as f32 * (plot.width() - 44.0) / (n - 1) as f32;
    // "In sync" band: picture latency ±20 ms.
    let vid = {
        let mut v: Vec<f32> = d.latency.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let band = egui::Rect::from_x_y_ranges(plot.left()..=plot.right(), y_of(vid + 20.0)..=y_of((vid - 20.0).max(0.0)));
    p.rect_filled(band, 0.0, egui::Color32::from_rgba_unmultiplied(74, 222, 128, 18));
    for (series, color) in [(&d.app, blue), (&d.latency, green), (&d.audio, purple)] {
        let pts: Vec<egui::Pos2> =
            series.iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| egui::pos2(x_of(i), y_of(*v))).collect();
        if pts.len() >= 2 {
            p.add(egui::Shape::line(pts, egui::Stroke::new(1.4, color)));
        }
    }
    // Sync marker at the right edge: a bracket from the picture's latency to
    // the audio's, coloured by the verdict, with the offset.
    if let Some(off) = d.sync_ms {
        let (verdict, col) = sync_verdict(off);
        let x = plot.right() - 30.0;
        let (ya, yb) = (y_of(vid), y_of(vid + off));
        let st = egui::Stroke::new(2.0, col);
        p.line_segment([egui::pos2(x, ya), egui::pos2(x, yb)], st);
        for y in [ya, yb] {
            p.line_segment([egui::pos2(x - 4.0, y), egui::pos2(x + 4.0, y)], st);
        }
        p.text(
            egui::pos2(x + 6.0, (ya + yb) / 2.0),
            egui::Align2::LEFT_CENTER,
            format!("{:+.0}", off),
            egui::FontId::monospace(10.0),
            col,
        );
        let _ = verdict;
    }
    let font = egui::FontId::monospace(9.0);
    let dim = egui::Color32::from_gray(150);
    p.text(rect.left_top() + egui::vec2(3.0, 2.0), egui::Align2::LEFT_TOP, format!("{y1:.0}"), font.clone(), dim);
    p.text(rect.left_bottom() + egui::vec2(3.0, -2.0), egui::Align2::LEFT_BOTTOM, "0", font, dim);
    rich(
        ui,
        &[
            ("picture", green),
            ("   ", C_DIM),
            ("audio (est.)", purple),
            ("   ", C_DIM),
            ("LookinGlass share", blue),
            ("   band: ±20 ms", C_DIM),
        ],
    );
}

/// Curated slang presets (paths relative to the slang-shaders folder).
/// Costs measured at 1440p → 4K on an RTX 5080 (extra capture → screen).
/// ArtCNN C4F32 is left out: ~100 ms per frame at 1440p input.
const CURATED_UPSCALE: &[(&str, &str)] = &[
    ("NVIDIA Image Scaling (NIS)  · +0.4 ms", "edge-smoothing/nis/nis.slangp"),
    ("FSR 1 (libretro version)", "edge-smoothing/fsr/fsr.slangp"),
    ("ArtCNN C4F16 — neural  · +6 ms", "edge-smoothing/artcnn/artcnn-c4f16-2x-luma.slangp"),
    ("ArtCNN C4F16 sharp — neural  · +6 ms", "edge-smoothing/artcnn/artcnn-c4f16-ds-2x-luma.slangp"),
    ("NNEDI3 (16 neurons, 2× RGB)", "edge-smoothing/nnedi3/nnedi3-nns16-2x-rgb.slangp"),
    ("Lanczos 3", "interpolation/lanczos3-fast.slangp"),
];
const CURATED_RETRO: &[(&str, &str)] = &[
    ("ScaleFX — pixel art", "edge-smoothing/scalefx/scalefx.slangp"),
    ("xBRZ freescale — pixel art", "edge-smoothing/xbrz/xbrz-freescale.slangp"),
    ("CRT: Guest Advanced  · +1 ms", "crt/crt-guest-advanced.slangp"),
    ("CRT: Geom", "crt/crt-geom.slangp"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs frames of "Input > Game" with scripted events.
    struct Rig {
        ctx: egui::Context,
        info: MenuInfo,
        actions: Vec<MenuAction>,
        texts: Vec<(String, egui::Rect)>,
        time: f64,
    }

    impl Rig {
        fn new() -> Self {
            let mut info = MenuInfo::default();
            info.input.game = "Default".into();
            info.input.games = vec!["Default".into(), "Mario".into()];
            Rig { ctx: Default::default(), info, actions: Vec::new(), texts: Vec::new(), time: 0.0 }
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.1;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (info, actions) = (&self.info, &mut self.actions);
            let mut out = self.ctx.run_ui(raw, |ui| {
                if let Some((t, p)) = &info.banner {
                    banner(ui, t, *p, 0.0);
                }
                ui.menu_button("Root", |ui| {
                    Menus { info, monitors: &[], current: None, actions: &mut *actions }.game_menu(ui);
                    if let Some(st) = &info.input.stats {
                        Menus { info, monitors: &[], current: None, actions: &mut *actions }.kbm_menu(ui, st);
                    }
                });
            });
            out.textures_delta.clear(); // nothing paints here
            fn walk(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                    _ => {}
                }
            }
            self.texts.clear();
            for s in &out.shapes {
                walk(&s.shape, &mut self.texts);
            }
        }

        fn shown(&self, text: &str) -> Option<egui::Pos2> {
            self.texts.iter().find(|t| t.0 == text).map(|t| t.1.center())
        }

        fn click(&mut self, text: &str) {
            let pos = self.shown(text).unwrap_or_else(|| panic!("{text:?} not shown in {:?}", self.texts));
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }]);
            }
            self.frame(vec![]);
            self.frame(vec![]);
        }

        fn open_game_menu(&mut self) {
            self.frame(vec![]);
            self.click("Root");
            self.click("Game: Default");
        }
    }

    #[test]
    fn stick_measurement_menu_and_banner() {
        let mut r = Rig::new();
        let mut st = crate::controller::ControllerStats { connected: true, ..Default::default() };
        st.kbm.supported = true;
        r.info.input.stats = Some(st);
        r.info.banner = Some(("Measuring the stick response".into(), Some(0.4)));
        r.frame(vec![]);
        r.frame(vec![]);
        assert!(r.shown("Measuring the stick response").is_some());
        assert!(r.texts.iter().any(|t| t.0.contains("40")), "{:?}", r.texts);
        r.click("Root");
        r.click("Keyboard & mouse");
        r.click("Measure stick response");
        assert!(matches!(r.actions[..], [MenuAction::MeasureStick]), "{:?}", r.actions.len());
        // Measured: the manual dead zone and curve give way to the result.
        r.info.banner = None;
        r.info.input.response = crate::response::Response::decode("0.2:0.05 0.9:1");
        r.click("Root");
        r.click("Keyboard & mouse");
        assert!(r.shown("Measure stick response").is_none());
        assert!(!r.texts.iter().any(|t| t.0.starts_with("Game deadzone")));
        assert!(r.shown("Game response: measured (dead zone 20%, full at 90%)").is_some(), "{:?}", r.texts);
        r.actions.clear();
        // Also while not connected (the app then says what's missing).
        r.info.input.stats.as_mut().unwrap().connected = false;
        r.frame(vec![]);
        r.click("Measure stick response again");
        assert!(matches!(r.actions[..], [MenuAction::MeasureStick]), "{:?}", r.actions.len());
    }

    #[test]
    fn side_menu_comes_and_goes_with_the_pointer() {
        let size = egui::vec2(1600.0, 900.0);
        let mut s = SideMenu::default();
        s.rect = egui::Rect::from_min_size(egui::pos2(28.0, 300.0), egui::vec2(200.0, 300.0));
        let at = |x: f32, y: f32| Some(egui::pos2(x, y));
        s.update(at(400.0, 450.0), size, 0.0, true, false, 0.0);
        assert!(!s.want, "away from the edge");
        s.update(at(120.0, 20.0), size, 0.0, true, false, 0.2);
        assert!(s.want, "top left brings it up");
        s.update(at(250.0, 450.0), size, 0.0, true, false, 1.0);
        assert!(s.want, "buffer around it keeps it");
        // Crossing to a submenu: over another menu layer.
        s.over = true;
        s.update(at(500.0, 450.0), size, 9.0, true, false, 5.0);
        assert!(s.want);
        s.over = false;
        s.update(at(700.0, 450.0), size, 0.0, true, false, 6.0);
        assert!(s.want, "leaves after a moment");
        s.update(at(700.0, 450.0), size, 0.0, true, false, 6.6);
        assert!(!s.want);
        // Around where it will be, and the bottom left corner.
        for p in [at(270.0, 450.0), at(40.0, 895.0)] {
            s.update(p, size, 0.0, true, false, 7.0);
            assert!(s.want, "{p:?}");
            s.update(at(700.0, 450.0), size, 0.0, true, false, 7.1);
            s.update(at(700.0, 450.0), size, 0.0, true, false, 7.7);
            assert!(!s.want);
        }
        // Parked at the edge.
        s.update(at(5.0, 450.0), size, 0.0, true, false, 8.0);
        assert!(s.want);
        s.update(at(5.0, 450.0), size, 5.0, true, false, 13.0);
        s.update(at(5.0, 450.0), size, 5.6, true, false, 13.6);
        assert!(!s.want, "a parked pointer doesn't hold it");
        s.update(at(6.0, 450.0), size, 0.0, true, false, 13.7);
        assert!(s.want, "moving again does");
        // A flick out of the window that skipped the trigger area.
        s = SideMenu::default();
        s.update(at(300.0, 450.0), size, 0.0, true, false, 20.0);
        assert!(!s.want);
        s.update(None, size, 0.0, true, false, 20.1);
        assert!(s.want, "left by the left edge");
        s.update(None, size, 1.6, true, false, 21.7);
        s.update(None, size, 2.3, true, false, 22.4);
        assert!(!s.want, "but not forever");
        s.update(at(1500.0, 450.0), size, 0.0, true, false, 23.0);
        s.update(None, size, 0.0, true, false, 23.1);
        assert!(!s.want, "other edges don't count");
        // Dismissed: not at once, but when moved there again.
        s.dismissed = Some(30.0);
        s.update(at(5.0, 450.0), size, 0.0, true, false, 30.2);
        assert!(!s.want);
        s.update(at(5.0, 450.0), size, 2.0, true, false, 32.0);
        assert!(!s.want, "resting there since the click");
        s.update(at(6.0, 450.0), size, 0.0, true, false, 32.1);
        assert!(s.want);
        s.want = false;
        s.dismissed = Some(40.0);
        s.update(at(700.0, 450.0), size, 0.0, true, false, 40.1);
        s.update(at(5.0, 450.0), size, 0.0, true, false, 40.2);
        assert!(s.want, "left and came back");
        s.update(at(5.0, 450.0), size, 0.0, false, false, 41.0);
        assert!(!s.want, "mouse captured for the game");
    }

    #[test]
    fn side_menu_submenus_open_on_hover_to_the_right_and_click() {
        for (w, h) in [(2048.0f32, 1152.0f32), (900.0, 520.0)] {
            let ctx = egui::Context::default();
            let mut info = MenuInfo::default();
            info.input.available = true;
            info.input.game = "Zelda".into();
            let mut st = crate::controller::ControllerStats { enabled: true, bonded: true, state: "waiting".into(), ..Default::default() };
            st.kbm.supported = true;
            info.input.stats = Some(st);
            let mut side = SideMenu { want: true, ..Default::default() };
            let mut time = 0.0;
            let mut texts: Vec<(String, egui::Rect)> = vec![];
            let mut acts: Vec<MenuAction> = vec![];
            fn walk(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                    _ => {}
                }
            }
            let mut frame = |ev: Vec<egui::Event>, side: &mut SideMenu, texts: &mut Vec<(String, egui::Rect)>, acts: &mut Vec<MenuAction>| {
                time += 0.05;
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h))),
                    time: Some(time),
                    events: ev,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    ui.interact(ui.max_rect(), egui::Id::unique("video"), egui::Sense::click());
                    let mut menus = Menus { info: &info, monitors: &[], current: None, actions: acts };
                    side.show(ui, |ui| {
                        menus.window_modes(ui);
                        ui.separator();
                        menus.groups(ui);
                        ui.separator();
                        menus.quit(ui);
                    });
                });
                out.textures_delta.clear();
                texts.clear();
                out.shapes.iter().for_each(|s| walk(&s.shape, texts));
            };
            for _ in 0..8 {
                frame(vec![], &mut side, &mut texts, &mut acts);
            }
            assert_eq!(side.alpha, 1.0);
            assert!((side.rect.left() - SIDE_LEFT).abs() < 1.5, "{:?}", side.rect);
            assert!((side.rect.center().y - h / 2.0).abs() < 2.0, "{:?}", side.rect);
            assert!(!side.sub_open);
            let mut pos = side.rect.center();
            for label in ["Input", "Console", "Connect / wake now"] {
                let to = texts.iter().find(|t| t.0.starts_with(label)).unwrap_or_else(|| panic!("{label} not in {texts:?}")).1.center();
                if label == "Console" {
                    assert!(side.sub_open && to.x > side.rect.right(), "submenu to the right: {to:?} {:?}", side.rect);
                }
                let a = pos;
                for i in 1..=20 {
                    pos = a + (to - a) * (i as f32 / 20.0);
                    frame(vec![egui::Event::PointerMoved(pos)], &mut side, &mut texts, &mut acts);
                }
                for _ in 0..6 {
                    frame(vec![], &mut side, &mut texts, &mut acts);
                }
                assert!(side.over, "{label}");
            }
            for pressed in [true, false] {
                let ev = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                frame(vec![ev], &mut side, &mut texts, &mut acts);
            }
            assert!(matches!(acts[..], [MenuAction::InputWake]), "{}", acts.len());
            frame(vec![], &mut side, &mut texts, &mut acts);
            assert!(!side.want && side.dismissed.is_some(), "a choice closes it");
        }
    }

    /// LG_PPM=out.ppm cargo test --release side_menu_picture -- --ignored
    /// draws the left-edge menu over a gradient, with a submenu open.
    #[test]
    #[ignore]
    fn side_menu_picture() {
        let Ok(path) = std::env::var("LG_PPM") else { return };
        let (pw, ph) = (1280u32, 1040u32);
        let inst = wgpu::Instance::default();
        let ad = pollster::block_on(inst.request_adapter(&Default::default())).unwrap();
        let (dev, queue) = pollster::block_on(ad.request_device(&Default::default())).unwrap();
        let fmt = wgpu::TextureFormat::Rgba8Unorm;
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let mut rend = egui_wgpu::Renderer::new(&dev, fmt, Default::default());
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        let mut info = MenuInfo::default();
        info.input.available = true;
        info.input.game = "Zelda".into();
        info.input.kbm = true;
        info.volume = Some((0.5, false));
        let mut st = crate::controller::ControllerStats { enabled: true, bonded: true, connected: true, state: "connected".into(), ..Default::default() };
        st.kbm.supported = true;
        info.input.stats = Some(st);
        let scene = std::env::var("LG_SCENE").unwrap_or_default();
        let mut side = SideMenu { want: scene.is_empty(), ..Default::default() };
        let mut ks = KeymapState { tab: if scene == "settings" { KeymapTab::Settings } else { KeymapTab::Keys }, ..Default::default() };
        info.input.games = vec!["Default".into(), "Zelda".into()];
        info.input.control_lists = std::sync::Arc::new(crate::controls::load(None));
        info.input.controls = "botw".into();
        info.input.bindings = crate::keymap::defaults();
        info.input.mouse_mode = "hybrid".into();
        info.input.aim_button = "ZR".into();
        info.input.mouse_stick_sens = 0.25;
        info.input.mouse_gyro_sens = 0.05;
        info.input.mouse_catchup_ms = 12.0;
        info.input.mouse_max_owed = 0.5;
        info.input.gyro_gain = 1.0;
        info.input.gyro = true;
        info.input.keymap_opacity = 0.75;
        info.input.response = crate::response::Response::decode(
            "round y=0.730 yp=2.018 0.1844:0.0022 0.2500:0.0198 0.3500:0.0813 0.4500:0.1842 0.5500:0.3291 0.6500:0.5149 0.7500:0.7417 0.8500:1.0000",
        );
        if let Some(st) = info.input.stats.as_mut() {
            st.kbm.rebind = true;
            st.kbm.captured = scene == "playing";
            st.kbm.held = if scene == "playing" { vec![17, 57] } else { vec![] };
        }
        let ppp = 1.25;
        let mut last = None;
        for i in 0..20 {
            let input_y = side.rect.top() + side.rect.height() * 0.62;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(pw as f32 / ppp, ph as f32 / ppp))),
                time: Some(i as f64 * 0.05),
                events: if i > 8 && i < 14 { vec![egui::Event::PointerMoved(egui::pos2(90.0 + i as f32, input_y))] } else { vec![] },
                viewports: [(egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(ppp), ..Default::default() })].into_iter().collect(),
                ..Default::default()
            };
            let out = ctx.run_ui(raw, |ui| {
                let r = ui.max_rect();
                for k in 0..40 {
                    let x = r.width() * k as f32 / 40.0;
                    let c = egui::Color32::from_rgb(60 + k * 3, 140, 190u8.saturating_sub(k * 3));
                    ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(r.width() / 40.0 + 1.0, r.height())), 0.0, c);
                }
                volume_bar(ui, 0.5, false, None, &mut Vec::new());
                let mut acts = Vec::new();
                if !scene.is_empty() {
                    ks.show_over(ui, &info.input, 0.0, &mut acts);
                }
                let mut menus = Menus { info: &info, monitors: &[], current: None, actions: &mut acts };
                side.show(ui, |ui| {
                    menus.window_modes(ui);
                    ui.separator();
                    menus.groups(ui);
                    ui.separator();
                    menus.quit(ui);
                });
            });
            for (id, deltas) in &out.textures_delta.set {
                for d in deltas {
                    rend.update_texture(&dev, &queue, *id, d);
                }
            }
            let ppp = out.pixels_per_point;
            last = Some((ctx.tessellate(out.shapes.clone(), ppp), ppp));
            let mut out = out;
            out.textures_delta.clear();
        }
        let (prims, ppp) = last.unwrap();
        let mut enc = dev.create_command_encoder(&Default::default());
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: [pw, ph], pixels_per_point: ppp };
        rend.update_buffers(&dev, &queue, &mut enc, &prims, &sd);
        {
            let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rend.render(&mut pass.forget_lifetime(), &prims, &sd);
        }
        let buf = dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: (pw * ph * 4) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pw * 4), rows_per_image: Some(ph) } },
            tex.size(),
        );
        queue.submit([enc.finish()]);
        buf.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
        dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let d = buf.get_mapped_range(..).unwrap().to_vec();
        let mut ppm = format!("P6 {pw} {ph} 255\n").into_bytes();
        ppm.extend(d.chunks(4).flat_map(|p| [p[0], p[1], p[2]]));
        std::fs::write(path, ppm).unwrap();
    }

    /// The key map over the picture, with a pointer.
    struct Over {
        ctx: egui::Context,
        inp: InputInfo,
        ks: KeymapState,
        time: f64,
        texts: Vec<(String, egui::Rect)>,
        acts: Vec<MenuAction>,
    }

    impl Over {
        fn new() -> Self {
            let mut inp = InputInfo { keymap_opacity: 0.75, bindings: crate::keymap::defaults(), kbm: true, game: "Zelda".into(), ..Default::default() };
            inp.games = vec!["Default".into(), "Zelda".into()];
            inp.mouse_stick_sens = 0.25;
            inp.mouse_gyro_sens = 0.05;
            inp.mouse_catchup_ms = 12.0;
            inp.mouse_max_owed = 0.5;
            inp.gyro_gain = 1.0;
            inp.stats = Some(Default::default());
            let mut o = Self { ctx: Default::default(), inp, ks: Default::default(), time: 0.0, texts: vec![], acts: vec![] };
            (0..4).for_each(|_| o.frame(vec![]));
            o
        }
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1100.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (inp, ks, acts) = (&self.inp, &mut self.ks, &mut self.acts);
            let mut out = self.ctx.run_ui(raw, |ui| {
                let bg = ui.interact(ui.max_rect(), egui::Id::unique("video"), egui::Sense::click());
                if bg.double_clicked() {
                    acts.push(MenuAction::ToggleFullscreen);
                }
                ks.show_over(ui, inp, 0.0, acts);
            });
            out.textures_delta.clear();
            fn walk(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                    _ => {}
                }
            }
            self.texts.clear();
            out.shapes.iter().for_each(|s| walk(&s.shape, &mut self.texts));
        }
        fn at(&self, t: &str) -> egui::Rect {
            self.texts.iter().find(|x| x.0 == t).unwrap_or_else(|| panic!("{t:?} not in {:?}", self.texts)).1
        }
        fn button(&mut self, pos: egui::Pos2, pressed: bool) {
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ]);
        }
        fn click(&mut self, pos: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.button(pos, true);
            self.button(pos, false);
            self.frame(vec![]);
        }
    }

    #[test]
    fn key_map_over_the_picture_is_dragged_by_any_bare_part() {
        let mut o = Over::new();
        let before = o.at("Keys");
        let from = o.at("Button").center();
        o.frame(vec![egui::Event::PointerMoved(from)]);
        o.button(from, true);
        for i in 1..=10 {
            o.frame(vec![egui::Event::PointerMoved(from + egui::vec2(-30.0 * i as f32, 8.0 * i as f32))]);
        }
        o.button(from + egui::vec2(-300.0, 80.0), false);
        let moved = o.at("Keys").min - before.min;
        assert!((moved - egui::vec2(-300.0, 80.0)).length() < 8.0, "{moved:?}");
        let Some(MenuAction::SetPref("keymap_pos", v)) = o.acts.last() else { panic!("position not saved") };
        let (x, y) = v.split_once(',').unwrap();
        o.inp.keymap_pos = Some((x.parse().unwrap(), y.parse().unwrap()));
        (0..3).for_each(|_| o.frame(vec![]));
        assert!((o.at("Keys").min - before.min - moved).length() < 1.5, "stays where it was dropped");
        o.acts.clear();
        // A click on the panel never reaches the picture.
        let p = o.at("Button").center();
        o.click(p);
        o.click(p);
        assert!(o.acts.is_empty());
    }

    #[test]
    fn key_map_settings_sliders_and_toggles_set_the_profile() {
        let mut o = Over::new();
        let p = o.at("Settings").center();
        o.click(p);
        (0..3).for_each(|_| o.frame(vec![]));
        let p = o.at("Right stick").center();
        o.click(p);
        assert!(matches!(&o.acts[..], [MenuAction::SetGame("mouse_mode", v)] if v == "stick"), "{}", o.acts.len());
        o.acts.clear();
        // Drag the camera slider: one change, when let go.
        let l = o.at("Camera sensitivity");
        let v = o.at("0.25 s");
        let (a, b) = (egui::pos2((l.right() + v.left()) / 2.0, v.center().y), egui::pos2(v.left() - 24.0, v.center().y));
        o.frame(vec![egui::Event::PointerMoved(a)]);
        o.button(a, true);
        for i in 1..=6 {
            o.frame(vec![egui::Event::PointerMoved(a + (b - a) * (i as f32 / 6.0))]);
        }
        assert!(o.acts.is_empty(), "nothing saved while dragging");
        o.button(b, false);
        o.frame(vec![]);
        assert!(matches!(&o.acts[..], [MenuAction::SetGame("mouse_stick_sens2", v)] if v.parse::<f32>().unwrap() > 0.5), "{}", o.acts.len());
        o.acts.clear();
        let t = o.at("25%");
        let a = egui::pos2(t.left() - 60.0, t.center().y);
        o.click(a);
        assert!(o.acts.iter().any(|a| matches!(a, MenuAction::SetPref("keymap_opacity", _))));
    }

    #[test]
    fn key_map_is_only_looked_at_while_playing() {
        let mut o = Over::new();
        let keys = o.at("W").center();
        o.inp.stats.as_mut().unwrap().kbm.captured = true;
        (0..3).for_each(|_| o.frame(vec![]));
        assert!(o.texts.iter().all(|t| t.0 != "+" && t.0 != "Settings" && t.0 != "GL"), "{:?}", o.texts);
        assert!(o.texts.iter().any(|t| t.0 == "W"));
        o.click(keys);
        o.click(o.at("W").center());
        assert!(o.acts.is_empty() && !o.ks.hovered);
    }

    const HINT: &str = "New game (e.g. Zelda)";

    #[test]
    fn game_name_can_be_typed_and_added() {
        let mut r = Rig::new();
        r.open_game_menu();
        r.click(HINT);
        assert!(r.shown("Add").is_some(), "the menu stays open after clicking the box");
        assert!(r.ctx.egui_wants_keyboard_input(), "the box has focus, so app shortcuts stay quiet");
        r.frame(vec![egui::Event::Text("Quake".into())]);
        r.frame(vec![]);
        assert!(r.shown("Quake").is_some());
        r.click("Add");
        assert_eq!(r.actions, vec![MenuAction::AddGame("Quake".into())]);
        assert!(r.shown("Add").is_none(), "adding closes the menu");
    }

    #[test]
    fn enter_adds_the_game() {
        let mut r = Rig::new();
        r.open_game_menu();
        r.click(HINT);
        r.frame(vec![egui::Event::Text("Zelda".into())]);
        r.frame(vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        r.frame(vec![]);
        assert_eq!(r.actions, vec![MenuAction::AddGame("Zelda".into())]);
    }

    #[test]
    fn choosing_a_game_closes_the_menu() {
        let mut r = Rig::new();
        r.open_game_menu();
        r.click("Mario");
        assert_eq!(r.actions, vec![MenuAction::SelectGame("Mario".into())]);
        assert!(r.shown("Add").is_none());
    }

    /// Draws the Key map window's contents with scripted clicks.
    fn keymap_frame(
        ctx: &egui::Context,
        inp: &InputInfo,
        ks: &mut KeymapState,
        events: Vec<egui::Event>,
    ) -> (Vec<MenuAction>, Vec<(String, egui::Rect)>) {
        fn walk(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                _ => {}
            }
        }
        let mut actions = Vec::new();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 1400.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| keymap_ui(ui, inp, ks, &mut actions));
        out.textures_delta.clear(); // nothing paints here
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
        (actions, texts)
    }

    fn keymap_click(ctx: &egui::Context, inp: &InputInfo, ks: &mut KeymapState, text: &str) -> Vec<MenuAction> {
        keymap_frame(ctx, inp, ks, vec![]);
        let (_, texts) = keymap_frame(ctx, inp, ks, vec![]);
        let pos = texts.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("{text:?} not shown")).1.center();
        let mut all = keymap_frame(ctx, inp, ks, vec![egui::Event::PointerMoved(pos)]).0;
        for pressed in [true, false] {
            let ev = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            all.extend(keymap_frame(ctx, inp, ks, vec![ev]).0);
        }
        all
    }

    #[test]
    fn key_map_shows_game_actions_and_sets_suggested_keys_with_undo() {
        use crate::{controls, keymap};
        let lists = std::sync::Arc::new(controls::load(None));
        let botw = lists.iter().find(|l| l.id == "botw").unwrap().clone();
        let mut inp = InputInfo {
            game: "BotW".into(),
            controls: "botw".into(),
            names: controls::Names::from([("Y", "Swing".to_string())]),
            control_lists: lists,
            aim_button: "ZL".into(),
            bindings: keymap::defaults(),
            ..Default::default()
        };
        let (ctx, mut ks) = (egui::Context::default(), KeymapState::default());
        keymap_frame(&ctx, &inp, &mut ks, vec![]);
        let texts: Vec<String> = keymap_frame(&ctx, &inp, &mut ks, vec![]).1.into_iter().map(|t| t.0).collect();
        for t in ["In game", "Jump", "Space", "Swing"] {
            assert!(texts.iter().any(|x| x == t), "{t} not shown");
        }
        assert!(!texts.iter().any(|x| x == "Attack"), "the user's own name wins");

        let a = keymap_click(&ctx, &inp, &mut ks, "Use suggested keys");
        assert_eq!(
            a,
            vec![MenuAction::SetGame("bindings", keymap::encode(&botw.keys)), MenuAction::SetGame("aim_button", "ZR".into())]
        );
        inp.bindings = botw.keys.clone();
        inp.aim_button = "ZR".into();
        let a = keymap_click(&ctx, &inp, &mut ks, "Undo");
        assert_eq!(
            a,
            vec![
                MenuAction::SetGame("bindings", keymap::encode(&keymap::defaults())),
                MenuAction::SetGame("aim_button", "ZL".into())
            ]
        );
    }

    #[test]
    fn a_pressed_key_is_bound_to_the_waiting_action() {
        use crate::keymap;
        let inp = InputInfo { bindings: keymap::defaults(), ..Default::default() };
        let (ctx, mut ks) = (egui::Context::default(), KeymapState { learning: Some("X"), pressed: Some(57), ..Default::default() });
        let mut want = keymap::defaults();
        want.insert(57, "X");
        assert_eq!(keymap_frame(&ctx, &inp, &mut ks, vec![]).0, vec![MenuAction::SetGame("bindings", keymap::encode(&want))]);
        // Right Ctrl releases the mouse: never bindable.
        ks.learning = Some("X");
        ks.pressed = Some(97);
        assert!(keymap_frame(&ctx, &inp, &mut ks, vec![]).0.is_empty());
    }
}
