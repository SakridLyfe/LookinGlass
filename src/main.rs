//! LookinGlass: a low-latency, frame-driven viewer for HDMI capture cards.
//!
//! Every captured frame is uploaded and presented as soon as it is dequeued;
//! there is no render tick. See README.md.

mod audio;
mod calibrate;
mod capture;
mod clock;
mod controller;
mod controls;
mod feedback;
#[cfg(target_os = "linux")]
mod hdrmode;
mod keymap;
mod overlay;
mod panel;
#[cfg(target_os = "linux")]
mod record;
mod pacing;
mod place;
mod render;
mod response;
mod settings;
mod stats;

use anyhow::{Context, Result, bail};
use capture::{FrameFormat, Mailbox};
use clock::now_ns;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

const HELP: &str = "\
lookinglass [options]
  --device PATH        capture device: /dev/videoN on Linux, part of the name on Windows
                       (default: Devices menu choice, else /dev/video0, or 4K60 Pro on Windows)
  --fullscreen         start fullscreen (borderless; lets KWin VRR follow the source)
  --monitor NAME       output for fullscreen, e.g. DP-6 (default: current)
  --present MODE       mailbox | fifo | relaxed | immediate (default mailbox)
  --latency N          swapchain desired_maximum_frame_latency (default 1)
  --duration SECS      quit after SECS (for measurements)
  --csv PATH           write per-frame timings on exit
  --dump PATH.ppm      save one GPU-converted frame (colour check)
  --warmup N           frames excluded from the summary (default 60)
  --pixel-format F     switch the card to yuyv or bgr3 at start (default: keep)
  --replay-secs N      instant replay length (default 60)
  --record-dir PATH    where recordings go (default ~/Videos/LookinGlass)
  --record-audio NAME  audio input for recordings (default: the card's own; none = off)
  --no-audio           don't play the card's audio
  --audio-input NAME   audio input to play (default: the card's own)
  --audio-quantum N    audio frames per cycle (default: Audio buffer setting, 128 = 2.7 ms)
  --restart-every SECS force a capture renegotiation periodically (tests recovery)
  --pace on|off        vblank-phase pacing on fixed-refresh outputs (default on)
left edge (hover): menu (Fullscreen > displays, Windowed > content sizes); double-click: fullscreen
audio: mouse wheel or Up/Down = volume, M = mute (volume bar: hover the bottom centre)
recording (menu > Record): Alt+F9 start/stop recording, Alt+F10 save replay
keys: Alt menu bar, P performance overlay, K key map, C centre window, Enter wake / connect the Switch 2, F11/F fullscreen, Esc leave fullscreen, Q quit, R restart capture, S stats so far";

struct Args {
    /// Capture device from the command line (overrides Settings).
    device: Option<String>,
    fullscreen: bool,
    monitor: Option<String>,
    present: wgpu::PresentMode,
    latency: u32,
    duration: Option<f64>,
    csv: Option<String>,
    dump: Option<String>,
    warmup: usize,
    pace: bool,
    restart_every: Option<f64>,
    pixel_format: Option<capture::PixelFormat>,
    replay_secs: u32,
    record_dir: Option<String>,
    record_audio: Option<String>,
    no_audio: bool,
    audio_input: Option<String>,
    /// From the command line (overrides Sound ▸ Audio buffer).
    audio_quantum: Option<u32>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        device: None,
        fullscreen: false,
        monitor: None,
        present: wgpu::PresentMode::Mailbox,
        latency: 1,
        duration: None,
        csv: None,
        dump: None,
        warmup: 60,
        pace: true,
        restart_every: None,
        pixel_format: None,
        replay_secs: 60,
        record_dir: None,
        record_audio: None,
        no_audio: false,
        audio_input: None,
        audio_quantum: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--device" => a.device = Some(val()?),
            "--fullscreen" => a.fullscreen = true,
            "--monitor" => a.monitor = Some(val()?),
            "--present" => {
                let v = val()?;
                a.present = render::parse_present_mode(&v).with_context(|| format!("bad --present {v}"))?
            }
            "--latency" => a.latency = val()?.parse()?,
            "--duration" => a.duration = Some(val()?.parse()?),
            "--csv" => a.csv = Some(val()?),
            "--dump" => a.dump = Some(val()?),
            "--warmup" => a.warmup = val()?.parse()?,
            "--pixel-format" => {
                a.pixel_format = match val()?.to_ascii_lowercase().as_str() {
                    "yuyv" => Some(capture::PixelFormat::Yuyv),
                    "bgr3" | "bgr" => Some(capture::PixelFormat::Bgr24),
                    "keep" => None,
                    v => bail!("bad --pixel-format {v} (yuyv, bgr3 or keep)"),
                }
            }
            "--replay-secs" => a.replay_secs = val()?.parse::<u32>()?.clamp(5, 3600),
            "--record-dir" => a.record_dir = Some(val()?),
            "--record-audio" => a.record_audio = Some(val()?),
            "--no-audio" => a.no_audio = true,
            "--audio-input" => a.audio_input = Some(val()?),
            "--audio-quantum" => a.audio_quantum = Some(val()?.parse()?),
            "--restart-every" => a.restart_every = Some(val()?.parse()?),
            "--pace" => a.pace = val()? != "off",
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            _ => bail!("unknown argument {arg}\n{HELP}"),
        }
    }
    Ok(a)
}

/// A frame uploaded to the GPU and waiting for its presentation time.
struct Queued {
    slot: usize,
    sequence: u32,
    generation: u64,
    t_capture: u64,
    t_dequeue: u64,
    t_take: u64,
    /// Present at (monotonic ns).
    due: u64,
}

#[derive(Debug)]
enum UserEvent {
    Frame,
}

struct Measuring {
    sweep: calibrate::Sweep,
    game: String,
    /// Capture generation it started in (a renegotiation spoils it).
    generation: Option<u64>,
    /// Capture was released before it started: leave it released.
    was_released: bool,
}

struct App {
    args: Args,
    instance: wgpu::Instance,
    source: Option<Box<dyn capture::CaptureSource>>,
    source_desc: String,
    mailbox: Arc<Mailbox>,
    capture_thread: Option<std::thread::JoinHandle<Result<()>>>,
    renderer: Option<render::Renderer>,
    feedback: Option<feedback::PresentFeedback>,
    feedback_desc: String,
    pacer: pacing::Pacer,
    #[cfg(target_os = "linux")]
    driver_hdr: hdrmode::DriverHdr,
    /// Why HDR output isn't happening, for the menu.
    hdr_note: Option<String>,
    /// LOOKINGLASS_TEST_FREEZE_AT=secs: keep showing the frame uploaded at
    /// that time (for comparing scaling modes on an identical picture).
    freeze_at: Option<f64>,
    last_slot: usize,
    /// Shader preset last handed to the renderer (avoid reloading a failing one).
    shader_tried: Option<std::path::PathBuf>,
    shader_index: Arc<Vec<(String, Vec<String>)>>,
    /// Snap the window to the picture's aspect at this time (debounced after
    /// resizes so a user's drag isn't fought mid-way).
    snap_at: Option<u64>,
    /// Frames waiting to be presented (A/V sync mode holds ~3 here).
    queue: std::collections::VecDeque<Queued>,
    /// Current A/V sync presentation delay after capture (ns).
    sync_delay_ns: u64,
    /// Recording start waiting for the first YUYV frame to be shown.
    start_rec_after: Option<overlay::MenuAction>,
    /// Alt pressed with no other key since: releasing it toggles the menu bar.
    alt_alone: bool,
    /// (fullscreen, monitor) the pacer last learned on.
    pacer_state: Option<(bool, Option<String>)>,
    stats: stats::Stats,
    /// Switch 2 controller bridge stats for the performance overlay.
    controller: std::cell::RefCell<controller::ControllerReader>,
    /// Pop-out windows (Controllers, Key map).
    panels: Vec<panel::PanelWindow>,
    /// Game control lists (Key map window).
    control_lists: Arc<Vec<controls::List>>,
    /// Stick measurement running (Controls).
    measuring: Option<Measuring>,
    /// Its result, shown over the picture until a time (ns).
    measure_note: Option<(String, u64)>,
    /// When Enter last sent the wake signal (ns).
    wake_sent: Option<u64>,
    /// The console is paired but not connected, with this window focused,
    /// since then (ns): the "Press Enter" hint shows for a while.
    waiting_since: Option<u64>,
    /// Banner text last drawn (to repaint on changes when no video arrives).
    banner_text: Option<String>,
    /// The main window has keyboard focus (keyboard/mouse capture follows it).
    focused: bool,
    /// Pointer hidden because keyboard/mouse are captured.
    kbm_cursor_hidden: bool,
    last_focus_sent: Option<(bool, std::time::Instant)>,
    /// Last options sent to the bridge service: (client generation, JSON).
    pad_sent: Option<(u64, String)>,
    fb_buf: Vec<(usize, feedback::Feedback)>,
    last_format: Option<FrameFormat>,
    start_ns: u64,
    last_live_ns: u64,
    last_live_idx: usize,
    last_present_ns: u64,
    last_forced_ns: u64,
    dumped: bool,
    fatal: Option<anyhow::Error>,
    overlay: Option<overlay::Overlay>,
    /// Last window size while not fullscreen ("Windowed" restores it).
    windowed_size: Option<PhysicalSize<u32>>,
    /// Size we asked for; re-asserted once if the compositor's
    /// leave-fullscreen configure overrides it.
    pending_size: Option<PhysicalSize<u32>>,
    last_cursor_move_ns: u64,
    cursor_hidden: bool,
    /// Fullscreen target waiting for the leave-fullscreen step to finish
    /// (compositors ignore an output change on an already-fullscreen window).
    pending_fullscreen: Option<(Option<winit::monitor::MonitorHandle>, u64)>,
    #[cfg(target_os = "linux")]
    recorder: Option<record::Recorder>,
    /// Record/replay start waiting for the card to come up in YUYV.
    pending_rec: Option<(overlay::MenuAction, u64)>,
    card_name: String,
    mods: winit::keyboard::ModifiersState,
    audio: Option<audio::Audio>,
    /// Capture device in use.
    device: String,
    proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    /// (video, audio inputs, audio outputs), refreshed in the background.
    device_lists: Arc<Mutex<(Vec<(String, String)>, Vec<(String, String)>, Vec<(String, String)>)>>,
    audio_note: Option<String>,
    settings: settings::Settings,
    /// Windowed start: move the window to this display once it's on screen.
    pending_place: Option<String>,
    /// Centre the window (content-first) once it has left fullscreen or been
    /// resized: (deadline ns, give-up ns).
    pending_center: Option<(u64, u64)>,
    /// Pointer position in the window (physical px), None when outside.
    cursor_px: Option<(f64, f64)>,
    /// Volume bar shown briefly after a wheel/key volume change.
    bar_flash_until_ns: u64,
    /// When settings last changed and haven't been saved yet.
    settings_dirty_ns: Option<u64>,
    /// LOOKINGLASS_TEST_INPUT="secs kind x y; ..." (kind r/l/m): scripted
    /// pointer input for testing the menu without a mouse.
    test_input: Vec<(f64, char, f32, f32)>,
    /// LOOKINGLASS_TEST_ACTIONS="secs action; ..." (start_recording,
    /// stop_recording, start_replay, save_replay, stop_replay, yuyv, bgr3,
    /// windowed_720, windowed_restore, fullscreen, center).
    test_actions: Vec<(f64, String)>,
}

impl App {
    fn monitor(&self, el: &ActiveEventLoop) -> Option<winit::monitor::MonitorHandle> {
        let name = self.args.monitor.as_deref()?;
        let m = el.available_monitors().find(|m| m.name().as_deref() == Some(name));
        if m.is_none() {
            let names: Vec<_> = el.available_monitors().filter_map(|m| m.name()).collect();
            log::warn!("monitor {name} not found (have {names:?})");
        }
        m
    }

    fn spawn_capture(&mut self, source: Box<dyn capture::CaptureSource>) -> Result<()> {
        let mb = self.mailbox.clone();
        self.capture_thread = Some(
            std::thread::Builder::new()
                .name("capture".into())
                .spawn(move || {
                    let r = source.run(mb.clone());
                    if let Err(e) = &r {
                        log::error!("capture thread: {e:#}");
                    }
                    r
                })?,
        );
        Ok(())
    }

    /// Re-scan capture and audio devices in the background (for the menu).
    fn refresh_device_lists(&self) {
        let lists = self.device_lists.clone();
        std::thread::spawn(move || {
            let video = capture::list_devices();
            let (ins, outs) = audio::list_devices();
            log::debug!("devices: video {video:?}; audio in {ins:?}; audio out {outs:?}");
            *lists.lock().unwrap() = (video, ins, outs);
        });
    }

    fn device_menu(&self) -> overlay::DeviceMenu {
        let (video, audio_in, audio_out) = self.device_lists.lock().unwrap().clone();
        let audio_in_choice = self.settings.get::<String>("audio_input").filter(|v| v != "auto");
        let audio_out_choice = self.settings.get::<String>("audio_output").filter(|v| v != "default");
        overlay::DeviceMenu {
            video,
            video_current: self.device.clone(),
            audio_in,
            audio_in_choice: if self.args.no_audio { Some("off".into()) } else { audio_in_choice },
            audio_out,
            audio_out_choice,
            card_name: self.card_name.clone(),
        }
    }

    /// (Re)start game audio from the current settings.
    fn start_audio(&mut self) {
        self.audio = None;
        self.audio_note = None;
        if self.args.no_audio {
            return;
        }
        let input = self
            .args
            .audio_input
            .clone()
            .or_else(|| self.settings.get::<String>("audio_input"))
            .filter(|v| v != "auto");
        if input.as_deref() == Some("off") {
            log::info!("audio: off (Devices > Audio input)");
            return;
        }
        let output = self.settings.get::<String>("audio_output").filter(|v| v != "default");
        match audio::Audio::start(audio::Settings {
            input,
            output,
            card_name: self.card_name.clone(),
            quantum: self.audio_quantum(),
            volume: self.settings.get("volume").unwrap_or(0.8),
            muted: self.settings.get("muted").unwrap_or(false),
        }) {
            Ok(a) => self.audio = Some(a),
            Err(e) => {
                log::warn!("audio disabled: {e:#}");
                self.audio_note = Some(format!("No audio: {e:#}"));
            }
        }
        #[cfg(target_os = "linux")]
        if self.audio.is_some()
            && std::process::Command::new("systemctl")
                .args(["--user", "is-active", "--quiet", "switch2-audio"])
                .status()
                .is_ok_and(|s| s.success())
        {
            let n = "switch2-audio is also playing the card: audio is doubled. \
                     Turn it off: systemctl --user disable --now switch2-audio";
            log::warn!("{n}");
            self.audio_note = Some(n.into());
        }
    }

    /// Switch to another capture device while running.
    fn switch_video(&mut self, path: String) {
        let source = match capture::open(&path) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("can't open {path}: {e:#}");
                *self.mailbox.format_note.lock().unwrap() = Some(format!("can't open {path}: {e:#}"));
                return;
            }
        };
        log::info!("switching capture to {}", source.describe());
        #[cfg(target_os = "linux")]
        if let Some(r) = &mut self.recorder {
            r.shutdown();
        }
        self.mailbox.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.capture_thread.take() {
            let _ = t.join();
        }
        let proxy = self.proxy.clone();
        self.mailbox = Mailbox::new(Box::new(move || {
            let _ = proxy.lock().unwrap().send_event(UserEvent::Frame);
        }));
        self.device = path;
        self.card_name = source.card_name();
        self.source_desc = source.describe();
        self.last_format = None;
        if let Err(e) = self.spawn_capture(source) {
            log::error!("capture thread: {e:#}");
        }
        if let Some(w) = self.window() {
            w.set_title(&self.title());
        }
        #[cfg(target_os = "linux")]
        {
            let dir = self.args.record_dir.clone().map(std::path::PathBuf::from).unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Videos/LookinGlass")
            });
            self.recorder = Some(record::Recorder::new(record::Settings {
                device: self.device.clone(),
                card_name: self.card_name.clone(),
                dir,
                replay_secs: self.args.replay_secs,
                audio: self.args.record_audio.clone(),
            }));
        }
        // Card audio follows the card unless a specific input was chosen.
        if self.settings.get::<String>("audio_input").filter(|v| v != "auto").is_none() {
            self.start_audio();
        }
    }

    fn show_panel(&mut self, el: &ActiveEventLoop, kind: panel::PanelKind, show: bool) {
        if !show {
            self.panels.retain(|p| p.kind != kind);
            return;
        }
        if let Some(p) = self.panels.iter().find(|p| p.kind == kind) {
            p.window.focus_window();
            return;
        }
        if let Some(r) = &self.renderer {
            match panel::PanelWindow::open(kind, el, &self.instance, r.gpu(), r.device()) {
                Ok(p) => self.panels.push(p),
                Err(e) => log::warn!("{e:#}"),
            }
        }
    }

    /// An event for a pop-out window.
    fn panel_event(&mut self, el: &ActiveEventLoop, i: usize, ev: WindowEvent) {
        if matches!(ev, WindowEvent::RedrawRequested) {
            let info = self.input_info();
            let actions = match (self.panels.get_mut(i), self.renderer.as_ref()) {
                (Some(p), Some(r)) => p.paint(r.device(), r.queue(), &info),
                _ => Vec::new(),
            };
            for a in actions {
                self.apply(el, a);
            }
            return;
        }
        let closed = match (self.panels.get_mut(i), self.renderer.as_ref()) {
            (Some(p), Some(r)) => p.on_event(r.device(), &ev),
            _ => false,
        };
        if closed {
            self.panels.remove(i);
        }
    }

    /// Tell the bridge whether LookinGlass is focused (keyboard/mouse capture
    /// follows it, like a PC game). Repeated every second as a heartbeat: if
    /// LookinGlass stops, the service releases the devices.
    fn send_focus(&mut self, now: bool) {
        let due = now || self.last_focus_sent.is_none_or(|(f, t)| f != self.focused || t.elapsed().as_secs_f32() > 1.0);
        if !due {
            return;
        }
        if let Some(c) = self.pad() {
            if c.send(serde_json::json!({ "cmd": "focus", "focused": self.focused })) {
                self.last_focus_sent = Some((self.focused, std::time::Instant::now()));
            }
        }
    }

    /// The controller bridge service client, if this build talks to one.
    fn pad(&self) -> Option<controller::PadClient> {
        self.controller.borrow().client.clone()
    }

    fn pad_cmd(&self, cmd: &str) {
        if let Some(c) = self.pad() {
            if !c.send(serde_json::json!({ "cmd": cmd })) {
                log::warn!("controller bridge: '{cmd}' not sent (service not running?)");
            }
        }
    }

    /// Game profile in use (Controls ▸ Game).
    fn game(&self) -> String {
        self.settings.get::<String>("game").filter(|g| !g.is_empty() && self.games().contains(g)).unwrap_or_else(|| "Default".into())
    }

    fn games(&self) -> Vec<String> {
        let mut v = vec!["Default".to_string()];
        if let Some(list) = self.settings.get::<String>("games") {
            v.extend(list.split('|').map(str::trim).filter(|g| !g.is_empty() && *g != "Default").map(String::from));
        }
        v
    }

    /// A game-profile setting: this game's, else Default's, else the value an
    /// older version stored per source profile.
    fn gget<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        let g = self.game();
        self.settings
            .get(&format!("g:{g}:{key}"))
            .or_else(|| self.settings.get(&format!("g:Default:{key}")))
            .or_else(|| self.pget(key))
    }

    /// This game's measured stick response. Not inherited from another game.
    fn stick_response(&self) -> Option<response::Response> {
        response::Response::decode(&self.settings.get::<String>(&format!("g:{}:stick_response", self.game()))?)
    }

    fn start_measuring(&mut self) {
        let Some(st) = self.pad().and_then(|c| c.stats()) else {
            return self.note_measure("The bridge service isn't responding".into());
        };
        let why = if self.measuring.is_some() {
            Some("Already measuring")
        } else if !st.connected {
            Some("Connect to the console first (Controls > Send to console)")
        } else if !st.kbm.calibrate {
            Some("Needs the updated bridge service: run ./install.sh --service")
        } else if self.last_format.is_none() {
            Some("No picture to measure")
        } else {
            None
        };
        if let Some(w) = why {
            self.note_measure(w.into());
            return;
        }
        log::info!("measuring the stick response of {}", self.game());
        self.measure_note = None;
        // The keyboard stays with LookinGlass, so Esc cancels.
        self.pad_cmd("release");
        self.measuring = Some(Measuring { sweep: Default::default(), game: self.game(), generation: None, was_released: st.kbm.released });
    }

    fn note_measure(&mut self, text: String) {
        log::info!("stick measurement: {text}");
        self.measure_note = Some((text, now_ns() + 12_000_000_000));
    }

    /// Let go of the stick and leave measuring mode.
    fn end_measuring(&mut self) -> Option<Measuring> {
        let m = self.measuring.take()?;
        self.pad_cmd("stick");
        if !m.was_released {
            self.pad_cmd("capture");
        }
        // Kept for looking into bad results.
        if let Some(p) = summary_path() {
            let name: String = m.game.chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
            let p = p.with_file_name(format!("stick-{name}.txt"));
            if let Err(e) = p.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&p, m.sweep.log())) {
                log::warn!("can't write {}: {e}", p.display());
            }
        }
        Some(m)
    }

    fn cancel_measuring(&mut self, why: &str) {
        if self.end_measuring().is_some() {
            self.note_measure(format!("Stick measurement stopped: {why}"));
        }
    }

    /// One captured frame for the running measurement.
    fn measure_frame(&mut self, f: &capture::Frame) {
        let game = self.game();
        let connected = self.pad().and_then(|c| c.stats()).is_some_and(|s| s.connected);
        let Some(m) = self.measuring.as_mut() else { return };
        if !connected {
            return self.cancel_measuring("the console disconnected");
        }
        if m.game != game {
            return self.cancel_measuring("the game profile changed");
        }
        if *m.generation.get_or_insert(f.generation) != f.generation {
            return self.cancel_measuring("the capture restarted");
        }
        let Some(g) = calibrate::Gray::from_frame(f) else {
            return self.cancel_measuring("the picture is too small");
        };
        match m.sweep.frame(g, f.t_capture as f64 / 1e9) {
            calibrate::Step::Wait => {}
            calibrate::Step::Hold((x, y), ms) => {
                let sent = self.pad().is_some_and(|c| c.send(serde_json::json!({ "cmd": "stick", "x": x, "y": y, "ms": ms })));
                if !sent {
                    self.cancel_measuring("the bridge service went away");
                }
            }
            calibrate::Step::Done(r) => {
                let shape = match (&r, self.end_measuring()) {
                    (Ok(r), Some(m)) => m.sweep.shape_known(r),
                    _ => false,
                };
                match r {
                    Ok(r) => {
                        self.settings.set(&format!("g:{game}:stick_response"), r.encode());
                        self.settings.save();
                        self.note_measure(format!(
                            "Stick response measured for {game}: dead zone {:.0}%, full speed from {:.0}%{}. Saved; the mouse uses it now.",
                            r.deadzone() * 100.0,
                            r.full_at() * 100.0,
                            if shape {
                                format!(", vertical speed {:.0}%, {}", r.y * 100.0, if r.axial { "separate axes" } else { "round" })
                            } else {
                                "; vertical and diagonal couldn't be measured".into()
                            }
                        ));
                    }
                    Err(e) => self.note_measure(format!("{e}. Nothing was changed.")),
                }
            }
        }
    }

    /// Message over the picture while measuring (with its progress) or after.
    fn banner(&mut self) -> Option<(String, Option<f32>)> {
        if let Some(m) = &self.measuring {
            return Some((
                format!("Measuring the stick response ({:.0}% tilt). Don't touch the controller; Esc cancels.", m.sweep.stick().0.hypot(m.sweep.stick().1) * 100.0),
                Some(m.sweep.progress()),
            ));
        }
        let now = now_ns();
        if self.measure_note.as_ref().is_some_and(|n| now > n.1) {
            self.measure_note = None;
        }
        if let Some(n) = &self.measure_note {
            return Some((n.0.clone(), None));
        }
        let st = self.pad().and_then(|c| c.stats())?;
        if st.state != "waiting" || !self.focused {
            self.waiting_since = None;
            if st.state == "connected" {
                self.wake_sent = None;
            }
            return None;
        }
        let since = *self.waiting_since.get_or_insert(now);
        match self.wake_sent {
            // The service sends the wake signal for 10 s.
            Some(t) if now - t < 10_000_000_000 => Some(("Waking the Switch 2…".into(), None)),
            _ if now - since < 15_000_000_000 => Some(("Press Enter to wake or connect the Switch 2".into(), None)),
            _ => None,
        }
    }

    /// Enter while the console isn't connected: wake / connect it, like
    /// pressing a controller button (switching sending on if it's off).
    fn wake_console(&mut self) {
        let Some(st) = self.pad().and_then(|c| c.stats()) else { return };
        match wake_commands(&st) {
            Ok(cmds) => {
                for c in cmds {
                    self.pad_cmd(c);
                }
                if !cmds.is_empty() {
                    self.wake_sent = Some(now_ns());
                    // If it doesn't answer, the hint comes back.
                    self.waiting_since = None;
                }
            }
            Err(why) => self.measure_note = Some((why.into(), now_ns() + 6_000_000_000)),
        }
    }

    /// Control list of this game: the chosen one ("none" = no list), else one
    /// that fits the game's name. Not inherited from another game.
    fn controls_id(&self) -> String {
        let g = self.game();
        self.settings
            .get::<String>(&format!("g:{g}:controls"))
            .or_else(|| controls::for_game(&self.control_lists, &g).map(|l| l.id.clone()))
            .unwrap_or_else(|| "none".into())
    }

    fn gset(&mut self, key: &str, value: impl ToString) {
        let g = self.game();
        self.settings.set(&format!("g:{g}:{key}"), value);
        self.settings.save();
    }

    /// Input menu state: service stats plus this game's settings.
    fn input_info(&self) -> overlay::InputInfo {
        let c = self.pad();
        overlay::InputInfo {
            available: c.as_ref().is_some_and(|c| c.available()),
            stats: c.as_ref().and_then(|c| c.stats()),
            gyro: self.gget("gyro").unwrap_or(true),
            gyro_gain: self.gget("gyro_gain").unwrap_or(1.0),
            invert_pitch: self.gget("gyro_invert_pitch").unwrap_or(false),
            invert_yaw: self.gget("gyro_invert_yaw").unwrap_or(false),
            swap_ab: self.gget("swap_ab").unwrap_or(false),
            game: self.game(),
            games: self.games(),
            kbm: self.gget("kbm").unwrap_or(false),
            mouse_mode: self.gget("mouse_mode").unwrap_or_else(|| "hybrid".into()),
            aim_button: self.gget("aim_button").unwrap_or_else(|| "ZL".into()),
            mouse_stick_sens: self.gget("mouse_stick_sens2").unwrap_or(0.25),
            mouse_deadzone: self.gget("mouse_deadzone").unwrap_or(0.15),
            mouse_gyro_sens: self.gget("mouse_gyro_sens").unwrap_or(0.05),
            mouse_invert_y: self.gget("mouse_invert_y").unwrap_or(false),
            mouse_curve: self.gget("mouse_game_curve").unwrap_or(1.0),
            mouse_catchup_ms: self.gget("mouse_catchup_ms").unwrap_or(12.0),
            response: self.stick_response(),
            mouse_max_owed: self.gget("mouse_max_owed").unwrap_or(0.5),
            controls: self.controls_id(),
            names: self.settings.get::<String>(&format!("g:{}:names", self.game())).map_or_else(Default::default, |n| controls::decode_names(&n)),
            control_lists: self.control_lists.clone(),
            keymap_open: self.settings.get("keymap_open").unwrap_or(false),
            keymap_opacity: self.settings.get("keymap_opacity").unwrap_or(0.75),
            keymap_pos: self.settings.get::<String>("keymap_pos").and_then(|p| {
                let (x, y) = p.split_once(',')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            }),
            bindings: self.gget::<String>("bindings").map_or_else(keymap::defaults, |b| keymap::decode(&b)),
        }
    }

    /// Send this profile's motion/button settings whenever they change or the
    /// service (re)connects.
    fn sync_pad_options(&mut self) {
        let Some(c) = self.pad() else { return };
        if !c.available() {
            return;
        }
        let i = self.input_info();
        let opts = serde_json::json!({
            "cmd": "options",
            "motion": i.gyro,
            "gyro_gain": i.gyro_gain,
            "invert_pitch": i.invert_pitch,
            "invert_yaw": i.invert_yaw,
            "swap_ab": i.swap_ab,
        });
        let kbm = serde_json::json!({
            "cmd": "kbm",
            "enabled": i.kbm,
            "mouse": i.mouse_mode,
            "aim_button": i.aim_button,
            "stick_sens": i.mouse_stick_sens,
            "stick_deadzone": i.mouse_deadzone,
            "gyro_sens": i.mouse_gyro_sens,
            "invert_y": i.mouse_invert_y,
            "stick_curve": i.mouse_curve,
            "stick_catchup_ms": i.mouse_catchup_ms,
            "stick_max_owed": i.mouse_max_owed,
            "stick_response": i.response.as_ref().map_or_else(String::new, |r| r.encode()),
            "bindings": keymap::encode(&i.bindings),
        });
        let key = (c.generation(), format!("{opts}{kbm}"));
        if self.pad_sent.as_ref() != Some(&key) && c.send(opts) && c.send(kbm) {
            self.pad_sent = Some(key);
        }
    }

    /// Settings ▸ Performance overlay (older settings stored a perf_overlay on/off).
    fn perf_level(&self) -> overlay::OverlayLevel {
        match self.settings.get::<String>("perf_level").as_deref().and_then(overlay::OverlayLevel::parse) {
            Some(l) => l,
            None if self.settings.get::<bool>("perf_overlay").unwrap_or(false) => overlay::OverlayLevel::Full,
            None => overlay::OverlayLevel::Off,
        }
    }

    /// Settings ▸ Controller overlay (shown while the controller bridge runs).
    fn controller_level(&self) -> overlay::OverlayLevel {
        self.settings
            .get::<String>("controller_overlay")
            .as_deref()
            .and_then(overlay::OverlayLevel::parse)
            .unwrap_or(overlay::OverlayLevel::Text)
    }

    fn set_overlay_levels(&mut self, perf: Option<overlay::OverlayLevel>, controller: Option<overlay::OverlayLevel>) {
        if let Some(l) = perf {
            self.settings.set("perf_level", l.as_str());
        }
        if let Some(l) = controller {
            self.settings.set("controller_overlay", l.as_str());
        }
        self.settings.save();
        let visible = self.perf_level() != overlay::OverlayLevel::Off || self.controller_level() != overlay::OverlayLevel::Off;
        if let Some(o) = self.overlay.as_mut() {
            o.set_perf_visible(visible);
        }
    }

    /// Rolling numbers and series for the performance overlay (last ~5 s).
    fn perf_data(&self) -> overlay::PerfData {
        const WINDOW: usize = 300;
        let recs = &self.stats.records;
        let r = &recs[recs.len().saturating_sub(WINDOW)..];
        let ms = |ns: i64| ns as f32 / 1e6;
        let latency: Vec<f32> = r.iter().filter_map(|x| x.t_shown.map(|t| ms(t as i64 - x.t_capture as i64))).collect();
        let app: Vec<f32> = r
            .iter()
            .filter(|x| x.t_shown.is_some())
            .map(|x| ms(x.t_present as i64 - x.t_dequeue as i64 - x.held_ns as i64 - x.sync_ns as i64))
            .collect();
        // Audio latency for the same frames (NaN when there's no audio).
        let audio: Vec<f32> = r.iter().filter(|x| x.t_shown.is_some()).map(|x| x.audio_ms).collect();
        let interval: Vec<f32> = r
            .windows(2)
            .filter(|w| w[0].generation == w[1].generation && w[1].sequence == w[0].sequence.wrapping_add(1))
            .filter_map(|w| Some(ms(w[1].t_shown? as i64 - w[0].t_shown? as i64)))
            .collect();
        let pct = |v: &[f32], q: f32| -> f32 {
            if v.is_empty() {
                return f32::NAN;
            }
            let mut s = v.to_vec();
            s.sort_by(|a, b| a.partial_cmp(b).unwrap());
            s[((s.len() - 1) as f32 * q).round() as usize]
        };
        let nominal = self.last_format.filter(|f| f.rate_mhz > 0).map_or(16.667, |f| 1e6 / f.rate_mhz as f32);
        let now = now_ns();
        let fps = recs.iter().rev().take_while(|x| now.saturating_sub(x.t_present) < 1_000_000_000).count();
        let mean = if interval.is_empty() { 0.0 } else { interval.iter().sum::<f32>() / interval.len() as f32 };
        let sd = (interval.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / interval.len().max(1) as f32).sqrt();
        let off = interval.iter().filter(|v| (*v - nominal).abs() > 2.0).count();
        let c = &self.mailbox.counters;
        let mut rows = vec![
            (
                "Source".to_string(),
                self.last_format
                    .map(|f| format!("{}x{} {} @ {:.2} Hz", f.width, f.height, f.pixel.name(), f.rate_mhz as f64 / 1000.0))
                    .unwrap_or_else(|| "-".into()),
            ),
            (
                "Display".to_string(),
                format!(
                    "{fps} fps · {}{}",
                    self.pacer.mode_str(),
                    self.window().is_some_and(|w| w.fullscreen().is_some()).then_some(" · fullscreen").unwrap_or("")
                ),
            ),
            (
                "Capture to screen".to_string(),
                format!("p50 {:.2} · p99 {:.2} ms", pct(&latency, 0.5), pct(&latency, 0.99)),
            ),
            ("LookinGlass share".to_string(), format!("p50 {:.2} · p99 {:.2} ms", pct(&app, 0.5), pct(&app, 0.99))),
            ("Frame pacing".to_string(), format!("sd {sd:.2} ms · {off} off-beat / {}", interval.len())),
            (
                "Dropped".to_string(),
                format!(
                    "{} superseded · {} gaps",
                    c.superseded.load(Ordering::Relaxed),
                    c.seq_gaps.load(Ordering::Relaxed)
                ),
            ),
        ];
        rows.push((
            "Audio".to_string(),
            match &self.audio {
                Some(a) => format!(
                    "~{:.0} ms · {} underruns",
                    a.shared.latency_us.load(Ordering::Relaxed) as f64 / 1000.0,
                    a.shared.underruns.load(Ordering::Relaxed)
                ),
                None => "off".into(),
            },
        ));
        // A/V sync: how far audio trails the picture (positive = audio late).
        let audio_ok: Vec<f32> = audio.iter().copied().filter(|v| v.is_finite()).collect();
        let sync_ms = (!audio_ok.is_empty() && !latency.is_empty())
            .then(|| pct(&audio_ok, 0.5) - pct(&latency, 0.5));
        rows.push(("Profile".to_string(), self.profile()));
        rows.push((
            "Scaling".to_string(),
            match (self.upscaler(), self.renderer.as_ref().is_some_and(|r| r.fsr_active())) {
                (render::Upscaler::Fsr, true) => format!("FSR 1 (sharpness {:.0}%)", (1.0 - self.sharpness() / 2.0) * 100.0),
                (render::Upscaler::Fsr, false) => "FSR 1 (idle: not enlarging)".to_string(),
                (render::Upscaler::Smooth, _) => "smooth".to_string(),
                (render::Upscaler::Pixel, _) => "pixel".to_string(),
                (render::Upscaler::Shader, _) => match self.renderer.as_ref().is_some_and(|r| r.shader_loaded()) {
                    true => format!("shader: {}", self.pget::<String>("shader_preset").unwrap_or_default()),
                    false => "shader (not loaded)".to_string(),
                },
            },
        ));
        rows.push((
            "Output".to_string(),
            match (self.renderer.as_ref().is_some_and(|r| r.hdr_out()), self.last_format.is_some_and(|f| f.hdr)) {
                (true, _) => "HDR10 (PQ, BT.2020) passthrough".to_string(),
                (false, true) => "SDR (HDR source tonemapped on the GPU)".to_string(),
                _ => "SDR".to_string(),
            },
        ));
        rows.push((
            "A/V mode".to_string(),
            if self.av_sync() {
                format!("force A/V sync · picture held {:.0} ms", self.sync_delay_ns as f64 / 1e6)
            } else {
                "prioritize low latency".to_string()
            },
        ));
        if let Some(d) = sync_ms {
            rows.push((
                "A/V sync".to_string(),
                format!(
                    "audio {:.0} ms {} · {}",
                    d.abs(),
                    if d >= 0.0 { "behind" } else { "ahead" },
                    overlay::sync_verdict(d).0
                ),
            ));
        }
        let controller = self.controller.borrow_mut().get();
        overlay::PerfData {
            latency,
            app,
            interval,
            nominal,
            rows,
            audio,
            sync_ms,
            controller,
            fps,
            level: self.perf_level(),
            controller_level: self.controller_level(),
        }
    }

    /// Audio frames per cycle: command line, else Sound ▸ Audio buffer,
    /// else 128 (2.7 ms; 0 underruns in 2×60 s, 1 in 90 s here).
    fn audio_quantum(&self) -> u32 {
        self.args.audio_quantum.or_else(|| self.pget("audio_quantum")).unwrap_or(128)
    }

    /// Active source profile ("Default" uses the plain setting keys).
    fn profile(&self) -> String {
        self.settings.get::<String>("profile").filter(|p| !p.is_empty()).unwrap_or_else(|| "Default".into())
    }

    fn profiles(&self) -> Vec<String> {
        let mut v = vec!["Default".to_string()];
        if let Some(list) = self.settings.get::<String>("profiles") {
            v.extend(list.split('|').map(str::trim).filter(|p| !p.is_empty() && *p != "Default").map(String::from));
        }
        v
    }

    /// A per-profile setting: the profile's own value, else Default's.
    fn pget<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        let p = self.profile();
        if p != "Default" {
            if let Some(v) = self.settings.get(&format!("p:{p}:{key}")) {
                return Some(v);
            }
        }
        self.settings.get(key)
    }

    fn pset(&mut self, key: &str, value: impl ToString) {
        let p = self.profile();
        let k = if p == "Default" { key.to_string() } else { format!("p:{p}:{key}") };
        self.settings.set(&k, value);
        self.settings.save();
    }

    /// Switch source profile and apply everything it changes.
    fn set_profile(&mut self, name: &str) {
        let before_q = self.audio_quantum();
        self.settings.set("profile", name);
        self.settings.save();
        log::info!("source profile: {name}");
        self.apply_driver_hdr();
        self.sync_hdr_output();
        if self.audio_quantum() != before_q {
            self.start_audio();
        }
        self.sync_delay_ns = 0;
        if let Some(w) = self.window() {
            w.set_title(&self.title());
        }
    }

    fn title(&self) -> String {
        let p = self.profile();
        if p == "Default" { format!("LookinGlass — {}", self.device) } else { format!("LookinGlass — {p}") }
    }

    /// Where RetroArch slang shaders live (git clone of libretro/slang-shaders).
    fn shaders_dir() -> std::path::PathBuf {
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
        base.join("lookinglass/slang-shaders")
    }

    /// Category → preset paths (relative to shaders_dir), sorted.
    fn index_shaders() -> Vec<(String, Vec<String>)> {
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else if p.extension().is_some_and(|x| x == "slangp") {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_string_lossy().into_owned());
                    }
                }
            }
        }
        let root = Self::shaders_dir();
        let mut cats = Vec::new();
        let Ok(rd) = std::fs::read_dir(&root) else { return cats };
        let mut dirs: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect();
        dirs.sort();
        for d in dirs {
            let mut v = Vec::new();
            walk(&d, &root, &mut v);
            if !v.is_empty() {
                v.sort();
                cats.push((d.file_name().unwrap().to_string_lossy().into_owned(), v));
            }
        }
        cats
    }

    fn upscaler(&self) -> render::Upscaler {
        self.pget::<String>("upscaler").and_then(|v| render::Upscaler::parse(&v)).unwrap_or(render::Upscaler::Smooth)
    }

    /// RCAS sharpening in stops (0 = strongest, 2 = gentle); AMD default 0.2.
    fn sharpness(&self) -> f32 {
        self.pget::<f32>("sharpness").unwrap_or(0.2)
    }

    fn hdr_setting(&self) -> bool {
        self.pget::<bool>("hdr_output").unwrap_or(true)
    }

    /// Put the card in the mode the HDR setting needs: HDR10 passthrough
    /// when HDR output is on, its original (tonemapping) mode otherwise.
    /// Restarts capture so the new colorimetry is picked up.
    fn apply_driver_hdr(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let want = self.hdr_setting();
            if want == self.driver_hdr.passthrough {
                self.hdr_note = None;
                return;
            }
            if !self.driver_hdr.writable() {
                if want {
                    self.hdr_note = Some(
                        "LookinGlass can't switch the card to HDR passthrough yet: install \
                         packaging/99-lookinglass-hdr.rules (see README)"
                            .into(),
                    );
                }
                return;
            }
            match self.driver_hdr.set_passthrough(want) {
                Ok(()) => {
                    self.hdr_note = None;
                    self.mailbox.force_renegotiate.store(true, Ordering::Relaxed);
                }
                Err(e) => self.hdr_note = Some(e),
            }
        }
    }

    /// Choose SDR or HDR10 output for the current source.
    fn sync_hdr_output(&mut self) {
        let src_hdr = self.last_format.is_some_and(|f| f.hdr);
        let want = self.hdr_setting() && src_hdr;
        if let Some(r) = self.renderer.as_mut() {
            if want && !r.hdr_supported() && self.hdr_note.is_none() {
                self.hdr_note = Some("This display path can't show HDR; tonemapping to SDR on the GPU".into());
            }
            if r.hdr_out() != want {
                r.set_hdr_out(want);
            }
        }
    }

    fn menu_bar_setting(&self) -> bool {
        self.settings.get::<bool>("menu_bar").unwrap_or(false)
    }

    /// Menu bar visible now: enabled, and the window isn't fullscreen.
    fn menu_bar_shown(&self) -> bool {
        self.menu_bar_setting() && self.window().is_some_and(|w| w.fullscreen().is_none())
    }

    /// Physical px the menu bar takes when shown.
    fn menu_bar_px(&self) -> u32 {
        self.overlay.as_ref().map_or(0, |o| o.menu_bar_px())
    }

    /// Keep the overlay and the renderer's reserved top rows in step with
    /// the menu bar's visibility.
    fn sync_menu_bar(&mut self) {
        let shown = self.menu_bar_shown();
        let px = if shown { self.menu_bar_px() } else { 0 };
        if let Some(o) = self.overlay.as_mut() {
            o.set_menubar_visible(shown);
        }
        if let Some(r) = self.renderer.as_mut() {
            r.set_top_inset(px);
        }
    }

    /// Toggle the menu bar, keeping the picture's size in windowed mode
    /// (the window grows or shrinks by the bar's height).
    fn toggle_menu_bar(&mut self) {
        let was = self.menu_bar_shown();
        let on = !self.menu_bar_setting();
        self.settings.set("menu_bar", on);
        self.settings.save();
        let now = self.menu_bar_shown();
        if was != now {
            if let Some(w) = self.window() {
                let sz = w.inner_size();
                let px = self.menu_bar_px();
                let h = if now { sz.height + px } else { sz.height.saturating_sub(px) };
                self.pending_size = Some(PhysicalSize::new(sz.width, h));
                self.request_size(PhysicalSize::new(sz.width, h));
            }
        }
        self.sync_menu_bar();
        log::info!("menu bar {}", if on { "on" } else { "off" });
    }

    /// Window size whose picture area matches the source aspect exactly, for
    /// window width `w` (plus the menu bar when it's shown). If that would
    /// not fit the display, fit the height instead.
    fn aspect_size(&self, w: u32) -> Option<PhysicalSize<u32>> {
        let f = self.last_format?;
        let win = self.window()?;
        let bar = if self.menu_bar_shown() { self.menu_bar_px() } else { 0 };
        let pic_h = |w: u32| ((w as u64 * f.height as u64 + f.width as u64 / 2) / f.width as u64) as u32;
        let mut size = PhysicalSize::new(w, pic_h(w) + bar);
        if let Some(m) = win.current_monitor() {
            let max_h = m.size().height.saturating_sub(80);
            if size.height > max_h && max_h > bar {
                let ph = max_h - bar;
                let w2 = ((ph as u64 * f.width as u64 + f.height as u64 / 2) / f.height as u64) as u32;
                size = PhysicalSize::new(w2, ph + bar);
            }
        }
        Some(size)
    }

    /// Make the window's picture area match the source aspect (no black
    /// bars). Skipped when maximized, since the compositor owns that size.
    fn snap_to_aspect(&mut self) {
        let Some(w) = self.window() else { return };
        if w.fullscreen().is_some() || w.is_maximized() {
            return;
        }
        let cur = w.inner_size();
        let Some(want) = self.aspect_size(cur.width) else { return };
        if cur.width.abs_diff(want.width) > 1 || cur.height.abs_diff(want.height) > 1 {
            log::info!("snapping window {}x{} -> {}x{} to the picture's aspect", cur.width, cur.height, want.width, want.height);
            self.pending_size = Some(want);
            self.request_size(want);
        }
    }

    fn launch_mode(&self) -> overlay::LaunchMode {
        self.settings
            .get::<String>("launch_mode")
            .and_then(|m| overlay::LaunchMode::parse(&m))
            .unwrap_or(overlay::LaunchMode::Fullscreen)
    }

    fn monitor_named(el: &ActiveEventLoop, name: &str) -> Option<winit::monitor::MonitorHandle> {
        el.available_monitors().find(|m| m.name().as_deref() == Some(name))
    }

    /// The main display: KDE's priority-1 output on Linux (Wayland has no
    /// "primary" for clients), winit's primary monitor elsewhere.
    fn main_monitor(el: &ActiveEventLoop) -> Option<winit::monitor::MonitorHandle> {
        if let Some(name) = main_display_name() {
            if let Some(m) = Self::monitor_named(el, &name) {
                return Some(m);
            }
        }
        el.primary_monitor().or_else(|| el.available_monitors().next())
    }

    fn set_fullscreen(&mut self, el: &ActiveEventLoop, on: bool) {
        let Some(r) = &self.renderer else { return };
        if on {
            let m = self.monitor(el).or_else(|| r.window.current_monitor());
            self.enter_fullscreen(m);
        } else {
            self.leave_fullscreen(self.windowed_size);
        }
    }

    fn window(&self) -> Option<Arc<Window>> {
        self.renderer.as_ref().map(|r| r.window.clone())
    }

    fn enter_fullscreen(&mut self, m: Option<winit::monitor::MonitorHandle>) {
        let Some(w) = self.window() else { return };
        if w.fullscreen().is_some() {
            let current = w.current_monitor().and_then(|c| c.name());
            let target = m.as_ref().and_then(|t| t.name());
            if target.is_none() || (current.is_some() && current == target) {
                return; // already fullscreen there
            }
            // Moving between outputs: leave fullscreen, re-enter on the
            // target once the compositor has unfullscreened us.
            log::debug!("fullscreen move {current:?} -> {target:?}");
            w.set_fullscreen(None);
            self.pending_fullscreen = Some((m, now_ns() + 150_000_000));
            return;
        }
        w.set_fullscreen(Some(Fullscreen::Borderless(m)));
    }

    fn finish_fullscreen_move(&mut self) {
        if let (Some((m, _)), Some(w)) = (self.pending_fullscreen.take(), self.window()) {
            w.set_fullscreen(Some(Fullscreen::Borderless(m)));
        }
    }

    /// Leave fullscreen (if needed), size the window to `size`, then centre
    /// it (KWin would otherwise put it back where it first placed it).
    fn leave_fullscreen(&mut self, size: Option<PhysicalSize<u32>>) {
        let Some(w) = self.window() else { return };
        if w.fullscreen().is_some() {
            w.set_fullscreen(None);
        }
        let now = now_ns();
        self.pending_center = Some((now + 150_000_000, now + 2_000_000_000));
        if let Some(sz) = size {
            self.pending_size = Some(sz);
            self.request_size(sz);
        }
        self.show_cursor();
    }

    /// Ask for a window size. Some backends (winit on Wayland) apply it at
    /// once and return the new size without a `Resized` event, so resize the
    /// swapchain right away in that case.
    fn request_size(&mut self, sz: PhysicalSize<u32>) {
        let Some(r) = self.renderer.as_mut() else { return };
        if let Some(now) = r.window.request_inner_size(sz) {
            log::debug!("resized to {}x{} (applied immediately)", now.width, now.height);
            r.resize(now.width, now.height);
            if self.pending_size == Some(now) {
                self.pending_size = None;
            }
            if r.window.fullscreen().is_none() {
                self.windowed_size = Some(now);
            }
        }
    }

    /// Centre the window on its display, video area first.
    fn center_window(&mut self) {
        let Some(w) = self.window() else { return };
        if w.fullscreen().is_some() {
            return;
        }
        #[cfg(target_os = "linux")]
        place::center(None);
        #[cfg(not(target_os = "linux"))]
        if let (Some(m), Ok(inner), Ok(outer)) = (w.current_monitor(), w.inner_position(), w.outer_position()) {
            let (mp, ms, is) = (m.position(), m.size(), w.inner_size());
            let x = mp.x + (ms.width as i32 - is.width as i32) / 2 - (inner.x - outer.x);
            let y = (mp.y + (ms.height as i32 - is.height as i32) / 2 - (inner.y - outer.y)).max(mp.y);
            w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
    }

    fn show_cursor(&mut self) {
        self.last_cursor_move_ns = now_ns();
        if self.cursor_hidden {
            if let Some(w) = self.window() {
                w.set_cursor_visible(true);
            }
            self.cursor_hidden = false;
        }
    }

    /// Run the menu UI if it has input or is open, and apply what was picked.
    fn run_overlay(&mut self, el: &ActiveEventLoop) {
        self.sync_menu_bar();
        self.sync_hdr_output();
        self.sync_pad_options();
        let (up, sharp) = (self.upscaler(), self.sharpness());
        let shader = (up == render::Upscaler::Shader)
            .then(|| self.pget::<String>("shader_preset"))
            .flatten()
            .map(|rel| Self::shaders_dir().join(rel));
        if let Some(r) = self.renderer.as_mut() {
            r.set_upscaler(up, sharp);
            // (Re)load only when the chosen preset changes, so a preset that
            // fails to compile isn't retried every frame.
            if self.shader_tried != shader {
                r.set_shader(shader.as_deref());
                self.shader_tried = shader;
            }
        }
        let banner = self.banner();
        self.banner_text = banner.as_ref().map(|b| b.0.clone());
        if let Some(o) = self.overlay.as_mut() {
            o.set_banner_visible(banner.is_some());
            o.set_keymap_open(self.settings.get("keymap_open").unwrap_or(false));
        }
        let Some(w) = self.window() else { return };
        if !self.overlay.as_ref().is_some_and(|o| o.wants_frame()) {
            return;
        }
        let sz = w.inner_size();
        let info = overlay::MenuInfo {
            fullscreen: w.fullscreen().is_some(),
            source: self.last_format.map(|f| (f.width, f.height)),
            window_inner: (sz.width, sz.height.saturating_sub(if self.menu_bar_shown() { self.menu_bar_px() } else { 0 })),
            pixel: self.last_format.map(|f| f.pixel),
            rec: self.rec_status(),
            rec_pending: self.pending_rec.is_some(),
            format_note: self.mailbox.format_note.lock().unwrap().clone(),
            volume: self.audio.as_ref().map(|a| (a.shared.volume(), a.shared.muted())),
            launch_mode: self.launch_mode(),
            perf: (self.perf_level() != overlay::OverlayLevel::Off || self.controller_level() != overlay::OverlayLevel::Off)
                .then(|| self.perf_data()),
            perf_level: self.perf_level(),
            controller_level: self.controller_level(),
            input: self.input_info(),
            banner,
            devices: self.device_menu(),
            menu_bar: self.menu_bar_shown(),
            hdr_setting: self.hdr_setting(),
            hdr_active: self.renderer.as_ref().is_some_and(|r| r.hdr_out()),
            hdr_note: self.hdr_note.clone(),
            av_sync: self.pget::<String>("av_mode").as_deref() == Some("sync"),
            upscaler: self.upscaler(),
            shader_preset: self.pget::<String>("shader_preset"),
            shader_index: self.shader_index.clone(),
            shader_error: self.renderer.as_ref().and_then(|r| r.shader_error.clone()),
            sharpness: self.sharpness(),
            profile: self.profile(),
            profiles: self.profiles(),
            audio_quantum: self.audio_quantum(),
            menu_bar_setting: self.menu_bar_setting(),
            main_display: main_display_name(),
            audio_note: self.audio_note.clone(),
        };
        let Some(o) = self.overlay.as_mut() else { return };
        for a in o.run(&w, &info) {
            log::info!("menu: {a:?}");
            self.apply(el, a);
        }
    }

    fn apply(&mut self, el: &ActiveEventLoop, a: overlay::MenuAction) {
        use overlay::MenuAction::*;
        let Some(w) = self.window() else { return };
        let fs = w.fullscreen().is_some();
        match a {
            FullscreenCurrent => self.enter_fullscreen(w.current_monitor()),
            FullscreenOn(i) => self.enter_fullscreen(w.available_monitors().nth(i)),
            WindowedRestore => self.leave_fullscreen(self.windowed_size),
            WindowedContent(cw, ch) => {
                // Content size: add the menu bar's rows if it will be shown.
                let bar = if self.menu_bar_setting() { self.menu_bar_px() } else { 0 };
                let sz = PhysicalSize::new(cw, ch + bar);
                self.windowed_size = Some(sz);
                self.leave_fullscreen(Some(sz));
            }
            ToggleFullscreen => self.set_fullscreen(el, !fs),
            RestartCapture => self.mailbox.force_renegotiate.store(true, Ordering::Relaxed),
            PrintStats => println!("{}", self.stats.summary(&self.header(), &self.counters())),
            Quit => el.exit(),
            StartRecording | StartReplay => {
                if self.last_format.is_some_and(|f| f.pixel == capture::PixelFormat::Yuyv) {
                    self.run_rec(a);
                } else {
                    log::info!("recording needs YUYV: switching the card");
                    self.mailbox.request_pixel_format(capture::PixelFormat::Yuyv);
                    self.pending_rec = Some((a, now_ns()));
                }
            }
            StopRecording | StopReplay | SaveReplay => self.run_rec(a),
            OpenRecordings => {
                #[cfg(target_os = "linux")]
                if let Some(r) = &self.recorder {
                    let _ = std::fs::create_dir_all(r.dir());
                    let _ = std::process::Command::new("xdg-open").arg(r.dir()).spawn();
                }
            }
            SetVolume(v) => self.set_volume(v),
            CenterWindow => self.center_window(),
            ToggleMenuBar => self.toggle_menu_bar(),
            SetUpscaler(u) => self.pset("upscaler", u.as_str()),
            SetShader(rel) => {
                self.pset("shader_preset", &rel);
                self.pset("upscaler", "shader");
                self.shader_tried = None;
            }
            SetSharpness(stops) => {
                self.pset("sharpness", format!("{:.2}", stops.clamp(0.0, 2.0)));
            }
            SelectProfile(name) => self.set_profile(&name),
            AddProfile(name) => {
                let name = name.trim().replace(['|', '=', ':'], " ");
                if !name.is_empty() && !self.profiles().contains(&name) {
                    let mut list: Vec<String> = self.profiles().into_iter().skip(1).collect();
                    list.push(name.clone());
                    self.settings.set("profiles", list.join("|"));
                    self.settings.save();
                }
                if !name.is_empty() {
                    self.set_profile(&name);
                }
            }
            RemoveProfile => {
                let cur = self.profile();
                if cur != "Default" {
                    let list: Vec<String> = self.profiles().into_iter().skip(1).filter(|p| *p != cur).collect();
                    self.settings.set("profiles", list.join("|"));
                    self.set_profile("Default");
                }
            }
            ToggleHdr => {
                let on = !self.hdr_setting();
                self.pset("hdr_output", on);
                self.apply_driver_hdr();
                self.sync_hdr_output();
            }
            SetAudioQuantum(q) => {
                self.pset("audio_quantum", q);
                self.args.audio_quantum = None;
                self.start_audio();
            }
            SetAvSync(on) => {
                self.pset("av_mode", if on { "sync" } else { "latency" });
                self.sync_delay_ns = 0;
                log::info!("A/V mode: {}", if on { "force A/V sync" } else { "prioritize low latency" });
            }
            SetVideoDevice(path) => {
                self.settings.set("video_device", &path);
                self.settings.save();
                self.switch_video(path);
            }
            SetAudioInput(choice) => {
                self.settings.set("audio_input", choice.as_deref().unwrap_or("auto"));
                self.settings.save();
                self.args.no_audio = false;
                self.args.audio_input = None;
                self.start_audio();
            }
            AudioOff => {
                self.settings.set("audio_input", "off");
                self.settings.save();
                self.start_audio();
            }
            SetAudioOutput(choice) => {
                self.settings.set("audio_output", choice.as_deref().unwrap_or("default"));
                self.settings.save();
                self.start_audio();
            }
            TogglePerf => {
                let next = self.perf_level().next();
                self.set_overlay_levels(Some(next), None);
            }
            SetPerfLevel(l) => self.set_overlay_levels(Some(l), None),
            InputSend(on) => self.pad_cmd(if on { "enable" } else { "disable" }),
            InputPair => self.pad_cmd("pair"),
            InputForget => self.pad_cmd("forget"),
            InputWake => self.pad_cmd("wake"),
            InputRecenter => self.pad_cmd("recenter"),
            InputIdentify => self.pad_cmd("identify"),
            SetGame(k, v) => self.gset(k, v),
            MeasureStick => self.start_measuring(),
            ForgetStick => {
                self.settings.remove(&format!("g:{}:stick_response", self.game()));
                self.settings.save();
            }
            SelectGame(g) => {
                self.settings.set("game", &g);
                self.settings.save();
            }
            AddGame(name) => {
                let name = name.trim().replace(['|', '=', ':'], " ");
                if !name.is_empty() && !self.games().contains(&name) {
                    // Start from the current game's settings.
                    for k in GAME_KEYS {
                        let key = format!("g:{name}:{k}");
                        match self.gget::<String>(k) {
                            Some(v) => self.settings.set(&key, v),
                            None => self.settings.remove(&key), // left by a removed game
                        }
                    }
                    // Button names and the measured stick response belong to one game: never copied.
                    for k in ["controls", "names", "stick_response"] {
                        self.settings.remove(&format!("g:{name}:{k}"));
                    }
                    let mut list: Vec<String> = self.games().into_iter().skip(1).collect();
                    list.push(name.clone());
                    self.settings.set("games", list.join("|"));
                }
                if !name.is_empty() {
                    self.settings.set("game", &name);
                }
                self.settings.save();
            }
            AddListedGame(id) => {
                let Some(l) = self.control_lists.iter().find(|l| l.id == id).cloned() else { return };
                let name = l.title.replace(": ", " ");
                let new = !self.games().contains(&name);
                self.apply(el, AddGame(name));
                if new {
                    self.gset("controls", &l.id);
                    if !l.keys.is_empty() {
                        self.gset("bindings", keymap::encode(&l.keys));
                    }
                    if let Some(a) = &l.aim {
                        self.gset("aim_button", a);
                    }
                    if let Some(m) = &l.mouse {
                        self.gset("mouse_mode", m);
                    }
                }
            }
            RemoveGame => {
                let cur = self.game();
                if cur != "Default" {
                    let list: Vec<String> = self.games().into_iter().skip(1).filter(|g| *g != cur).collect();
                    self.settings.set("games", list.join("|"));
                    self.settings.set("game", "Default");
                    self.settings.save();
                }
            }
            KbmRelease(r) => self.pad_cmd(if r { "release" } else { "capture" }),
            ShowControllers(v) => self.show_panel(el, panel::PanelKind::Controllers, v),
            ShowKeyMap(v) => {
                // Pick up edited control lists.
                self.control_lists = Arc::new(controls::load(settings::controls_dir().as_deref()));
                self.settings.set("keymap_open", v);
                self.settings_dirty_ns = Some(now_ns());
            }
            page @ (OpenControlSettings | OpenAddGame) => {
                self.apply(el, ShowKeyMap(true));
                if let Some(o) = &mut self.overlay {
                    // Opening clears what it last showed, so before asking for a page.
                    o.set_keymap_open(true);
                    if matches!(page, OpenAddGame) { o.keymap().show_add_game() } else { o.keymap().show_settings() }
                }
            }
            PopOutKeyMap => {
                self.control_lists = Arc::new(controls::load(settings::controls_dir().as_deref()));
                self.show_panel(el, panel::PanelKind::KeyMap, true);
            }
            SetPref(k, v) => {
                self.settings.set(k, v);
                self.settings_dirty_ns = Some(now_ns());
            }
            SetControllerLevel(l) => self.set_overlay_levels(None, Some(l)),
            SetLaunchMode(m) => {
                self.settings.set("launch_mode", m.as_str());
                self.settings.save();
            }
            ToggleMute => {
                if let Some(a) = &self.audio {
                    let m = !a.shared.muted();
                    a.shared.set_muted(m);
                    self.settings.set("muted", m);
                    self.settings_dirty_ns = Some(now_ns());
                }
                self.show_cursor();
                self.flash_bar();
            }
            SetCardFormat(pf) => {
                if self.last_format.map(|f| f.pixel) != Some(pf) {
                    self.mailbox.request_pixel_format(pf);
                }
            }
        }
    }

    /// The volume bar shows only while the pointer is over its area (or it
    /// is being dragged), plus a brief flash after wheel/key volume changes.
    fn update_bar(&mut self) {
        let Some(w) = self.window() else { return };
        let sz = w.inner_size();
        let has_note = self.audio_note.is_some();
        let flash = now_ns() < self.bar_flash_until_ns;
        let audio = self.audio.is_some();
        let Some(o) = self.overlay.as_mut() else { return };
        let in_zone = self.cursor_px.is_some_and(|p| o.in_bar_zone(p, (sz.width, sz.height), has_note));
        // With the mouse captured for the game, the last pointer position means nothing.
        let free = !self.kbm_cursor_hidden;
        o.set_bar_visible(audio && !o.menu_open() && !o.side_visible() && (in_zone && free || o.bar_hovered || flash));
        let idle = now_ns().saturating_sub(self.last_cursor_move_ns) as f64 / 1e9;
        if o.update_side(self.cursor_px, (sz.width, sz.height), idle, free, now_ns() as f64 / 1e9) {
            self.refresh_device_lists();
        }
    }

    fn flash_bar(&mut self) {
        self.bar_flash_until_ns = now_ns() + 1_200_000_000;
        self.update_bar();
    }

    fn set_volume(&mut self, v: f32) {
        if let Some(a) = &self.audio {
            let v = v.clamp(0.0, 1.0);
            a.shared.set_volume(v);
            if v > 0.0 {
                a.shared.set_muted(false);
                self.settings.set("muted", false);
            }
            self.settings.set("volume", format!("{v:.2}"));
            self.settings_dirty_ns = Some(now_ns());
        }
        self.show_cursor();
    }

    fn nudge_volume(&mut self, delta: f32) {
        if let Some(v) = self.audio.as_ref().map(|a| a.shared.volume()) {
            self.set_volume(((v + delta) * 20.0).round() / 20.0);
            self.flash_bar();
        }
    }

    fn rec_status(&self) -> overlay::RecStatus {
        #[cfg(target_os = "linux")]
        if let Some(r) = &self.recorder {
            return r.status();
        }
        overlay::RecStatus::default()
    }

    fn run_rec(&mut self, a: overlay::MenuAction) {
        #[cfg(target_os = "linux")]
        if let Some(r) = &mut self.recorder {
            use overlay::MenuAction::*;
            match a {
                StartRecording => r.start_recording(),
                StopRecording => r.stop_recording(),
                StartReplay => r.start_replay(),
                StopReplay => r.stop_replay(),
                SaveReplay => r.save_replay(),
                _ => {}
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = a;
    }

    fn init(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let fmt = self.source.as_ref().unwrap().current_format();
        let mut attrs = Window::default_attributes()
            .with_title(self.title())
            .with_inner_size(PhysicalSize::new(fmt.width, fmt.height));
        #[cfg(target_os = "linux")]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs = attrs.with_name("lookinglass", "lookinglass");
        }
        // Where to open. Command-line flags win; otherwise Settings ▸ On
        // launch. A windowed start on a given display is moved
        // there once mapped (Wayland: via KWin, see place.rs; elsewhere the
        // window is positioned at creation).
        let source_size = PhysicalSize::new(fmt.width, fmt.height);
        let last_size = match (self.settings.get::<u32>("last_window_w"), self.settings.get::<u32>("last_window_h")) {
            (Some(w), Some(h)) if w >= 160 && h >= 90 => Some(PhysicalSize::new(w, h)),
            _ => None,
        };
        let (fullscreen, monitor, size) = if self.args.fullscreen || self.args.monitor.is_some() {
            (self.args.fullscreen, self.monitor(el), source_size)
        } else {
            match self.launch_mode() {
                overlay::LaunchMode::Fullscreen => (true, Self::main_monitor(el), last_size.unwrap_or(source_size)),
                overlay::LaunchMode::Windowed => (false, Self::main_monitor(el), last_size.unwrap_or(source_size)),
                overlay::LaunchMode::Remember => {
                    let m = self
                        .settings
                        .get::<String>("last_monitor")
                        .and_then(|n| Self::monitor_named(el, &n))
                        .or_else(|| Self::main_monitor(el));
                    (self.settings.get("last_fullscreen").unwrap_or(true), m, last_size.unwrap_or(source_size))
                }
            }
        };
        log::info!(
            "opening {} on {:?} ({:?})",
            if fullscreen { "fullscreen" } else { "windowed" },
            monitor.as_ref().and_then(|m| m.name()),
            self.launch_mode()
        );
        // The menu bar (if enabled) sits above the picture in windowed mode.
        // Its height depends on the UI scale; 24 pt × 1.25 zoom × 1.0 here,
        // corrected after creation via sync_menu_bar/toggle sizing.
        // Sizes are saved as picture sizes, so add the bar back here.
        let size = if !fullscreen && self.menu_bar_setting() {
            let scale = monitor.as_ref().or(el.primary_monitor().as_ref()).map_or(1.0, |m| m.scale_factor() as f32);
            let px = (overlay::MENUBAR_H * 1.25 * scale).round() as u32;
            PhysicalSize::new(size.width, size.height + px)
        } else {
            size
        };
        attrs = attrs.with_inner_size(size);
        if fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(monitor)));
        } else if let Some(m) = &monitor {
            #[cfg(not(target_os = "linux"))]
            {
                let (p, ms) = (m.position(), m.size());
                attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(
                    p.x + (ms.width as i32 - size.width as i32).max(0) / 2,
                    p.y + (ms.height as i32 - size.height as i32).max(0) / 2,
                ));
            }
            self.pending_place = m.name();
        }
        let window = Arc::new(el.create_window(attrs)?);
        self.windowed_size = Some(size);
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match window.window_handle()?.as_raw() {
                RawWindowHandle::Wayland(_) => log::info!("native Wayland window"),
                other => log::warn!("not a Wayland window: {other:?}"),
            }
        }
        match feedback::PresentFeedback::new(&window) {
            Ok(f) => {
                self.feedback_desc = f.describe();
                self.feedback = Some(f);
            }
            Err(e) => {
                self.feedback_desc = format!("unavailable ({e:#})");
                log::warn!("presentation feedback unavailable: {e:#}");
            }
        }
        let r = render::Renderer::new(&self.instance, window.clone(), self.args.present, self.args.latency)?;
        self.overlay = Some(overlay::Overlay::new(&window, r.device(), render::UI_FORMAT));
        if self.perf_level() != overlay::OverlayLevel::Off || self.controller_level() != overlay::OverlayLevel::Off {
            self.overlay.as_mut().unwrap().set_perf_visible(true);
        }
        self.renderer = Some(r);
        self.last_cursor_move_ns = now_ns();

        let source = self.source.take().unwrap();
        self.apply_driver_hdr();
        self.spawn_capture(source)?;
        self.refresh_device_lists();
        #[cfg(target_os = "linux")]
        {
            let dir = self.args.record_dir.clone().map(std::path::PathBuf::from).unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Videos/LookinGlass")
            });
            self.recorder = Some(record::Recorder::new(record::Settings {
                device: self.device.clone(),
                card_name: self.card_name.clone(),
                dir,
                replay_secs: self.args.replay_secs,
                audio: self.args.record_audio.clone(),
            }));
        }
        self.start_audio();
        self.start_ns = now_ns();
        self.last_live_ns = self.start_ns;
        Ok(())
    }

    fn on_frame(&mut self, el: &ActiveEventLoop) {
        let Some(frame) = self.mailbox.take() else { return };
        let t_take = now_ns();
        if self.measuring.is_some() {
            self.measure_frame(&frame);
        }
        self.run_overlay(el);
        let sync = self.av_sync();
        let Some(r) = self.renderer.as_mut() else { return };

        // Windowed and sized to the old source: follow the new source size.
        if self.last_format.is_some_and(|f| (f.width, f.height) != (frame.format.width, frame.format.height)) {
            let old = self.last_format.unwrap();
            let sz = r.window.inner_size();
            log::info!("source changed: {old} -> {}", frame.format);
            #[cfg(target_os = "linux")]
            if let Some(rec) = &mut self.recorder {
                rec.restart_for_source_change();
            }
            if r.window.fullscreen().is_none() && (sz.width, sz.height) == (old.width, old.height) {
                if let Some(now) =
                    r.window.request_inner_size(PhysicalSize::new(frame.format.width, frame.format.height))
                {
                    r.resize(now.width, now.height);
                }
            }
        }
        if self.last_format != Some(frame.format) {
            // Ring textures are recreated for a new format: queued slots are gone.
            self.queue.clear();
        }
        self.last_format = Some(frame.format);
        // Recording waiting for YUYV: run it once this frame is shown.
        if frame.format.pixel == capture::PixelFormat::Yuyv {
            if let Some((a, _)) = self.pending_rec.take() {
                self.start_rec_after = Some(a);
            }
        }

        // Upload now (the V4L2 buffer goes straight back to the driver) and
        // queue the frame for presentation: immediately in low-latency mode,
        // or once its audio has caught up in A/V sync mode.
        let frozen = self.freeze_at.is_some_and(|t| (t_take.saturating_sub(self.start_ns)) as f64 / 1e9 >= t);
        let slot = if frozen { self.last_slot } else { r.upload(&frame, if sync { render::RING } else { 1 }) };
        self.last_slot = slot;
        let due = if sync { frame.t_capture + self.update_sync_delay() } else { t_take };
        self.queue.push_back(Queued {
            slot,
            sequence: frame.sequence,
            generation: frame.generation,
            t_capture: frame.t_capture,
            t_dequeue: frame.t_dequeue,
            t_take,
            due,
        });
        drop(frame);
        // Never queue more than the ring can hold.
        while self.queue.len() > render::RING - 2 {
            self.queue.pop_front();
            self.mailbox.counters.superseded.fetch_add(1, Ordering::Relaxed);
        }
        self.present_due();
    }

    /// A/V sync mode is on (and there is audio to sync to).
    fn av_sync(&self) -> bool {
        self.audio.is_some() && self.pget::<String>("av_mode").as_deref() == Some("sync")
    }

    /// How long after capture a frame should be presented so it reaches the
    /// screen together with its audio. Follows the audio estimate gently
    /// (≤ 0.25 ms per frame) so the picture never jumps.
    fn update_sync_delay(&mut self) -> u64 {
        let audio_ms = self.audio.as_ref().map_or(0.0, |a| a.shared.latency_us.load(Ordering::Relaxed) as f64 / 1000.0);
        // Present → on screen, recent median, plus ~0.5 ms to render.
        let mut pipe: Vec<f64> = self
            .stats
            .records
            .iter()
            .rev()
            .take(120)
            .filter_map(|r| r.t_shown.map(|t| (t as i64 - r.t_present as i64) as f64 / 1e6))
            .collect();
        pipe.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pipe_ms = pipe.get(pipe.len() / 2).copied().unwrap_or(1.0) + 0.5;
        let target = ((audio_ms - pipe_ms).clamp(0.0, 200.0) * 1e6) as i64;
        let cur = self.sync_delay_ns as i64;
        let step = 250_000i64;
        self.sync_delay_ns = if cur == 0 { target } else { cur + (target - cur).clamp(-step, step) } as u64;
        self.sync_delay_ns
    }

    /// Present the newest queued frame that is due; older due ones are
    /// skipped. Called on every frame arrival and timer wake-up.
    fn present_due(&mut self) {
        let now = now_ns();
        let mut pick: Option<Queued> = None;
        while self.queue.front().is_some_and(|q| q.due <= now + 300_000) {
            if pick.replace(self.queue.pop_front().unwrap()).is_some() {
                self.mailbox.counters.superseded.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(q) = pick {
            self.present_queued(q);
        }
    }

    fn present_queued(&mut self, q: Queued) {
        let sync = self.av_sync();
        let Some(r) = self.renderer.as_mut() else { return };
        if let Some(fb) = &mut self.feedback {
            fb.attach(r);
        }
        r.select(q.slot);
        let sync_ns = now_ns().saturating_sub(q.t_take);
        let tag = self.stats.records.len();
        let audio_ms = self
            .audio
            .as_ref()
            .map(|a| a.shared.latency_us.load(Ordering::Relaxed) as f32 / 1000.0)
            .filter(|v| *v > 0.0)
            .unwrap_or(f32::NAN);
        let fb = &mut self.feedback;
        let pacer = &mut self.pacer;
        let (mut d_ms, mut held_ns) = (f32::NAN, 0u64);
        let period = match self.last_format.map_or(0, |f| f.rate_mhz) {
            0 => 16_666_667,
            mhz => (1e12 / mhz as f64) as u64,
        };
        let overlay = self.overlay.as_mut().filter(|o| o.wants_frame());
        match r.render(overlay, || {
            held_ns = pacer.hold_ns(now_ns(), period);
            if held_ns > 0 {
                std::thread::sleep(std::time::Duration::from_nanos(held_ns));
            } else {
                d_ms = pacer.time_to_vblank(now_ns()).map_or(f32::NAN, |d| d as f32);
            }
            if let Some(fb) = fb {
                fb.request(tag)
            }
        }) {
            Ok(t) => {
                self.last_present_ns = t.t_present;
                self.stats.push(stats::Record {
                    sequence: q.sequence,
                    generation: q.generation,
                    t_capture: q.t_capture,
                    t_dequeue: q.t_dequeue,
                    t_take: q.t_take,
                    // In sync mode the frame waited in the queue: count that
                    // separately so "upload" stays the upload itself.
                    t_upload: t.t_upload,
                    t_acquire: t.t_acquire,
                    t_submit: t.t_submit,
                    t_present: t.t_present,
                    d_ms,
                    held_ns,
                    audio_ms,
                    sync_ns: if sync { sync_ns } else { 0 },
                    ..Default::default()
                });
            }
            Err(e) => log::warn!("render: {e:#}"),
        }
        if !self.dumped && self.stats.records.len() >= 30 {
            if let Some(path) = &self.args.dump {
                self.dumped = true;
                match r.dump_rgb(path) {
                    Ok(()) => log::info!("wrote {path}"),
                    Err(e) => log::warn!("dump: {e:#}"),
                }
            }
        }
        self.pump_feedback();
        if let Some(a) = self.start_rec_after.take() {
            self.run_rec(a);
        }
    }

    fn pump_feedback(&mut self) {
        if let Some(fb) = &mut self.feedback {
            fb.flush();
            fb.poll(&mut self.fb_buf);
            for (tag, f) in self.fb_buf.drain(..) {
                self.stats.apply_feedback(tag, f);
                if let (Some(rec), feedback::Feedback::Presented { t_ns, refresh_ns, flags }) =
                    (self.stats.records.get(tag), f)
                {
                    self.pacer.observe(rec.t_present, rec.d_ms, t_ns, refresh_ns, flags);
                }
            }
        }
    }

    fn counters(&self) -> String {
        let c = &self.mailbox.counters;
        let mut base = format!(
            "capture: {} dequeued, {} superseded (not shown), {} sequence gaps, {} source-change events, {} renegotiations\n{}",
            c.dequeued.load(Ordering::Relaxed),
            c.superseded.load(Ordering::Relaxed),
            c.seq_gaps.load(Ordering::Relaxed),
            c.source_change_events.load(Ordering::Relaxed),
            c.renegotiations.load(Ordering::Relaxed),
            self.pacer.describe(),
        );
        let audio_line: String = self.audio.as_ref().map(|a| format!("\n{}", a.summary())).unwrap_or_default();
        base.push_str(&audio_line);
        base
    }

    fn header(&self) -> String {
        let (gpu, mode, win) = match &self.renderer {
            Some(r) => {
                let s = r.window.inner_size();
                let fs = if r.window.fullscreen().is_some() { "fullscreen" } else { "windowed" };
                (r.adapter_info.clone(), format!("{:?}", r.present_mode), format!("{fs} {}x{}", s.width, s.height))
            }
            None => Default::default(),
        };
        format!(
            "device: {}\nsource: {}\nGPU: {gpu}\npresent: {mode}, frame latency {}, {win}\nfeedback: {}",
            self.source_desc,
            self.last_format.map(|f| f.to_string()).unwrap_or_default(),
            self.args.latency,
            self.feedback_desc
        )
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.renderer.is_none() {
            if let Err(e) = self.init(el) {
                self.fatal = Some(e);
                el.exit();
            }
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        match ev {
            UserEvent::Frame => self.on_frame(el),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, ev: WindowEvent) {
        if let Some(i) = self.panels.iter().position(|p| p.window.id() == id) {
            return self.panel_event(el, i, ev);
        }
        if let WindowEvent::Focused(f) = ev {
            self.focused = f;
            self.send_focus(true);
            if !f {
                self.cancel_measuring("LookinGlass lost focus");
            }
        }
        if self.measuring.is_some() {
            if let WindowEvent::KeyboardInput { event, .. } = &ev {
                if event.state == ElementState::Pressed && event.logical_key == Key::Named(NamedKey::Escape) {
                    self.cancel_measuring("cancelled");
                    return;
                }
            }
        }
        let video_idle = now_ns().saturating_sub(self.last_present_ns) > 100_000_000;
        // `menu_keys`: the open menu is using the keyboard, so our shortcuts
        // stay quiet. Everything else (resize, close, ...) is always handled.
        let mut menu_keys = false;
        if let Some(w) = self.window() {
            if let Some(o) = self.overlay.as_mut() {
                menu_keys = o.on_event(&w, &ev);
                // With video flowing the menu updates on the next frame
                // (<= 16.7 ms); without it, ask for a repaint.
                if video_idle && o.wants_frame() {
                    w.request_redraw();
                }
            }
        }
        if let WindowEvent::KeyboardInput { event, .. } = &ev {
            if event.state == ElementState::Pressed && !matches!(event.logical_key, Key::Named(NamedKey::Alt)) {
                self.alt_alone = false;
            }
        }
        if let WindowEvent::MouseInput { .. } = &ev {
            self.alt_alone = false;
        }
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(sz) => {
                if let Some(r) = &mut self.renderer {
                    log::debug!(
                        "resized to {}x{} (fullscreen: {}, on {:?})",
                        sz.width,
                        sz.height,
                        r.window.fullscreen().is_some(),
                        r.window.current_monitor().and_then(|m| m.name())
                    );
                    r.resize(sz.width, sz.height);
                    r.window.request_redraw();
                    // Fullscreen on/off or another display: VRR and the
                    // refresh grid may differ, so the pacer relearns.
                    let state = (r.window.fullscreen().is_some(), r.window.current_monitor().and_then(|m| m.name()));
                    if self.pacer_state.as_ref() != Some(&state) {
                        self.pacer_state = Some(state);
                        self.pacer.reset();
                    }
                    if r.window.fullscreen().is_none() {
                        self.snap_at = Some(now_ns() + 300_000_000);
                    }
                    if r.window.fullscreen().is_none() && self.pending_fullscreen.is_some() {
                        self.finish_fullscreen_move();
                    } else if r.window.fullscreen().is_none() {
                        match self.pending_size.take() {
                            // The compositor restored an older size on leaving
                            // fullscreen: ask once more for ours.
                            Some(want) if want != sz => {
                                if let Some(now) = r.window.request_inner_size(want) {
                                    r.resize(now.width, now.height);
                                }
                            }
                            _ => self.windowed_size = Some(sz),
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                // Frames drive presentation. Only repaint here when frames
                // are not flowing (startup, no signal, menu without video).
                if video_idle {
                    self.run_overlay(el);
                    if let Some(r) = &mut self.renderer {
                        let o = self.overlay.as_mut().filter(|o| o.wants_frame());
                        let _ = r.render(o, || {});
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_px = Some((position.x, position.y));
                self.show_cursor();
                self.update_bar();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_px = None;
                self.update_bar();
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            // A lone Alt press-and-release toggles the menu bar (any other key
            // in between, e.g. Alt+F9, cancels it).
            WindowEvent::KeyboardInput { event, .. }
                if matches!(event.logical_key, Key::Named(NamedKey::Alt)) && !menu_keys =>
            {
                match event.state {
                    ElementState::Pressed if !event.repeat => self.alt_alone = true,
                    ElementState::Released if self.alt_alone => {
                        self.alt_alone = false;
                        self.toggle_menu_bar();
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } if !self.overlay.as_ref().is_some_and(|o| o.menu_open() || o.on_keymap()) => {
                let lines = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => y,
                    winit::event::MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                if lines != 0.0 {
                    self.nudge_volume(0.05 * lines.signum());
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat && !menu_keys && self.mods.alt_key() =>
            {
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::F9) => {
                        let a = if self.rec_status().recording.is_some() {
                            overlay::MenuAction::StopRecording
                        } else {
                            overlay::MenuAction::StartRecording
                        };
                        self.apply(el, a);
                    }
                    Key::Named(NamedKey::F10) => self.apply(el, overlay::MenuAction::SaveReplay),
                    _ => {}
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat && !menu_keys =>
            {
                let fs = self.renderer.as_ref().is_some_and(|r| r.window.fullscreen().is_some());
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::F11) | Key::Character("f") => self.set_fullscreen(el, !fs),
                    Key::Named(NamedKey::Escape) if fs => self.set_fullscreen(el, false),
                    Key::Character("q") => el.exit(),
                    Key::Character("m") => self.apply(el, overlay::MenuAction::ToggleMute),
                    Key::Character("c") => self.center_window(),
                    Key::Character("k") => {
                        let on = self.settings.get("keymap_open").unwrap_or(false);
                        self.apply(el, overlay::MenuAction::ShowKeyMap(!on));
                        // Without video nothing else repaints.
                        if let Some(w) = self.window() {
                            w.request_redraw();
                        }
                    }
                    Key::Character("p") => self.apply(el, overlay::MenuAction::TogglePerf),
                    Key::Character("i") if self.mods.control_key() => {
                        let on = self.pad().and_then(|c| c.stats()).is_some_and(|s| s.enabled);
                        self.apply(el, overlay::MenuAction::InputSend(!on));
                    }
                    Key::Named(NamedKey::Enter) if !self.mods.control_key() && !self.mods.super_key() && !self.mods.shift_key() => {
                        self.wake_console()
                    }
                    Key::Named(NamedKey::ArrowUp) => self.nudge_volume(0.05),
                    Key::Named(NamedKey::ArrowDown) => self.nudge_volume(-0.05),
                    Key::Character("r") => {
                        log::info!("manual capture restart");
                        self.mailbox.force_renegotiate.store(true, Ordering::Relaxed);
                    }
                    Key::Character("s") => println!("{}", self.stats.summary(&self.header(), &self.counters())),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.pump_feedback();
        for p in self.panels.iter().filter(|p| p.due()) {
            p.window.request_redraw();
        }
        self.send_focus(false);
        // Keyboard/mouse captured: the desktop doesn't see the mouse, so the
        // pointer would sit frozen over the game. Hide it while captured.
        let captured = self.pad().and_then(|c| c.stats()).is_some_and(|s| s.kbm.captured);
        if captured != self.kbm_cursor_hidden {
            self.kbm_cursor_hidden = captured;
            if let Some(w) = self.window() {
                w.set_cursor_visible(!captured);
            }
        }
        let now = now_ns();
        // Without video nothing else repaints the banner.
        if now.saturating_sub(self.last_present_ns) > 100_000_000 {
            let text = self.banner().map(|b| b.0);
            if text != self.banner_text {
                if let Some(o) = self.overlay.as_mut() {
                    o.set_banner_visible(text.is_some());
                }
                if let Some(w) = self.window() {
                    w.request_redraw();
                }
                self.banner_text = text;
            }
        }
        if let Some(d) = self.args.duration {
            if self.start_ns > 0 && now - self.start_ns > (d * 1e9) as u64 {
                el.exit();
            }
        }
        if let Some(every) = self.args.restart_every {
            if self.last_forced_ns == 0 {
                self.last_forced_ns = now;
            } else if now - self.last_forced_ns > (every * 1e9) as u64 {
                log::info!("--restart-every: forcing capture renegotiation");
                self.mailbox.force_renegotiate.store(true, Ordering::Relaxed);
                self.last_forced_ns = now;
            }
        }
        if self.capture_thread.as_ref().is_some_and(|t| t.is_finished()) {
            log::error!("capture thread exited");
            el.exit();
        }
        if now - self.last_live_ns > 10_000_000_000 {
            let secs = (now - self.last_live_ns) as f64 / 1e9;
            log::info!("{}", self.stats.live_line(self.last_live_idx, secs));
            self.last_live_ns = now;
            self.last_live_idx = self.stats.records.len();
        }
        if !self.test_input.is_empty() && self.start_ns > 0 {
            let t = (now - self.start_ns) as f64 / 1e9;
            while self.test_input.first().is_some_and(|e| e.0 <= t) {
                let (_, k, x, y) = self.test_input.remove(0);
                self.show_cursor();
                if let Some(w) = self.window() {
                    let ppp = w.scale_factor() * 1.25; // egui zoom factor
                    self.cursor_px = Some((x as f64 * ppp, y as f64 * ppp));
                }
                self.update_bar();
                if let Some(o) = self.overlay.as_mut() {
                    o.inject(k, x, y);
                }
            }
        }
        if let Some((_, since)) = &self.pending_rec {
            let note = self.mailbox.format_note.lock().unwrap().clone();
            if note.is_some() || now - since > 5_000_000_000 {
                let why = note.unwrap_or_else(|| "the card didn't switch to YUYV".into());
                log::warn!("recording not started: {why}");
                #[cfg(target_os = "linux")]
                record::notify(&format!("Can't record: {why}"), "record");
                self.pending_rec = None;
            }
        }
        #[cfg(target_os = "linux")]
        {
            let ready = now.saturating_sub(self.last_present_ns) < 500_000_000
                && self.last_format.is_some_and(|f| f.pixel == capture::PixelFormat::Yuyv);
            if let Some(r) = &mut self.recorder {
                r.poll(ready);
            }
        }
        // Windowed start on a chosen display: move it once it's on screen.
        if self.last_present_ns > 0 && now.saturating_sub(self.start_ns) > 300_000_000 {
            if let Some(out) = self.pending_place.take() {
                place::center(Some(&out));
            }
        }
        if let Some((at, give_up)) = self.pending_center {
            if now >= at {
                let fs = self.window().is_some_and(|w| w.fullscreen().is_some());
                if !fs {
                    self.pending_center = None;
                    self.center_window();
                } else if now >= give_up {
                    self.pending_center = None;
                } else {
                    self.pending_center = Some((now + 100_000_000, give_up));
                }
            }
        }
        if self.pending_fullscreen.as_ref().is_some_and(|p| now >= p.1) {
            self.finish_fullscreen_move();
        }
        if !self.test_actions.is_empty() && self.start_ns > 0 {
            let t = (now - self.start_ns) as f64 / 1e9;
            while self.test_actions.first().is_some_and(|e| e.0 <= t) {
                let (_, name) = self.test_actions.remove(0);
                use overlay::MenuAction::*;
                let a = match name.as_str() {
                    "start_recording" => StartRecording,
                    "stop_recording" => StopRecording,
                    "start_replay" => StartReplay,
                    "save_replay" => SaveReplay,
                    "stop_replay" => StopReplay,
                    "yuyv" => SetCardFormat(capture::PixelFormat::Yuyv),
                    "windowed_720" => WindowedContent(1280, 720),
                    "windowed_restore" => WindowedRestore,
                    "fullscreen" => FullscreenCurrent,
                    "center" => CenterWindow,
                    "controllers" => ShowControllers(true),
                    n if n.starts_with("profile_add:") => AddProfile(n["profile_add:".len()..].to_string()),
                    n if n.starts_with("profile:") => SelectProfile(n["profile:".len()..].to_string()),
                    "upscaler_fsr" => SetUpscaler(render::Upscaler::Fsr),
                    n if n.starts_with("shader:") => SetShader(n["shader:".len()..].to_string()),
                    n if n.starts_with("upscaler:") => {
                        self.settings.set("upscaler", &n["upscaler:".len()..]);
                        continue;
                    }
                    "menubar" => ToggleMenuBar,
                    "audio_off" => AudioOff,
                    "audio_auto" => SetAudioInput(None),
                    "audio_out_default" => SetAudioOutput(None),
                    n if n.starts_with("audio_out:") => SetAudioOutput(Some(n["audio_out:".len()..].to_string())),
                    n if n.starts_with("video:") => SetVideoDevice(n["video:".len()..].to_string()),
                    "bgr3" => SetCardFormat(capture::PixelFormat::Bgr24),
                    other => {
                        log::warn!("unknown test action {other}");
                        continue;
                    }
                };
                log::info!("test action: {a:?}");
                self.apply(el, a);
            }
        }
        // Volume bar: follows the pointer zone, drags and flashes.
        self.update_bar();
        if self.settings_dirty_ns.is_some_and(|t| now - t > 1_000_000_000) {
            self.settings.save();
            self.settings_dirty_ns = None;
        }
        // Fullscreen: hide an idle cursor after 2 s (never while the menu is open).
        if let Some(w) = self.window() {
            let menu = self.overlay.as_ref().is_some_and(|o| o.menu_open() || o.bar_visible() || o.side_visible());
            if w.fullscreen().is_some()
                && !menu
                && !self.cursor_hidden
                && now.saturating_sub(self.last_cursor_move_ns) > 2_000_000_000
            {
                w.set_cursor_visible(false);
                self.cursor_hidden = true;
            }
        }
        if self.snap_at.is_some_and(|t| now_ns() >= t) {
            self.snap_at = None;
            self.snap_to_aspect();
        }
        self.present_due();
        let mut wait = std::time::Duration::from_millis(
            if self.test_input.is_empty() && self.test_actions.is_empty() { 250 } else { 20 },
        );
        // Fading without video: nothing else repaints it.
        if now.saturating_sub(self.last_present_ns) > 100_000_000 && self.overlay.as_ref().is_some_and(|o| o.side_visible()) {
            if let Some(w) = self.window() {
                w.request_redraw();
            }
            wait = wait.min(std::time::Duration::from_millis(16));
        }
        if let Some(q) = self.queue.front() {
            // Wake exactly when the next queued frame is due.
            wait = wait.min(std::time::Duration::from_nanos(q.due.saturating_sub(now_ns())));
        }
        el.set_control_flow(ControlFlow::WaitUntil(std::time::Instant::now() + wait));
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        self.driver_hdr.restore();
        #[cfg(target_os = "linux")]
        if let Some(r) = &mut self.recorder {
            r.shutdown();
        }
        // Remember where we were, for "Remember last display, mode and size".
        if let Some(w) = self.window() {
            self.settings.set("last_fullscreen", w.fullscreen().is_some());
            if let Some(name) = w.current_monitor().and_then(|m| m.name()) {
                self.settings.set("last_monitor", name);
            }
            if let Some(sz) = self.windowed_size {
                // Save the picture size: the width, and the height that
                // matches the source aspect (never the bar or any slack).
                let h = match self.last_format {
                    Some(f) => ((sz.width as u64 * f.height as u64 + f.width as u64 / 2) / f.width as u64) as u32,
                    None => sz.height.saturating_sub(if self.menu_bar_setting() { self.menu_bar_px() } else { 0 }),
                };
                self.settings.set("last_window_w", sz.width);
                self.settings.set("last_window_h", h);
            }
            self.settings_dirty_ns = Some(0);
        }
        if self.settings_dirty_ns.take().is_some() {
            self.settings.save();
        }
        self.mailbox.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.capture_thread.take() {
            let _ = t.join();
        }
        if let Some(fb) = &mut self.feedback {
            fb.finish(&mut self.fb_buf);
            for (tag, f) in self.fb_buf.drain(..) {
                self.stats.apply_feedback(tag, f);
            }
        }
        let summary = self.stats.summary(&self.header(), &self.counters());
        println!("{summary}");
        // Launched from the app menu there is no terminal: keep the last
        // run's summary in a file too.
        if let Some(path) = summary_path() {
            if std::fs::create_dir_all(path.parent().unwrap()).is_ok() && std::fs::write(&path, &summary).is_ok() {
                println!("summary saved to {}", path.display());
            }
        }
        if let Some(p) = &self.args.csv {
            match self.stats.write_csv(p) {
                Ok(()) => println!("per-frame timings written to {p}"),
                Err(e) => eprintln!("csv: {e}"),
            }
        }
        // Wayland objects must go while winit's wl_display is still alive.
        self.feedback = None;
        self.audio = None;
        self.overlay = None;
        self.renderer = None;
    }
}

/// Name of the main display. Linux/KDE: the priority-1 output from
/// `kscreen-doctor -o`; cached for the process lifetime.
fn main_display_name() -> Option<String> {
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        #[cfg(target_os = "linux")]
        {
            let out = std::process::Command::new("kscreen-doctor").arg("-o").output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            // "Output: <id> <name> <uuid>" lines, each followed by its
            // properties, among them "priority <n>". Strip colour codes.
            let mut current: Option<String> = None;
            for raw in text.lines() {
                let mut line = String::new();
                let mut esc = false;
                for ch in raw.chars() {
                    match (esc, ch) {
                        (false, '\x1b') => esc = true,
                        (true, 'm') => esc = false,
                        (true, _) => {}
                        (false, c) => line.push(c),
                    }
                }
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("Output:") {
                    current = rest.split_whitespace().nth(1).map(str::to_string);
                } else if line == "priority 1" {
                    return current;
                }
            }
            None
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    })
    .clone()
}

/// $XDG_STATE_HOME/lookinglass/last-run.txt (Linux), %LOCALAPPDATA%\LookinGlass\last-run.txt (Windows).
fn summary_path() -> Option<std::path::PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let dir = if cfg!(windows) {
        env("LOCALAPPDATA")?.join("LookinGlass")
    } else {
        env("XDG_STATE_HOME").or_else(|| env("HOME").map(|h| h.join(".local/state")))?.join("lookinglass")
    };
    Some(dir.join("last-run.txt"))
}

/// Service commands that wake or connect the console (none if it's connected).
fn wake_commands(st: &controller::ControllerStats) -> Result<&'static [&'static str], &'static str> {
    if !st.bonded {
        Err("Pair the Switch 2 first (Controls > Console > Pair new console)")
    } else if st.state == "connected" || st.state == "connecting" {
        Ok(&[])
    } else if st.enabled {
        Ok(&["wake"])
    } else {
        Ok(&["enable", "wake"])
    }
}

/// Settings that belong to a game profile (copied when adding a game).
const GAME_KEYS: [&str; 16] = [
    "bindings",
    "gyro",
    "gyro_gain",
    "gyro_invert_pitch",
    "gyro_invert_yaw",
    "swap_ab",
    "kbm",
    "mouse_mode",
    "aim_button",
    "mouse_stick_sens2",
    "mouse_deadzone",
    "mouse_game_curve",
    "mouse_catchup_ms",
    "mouse_max_owed",
    "mouse_gyro_sens",
    "mouse_invert_y",
];

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"))
        .format_timestamp_millis()
        .init();
    let args = parse_args()?;

    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let proxy: Arc<Mutex<EventLoopProxy<UserEvent>>> = Arc::new(Mutex::new(event_loop.create_proxy()));
    let notify_proxy = proxy.clone();
    let mailbox = Mailbox::new(Box::new(move || {
        let _ = notify_proxy.lock().unwrap().send_event(UserEvent::Frame);
    }));

    // Capture device: command line, else Devices menu choice, else the default.
    let saved = settings::Settings::load();
    let default = capture::DEFAULT_DEVICE;
    let wanted = args.device.clone().or_else(|| saved.get::<String>("video_device")).unwrap_or_else(|| default.into());
    let (device, source) = match capture::open(&wanted) {
        Ok(s) => (wanted, s),
        Err(e) if args.device.is_none() && wanted != default => {
            log::warn!("saved capture device {wanted} unavailable ({e:#}); using {default}");
            (default.to_string(), capture::open(default)?)
        }
        Err(e) => return Err(e),
    };
    let source_desc = source.describe();
    let card_name = source.card_name();
    log::info!("capture: {source_desc}, current format {}", source.current_format());

    let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(event_loop.owned_display_handle()));
    // Windows: DX12, whose DXGI swap chain gives presentation feedback.
    // WGPU_BACKEND=vulkan (etc.) overrides.
    desc.backends = wgpu::Backends::from_env()
        .unwrap_or(if cfg!(windows) { wgpu::Backends::DX12 } else { wgpu::Backends::PRIMARY });
    let instance = wgpu::Instance::new(desc);

    let mut app = App {
        args,
        instance,
        source: Some(source),
        device,
        proxy,
        device_lists: Default::default(),
        source_desc,
        mailbox,
        capture_thread: None,
        renderer: None,
        feedback: None,
        feedback_desc: String::new(),
        pacer: pacing::Pacer::new(false),
        pacer_state: None,
        alt_alone: false,
        queue: Default::default(),
        snap_at: None,
        shader_tried: None,
        shader_index: Arc::new(App::index_shaders()),
        freeze_at: std::env::var("LOOKINGLASS_TEST_FREEZE_AT").ok().and_then(|v| v.parse().ok()),
        last_slot: 0,
        #[cfg(target_os = "linux")]
        driver_hdr: hdrmode::DriverHdr::new(),
        hdr_note: None,
        sync_delay_ns: 0,
        start_rec_after: None,
        stats: stats::Stats::default(),
        controller: std::cell::RefCell::new(controller::ControllerReader::with_service()),
        panels: Vec::new(),
        control_lists: Arc::new(controls::load(settings::controls_dir().as_deref())),
        focused: true,
        measuring: None,
        measure_note: None,
        wake_sent: None,
        waiting_since: None,
        banner_text: None,
        kbm_cursor_hidden: false,
        last_focus_sent: None,
        pad_sent: None,
        fb_buf: Vec::new(),
        last_format: None,
        start_ns: 0,
        last_live_ns: 0,
        last_live_idx: 0,
        last_present_ns: 0,
        last_forced_ns: 0,
        dumped: false,
        fatal: None,
        overlay: None,
        windowed_size: None,
        pending_size: None,
        last_cursor_move_ns: 0,
        cursor_hidden: false,
        pending_fullscreen: None,
        #[cfg(target_os = "linux")]
        recorder: None,
        pending_rec: None,
        card_name: String::new(),
        mods: Default::default(),
        audio: None,
        audio_note: None,
        settings: saved,
        settings_dirty_ns: None,
        cursor_px: None,
        pending_place: None,
        pending_center: None,
        bar_flash_until_ns: 0,
        test_input: std::env::var("LOOKINGLASS_TEST_INPUT")
            .unwrap_or_default()
            .split(';')
            .filter_map(|e| {
                let p: Vec<&str> = e.split_whitespace().collect();
                Some((p.first()?.parse().ok()?, p.get(1)?.chars().next()?, p.get(2)?.parse().ok()?, p.get(3)?.parse().ok()?))
            })
            .collect(),
        test_actions: std::env::var("LOOKINGLASS_TEST_ACTIONS")
            .unwrap_or_default()
            .split(';')
            .filter_map(|e| {
                let (t, a) = e.trim().split_once(' ')?;
                Some((t.parse().ok()?, a.trim().to_string()))
            })
            .collect(),
    };
    app.stats.warmup = app.args.warmup;
    app.card_name = card_name;
    if let Some(pf) = app.args.pixel_format {
        *app.mailbox.want_pixel.lock().unwrap() = Some(pf);
    }
    app.pacer.enabled = app.args.pace;
    event_loop.run_app(&mut app)?;
    if let Some(e) = app.fatal {
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_wakes_only_a_paired_disconnected_console() {
        let st = |bonded, enabled, state: &str| controller::ControllerStats { bonded, enabled, state: state.into(), ..Default::default() };
        assert_eq!(wake_commands(&st(true, true, "waiting")).unwrap(), ["wake"]);
        assert_eq!(wake_commands(&st(true, false, "off")).unwrap(), ["enable", "wake"]);
        assert!(wake_commands(&st(true, true, "connected")).unwrap().is_empty());
        assert!(wake_commands(&st(true, true, "connecting")).unwrap().is_empty());
        assert!(wake_commands(&st(false, false, "off")).is_err());
    }
}
