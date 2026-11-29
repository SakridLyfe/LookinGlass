//! LookinGlass: a low-latency, frame-driven viewer for HDMI capture cards.
//!
//! Every captured frame is uploaded and presented as soon as it is dequeued;
//! there is no render tick. See README.md.

mod capture;
mod clock;
mod feedback;
mod overlay;
mod pacing;
mod render;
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
  --device PATH        capture device (default /dev/video0)
  --fullscreen         start fullscreen (borderless; lets KWin VRR follow the source)
  --monitor NAME       output for fullscreen, e.g. DP-6 (default: current)
  --present MODE       mailbox | fifo | relaxed | immediate (default mailbox)
  --latency N          swapchain desired_maximum_frame_latency (default 1)
  --duration SECS      quit after SECS (for measurements)
  --csv PATH           write per-frame timings on exit
  --dump PATH.ppm      save one GPU-converted frame (colour check)
  --warmup N           frames excluded from the summary (default 60)
  --restart-every SECS force a capture renegotiation periodically (tests recovery)
  --pace on|off        vblank-phase pacing on fixed-refresh outputs (default on)
right-click: menu (Fullscreen > displays, Windowed > content sizes); double-click: fullscreen
keys: F11/F fullscreen, Esc leave fullscreen, Q quit, R restart capture, S stats so far";

struct Args {
    device: String,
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
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        device: "/dev/video0".into(),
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
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--device" => a.device = val()?,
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

#[derive(Debug)]
enum UserEvent {
    Frame,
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
    stats: stats::Stats,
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
    /// LOOKINGLASS_TEST_INPUT="secs kind x y; ..." (kind r/l/m): scripted
    /// pointer input for testing the menu without a mouse.
    test_input: Vec<(f64, char, f32, f32)>,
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

    /// Leave fullscreen (if needed) and size the window to `size`.
    fn leave_fullscreen(&mut self, size: Option<PhysicalSize<u32>>) {
        let Some(w) = self.window() else { return };
        if w.fullscreen().is_some() {
            w.set_fullscreen(None);
        }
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
        let Some(w) = self.window() else { return };
        let Some(o) = self.overlay.as_mut() else { return };
        if !o.wants_frame() {
            return;
        }
        let sz = w.inner_size();
        let info = overlay::MenuInfo {
            fullscreen: w.fullscreen().is_some(),
            source: self.last_format.map(|f| (f.width, f.height)),
            window_inner: (sz.width, sz.height),
        };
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
                let sz = PhysicalSize::new(cw, ch);
                self.windowed_size = Some(sz);
                self.leave_fullscreen(Some(sz));
            }
            ToggleFullscreen => self.set_fullscreen(el, !fs),
            RestartCapture => self.mailbox.force_renegotiate.store(true, Ordering::Relaxed),
            PrintStats => println!("{}", self.stats.summary(&self.header(), &self.counters())),
            Quit => el.exit(),
        }
    }

    fn init(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let fmt = self.source.as_ref().unwrap().current_format();
        let mut attrs = Window::default_attributes()
            .with_title(format!("LookinGlass — {}", self.args.device))
            .with_inner_size(PhysicalSize::new(fmt.width, fmt.height));
        #[cfg(target_os = "linux")]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs = attrs.with_name("lookinglass", "lookinglass");
        }
        if self.args.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(self.monitor(el))));
        }
        let window = Arc::new(el.create_window(attrs)?);
        self.windowed_size = Some(PhysicalSize::new(fmt.width, fmt.height));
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
        self.overlay = Some(overlay::Overlay::new(&window, r.device(), r.surface_format()));
        self.renderer = Some(r);
        self.last_cursor_move_ns = now_ns();

        let source = self.source.take().unwrap();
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
        self.start_ns = now_ns();
        self.last_live_ns = self.start_ns;
        Ok(())
    }

    fn on_frame(&mut self, el: &ActiveEventLoop) {
        let Some(frame) = self.mailbox.take() else { return };
        let t_take = now_ns();
        self.run_overlay(el);
        let Some(r) = self.renderer.as_mut() else { return };

        // Windowed and sized to the old source: follow the new source size.
        if self.last_format.is_some_and(|f| (f.width, f.height) != (frame.format.width, frame.format.height)) {
            let old = self.last_format.unwrap();
            let sz = r.window.inner_size();
            log::info!("source changed: {old} -> {}", frame.format);
            if r.window.fullscreen().is_none() && (sz.width, sz.height) == (old.width, old.height) {
                if let Some(now) =
                    r.window.request_inner_size(PhysicalSize::new(frame.format.width, frame.format.height))
                {
                    r.resize(now.width, now.height);
                }
            }
        }
        self.last_format = Some(frame.format);

        r.upload(&frame);
        let (sequence, generation, t_capture, t_dequeue) =
            (frame.sequence, frame.generation, frame.t_capture, frame.t_dequeue);
        drop(frame); // buffer goes back to the driver now

        let tag = self.stats.records.len();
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
                    sequence,
                    generation,
                    t_capture,
                    t_dequeue,
                    t_take,
                    t_upload: t.t_upload,
                    t_acquire: t.t_acquire,
                    t_submit: t.t_submit,
                    t_present: t.t_present,
                    d_ms,
                    held_ns,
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
        format!(
            "capture: {} dequeued, {} superseded (not shown), {} sequence gaps, {} source-change events, {} renegotiations\n{}",
            c.dequeued.load(Ordering::Relaxed),
            c.superseded.load(Ordering::Relaxed),
            c.seq_gaps.load(Ordering::Relaxed),
            c.source_change_events.load(Ordering::Relaxed),
            c.renegotiations.load(Ordering::Relaxed),
            self.pacer.describe(),
        )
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

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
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
            WindowEvent::CursorMoved { .. } => self.show_cursor(),
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat && !menu_keys =>
            {
                let fs = self.renderer.as_ref().is_some_and(|r| r.window.fullscreen().is_some());
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::F11) | Key::Character("f") => self.set_fullscreen(el, !fs),
                    Key::Named(NamedKey::Escape) if fs => self.set_fullscreen(el, false),
                    Key::Character("q") => el.exit(),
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
        let now = now_ns();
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
                if let Some(o) = self.overlay.as_mut() {
                    o.inject(k, x, y);
                }
            }
        }
        if self.pending_fullscreen.as_ref().is_some_and(|p| now >= p.1) {
            self.finish_fullscreen_move();
        }
        // Fullscreen: hide an idle cursor after 2 s (never while the menu is open).
        if let Some(w) = self.window() {
            let menu = self.overlay.as_ref().is_some_and(|o| o.menu_open());
            if w.fullscreen().is_some()
                && !menu
                && !self.cursor_hidden
                && now - self.last_cursor_move_ns > 2_000_000_000
            {
                w.set_cursor_visible(false);
                self.cursor_hidden = true;
            }
        }
        el.set_control_flow(ControlFlow::WaitUntil(
            std::time::Instant::now()
                + std::time::Duration::from_millis(if self.test_input.is_empty() { 250 } else { 20 }),
        ));
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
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
        self.overlay = None;
        self.renderer = None;
    }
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

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"))
        .format_timestamp_millis()
        .init();
    let args = parse_args()?;

    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let proxy: Mutex<EventLoopProxy<UserEvent>> = Mutex::new(event_loop.create_proxy());
    let mailbox = Mailbox::new(Box::new(move || {
        let _ = proxy.lock().unwrap().send_event(UserEvent::Frame);
    }));

    let source = capture::open(&args.device)?;
    let source_desc = source.describe();
    log::info!("capture: {source_desc}, current format {}", source.current_format());

    let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(event_loop.owned_display_handle()));
    desc.backends = wgpu::Backends::PRIMARY;
    let instance = wgpu::Instance::new(desc);

    let mut app = App {
        args,
        instance,
        source: Some(source),
        source_desc,
        mailbox,
        capture_thread: None,
        renderer: None,
        feedback: None,
        feedback_desc: String::new(),
        pacer: pacing::Pacer::new(false),
        stats: stats::Stats::default(),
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
        test_input: std::env::var("LOOKINGLASS_TEST_INPUT")
            .unwrap_or_default()
            .split(';')
            .filter_map(|e| {
                let p: Vec<&str> = e.split_whitespace().collect();
                Some((p.first()?.parse().ok()?, p.get(1)?.chars().next()?, p.get(2)?.parse().ok()?, p.get(3)?.parse().ok()?))
            })
            .collect(),
    };
    app.stats.warmup = app.args.warmup;
    app.pacer.enabled = app.args.pace;
    event_loop.run_app(&mut app)?;
    if let Some(e) = app.fatal {
        return Err(e);
    }
    Ok(())
}
