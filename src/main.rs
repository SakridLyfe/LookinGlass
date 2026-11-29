//! LookinGlass: a low-latency, frame-driven viewer for HDMI capture cards.
//!
//! Every captured frame is uploaded and presented as soon as it is dequeued;
//! there is no render tick. See README.md.

mod capture;
mod clock;
mod feedback;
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

    fn set_fullscreen(&self, el: &ActiveEventLoop, on: bool) {
        let Some(r) = &self.renderer else { return };
        if on {
            let m = self.monitor(el).or_else(|| r.window.current_monitor());
            r.window.set_fullscreen(Some(Fullscreen::Borderless(m)));
        } else {
            r.window.set_fullscreen(None);
        }
        r.window.set_cursor_visible(!on);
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
        if self.args.fullscreen {
            window.set_cursor_visible(false);
        }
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
        let r = render::Renderer::new(&self.instance, window, self.args.present, self.args.latency)?;
        self.renderer = Some(r);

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

    fn on_frame(&mut self) {
        let Some(frame) = self.mailbox.take() else { return };
        let t_take = now_ns();
        let Some(r) = self.renderer.as_mut() else { return };

        // Windowed and sized to the old source: follow the new source size.
        if self.last_format.is_some_and(|f| (f.width, f.height) != (frame.format.width, frame.format.height)) {
            let old = self.last_format.unwrap();
            let sz = r.window.inner_size();
            log::info!("source changed: {old} -> {}", frame.format);
            if r.window.fullscreen().is_none() && (sz.width, sz.height) == (old.width, old.height) {
                let _ = r.window.request_inner_size(PhysicalSize::new(frame.format.width, frame.format.height));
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
        match r.render(|| {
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

    fn user_event(&mut self, _el: &ActiveEventLoop, ev: UserEvent) {
        match ev {
            UserEvent::Frame => self.on_frame(),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(sz) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(sz.width, sz.height);
                    r.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                // Frames drive presentation. Only repaint here when frames
                // are not flowing (startup, no signal, resize while paused).
                if now_ns().saturating_sub(self.last_present_ns) > 100_000_000 {
                    if let Some(r) = &mut self.renderer {
                        let _ = r.render(|| {});
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed && !event.repeat => {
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
        el.set_control_flow(ControlFlow::WaitUntil(
            std::time::Instant::now() + std::time::Duration::from_millis(250),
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
    };
    app.stats.warmup = app.args.warmup;
    app.pacer.enabled = app.args.pace;
    event_loop.run_app(&mut app)?;
    if let Some(e) = app.fatal {
        return Err(e);
    }
    Ok(())
}
