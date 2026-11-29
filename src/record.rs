//! Recording and instant replay via GPU Screen Recorder, reading the capture
//! card directly (native resolution; no cursor, menu or notifications).
//!
//! GSR runs as a second V4L2 client next to the viewer. Its V4L2 input only
//! takes YUYV (or MJPEG), and the card's format is device-wide, so the card
//! has to be in YUYV; main.rs switches it on demand.
//!
//! One GSR process at a time:
//! - plain recording:  `-o <file>`, stopped with SIGINT (saves the file)
//! - instant replay:   `-r <secs> -o <dir> -ro <dir>`; SIGUSR1 saves the
//!   replay, SIGRTMIN starts/stops a regular recording alongside it,
//!   SIGINT stops it (discarding the buffer).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use crate::overlay::RecStatus as Status;

pub struct Settings {
    pub device: String,
    pub card_name: String,
    pub dir: PathBuf,
    pub replay_secs: u32,
    /// None = detect the card's own input; Some("none") = no audio.
    pub audio: Option<String>,
}

struct Proc {
    child: Child,
    replay: bool,
    started: Instant,
    /// Regular recording in progress (plain mode: always; replay mode: via SIGRTMIN).
    rec_started: Option<Instant>,
    stopping: bool,
}

pub struct Recorder {
    s: Settings,
    audio: Option<String>,
    gsr: Option<PathBuf>,
    proc: Option<Proc>,
    want_record: bool,
    want_replay: bool,
    restart_at: Option<Instant>,
    failures: u32,
    note: Option<String>,
    stderr_tail: Arc<Mutex<Vec<String>>>,
}

fn which(cmd: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| PathBuf::from(d).join(cmd))
        .find(|p| p.is_file())
}

/// Local time as YYYY-MM-DD_HH-MM-SS (same style as GSR's own file names).
fn timestamp() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

pub fn notify(text: &str, icon: &str) {
    if let Some(n) = which("gsr-notify") {
        let _ = Command::new(n)
            .args(["--text", text, "--timeout", "2.5", "--icon", icon])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

impl Recorder {
    pub fn new(s: Settings) -> Self {
        let gsr = which("gpu-screen-recorder");
        let note = gsr.is_none().then(|| "gpu-screen-recorder is not installed".to_string());
        let audio = match s.audio.as_deref() {
            Some("none") => None,
            Some(a) => Some(a.to_string()),
            None => gsr.as_ref().and_then(|g| find_card_audio(g, &s.card_name)),
        };
        match &audio {
            Some(a) => log::info!("recording: audio from {a}"),
            None if gsr.is_some() => log::warn!("recording: no audio input found for '{}'; recording video only", s.card_name),
            None => {}
        }
        Recorder {
            s,
            audio,
            gsr,
            proc: None,
            want_record: false,
            want_replay: false,
            restart_at: None,
            failures: 0,
            note,
            stderr_tail: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn status(&self) -> Status {
        let p = self.proc.as_ref().filter(|p| !p.stopping);
        Status {
            available: self.gsr.is_some(),
            recording: p.and_then(|p| p.rec_started).map(|t| t.elapsed().as_secs_f64()),
            replay: p.filter(|p| p.replay).map(|p| p.started.elapsed().as_secs_f64()),
            replay_secs: self.s.replay_secs,
            note: self.note.clone(),
        }
    }

    pub fn active(&self) -> bool {
        self.want_record || self.want_replay
    }

    fn spawn(&mut self, replay: bool) -> bool {
        let Some(gsr) = self.gsr.clone() else { return false };
        if let Err(e) = std::fs::create_dir_all(&self.s.dir) {
            self.note = Some(format!("can't create {}: {e}", self.s.dir.display()));
            return false;
        }
        let mut cmd = Command::new(gsr);
        cmd.args(["-w", &self.s.device, "-f", "60", "-k", "hevc", "-q", "very_high", "-c", "mp4", "-ac", "aac"]);
        if let Some(a) = &self.audio {
            cmd.args(["-a", a]);
        }
        let dir = self.s.dir.to_string_lossy().into_owned();
        let file = self.s.dir.join(format!("LookinGlass_{}.mp4", timestamp()));
        if replay {
            cmd.args(["-r", &self.s.replay_secs.to_string(), "-replay-storage", "ram", "-o", &dir, "-ro", &dir]);
        } else {
            cmd.arg("-o").arg(&file);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                // GSR prints saved file paths on stdout; keep stderr for errors.
                if let Some(out) = child.stdout.take() {
                    std::thread::spawn(move || {
                        use std::io::BufRead;
                        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                            log::info!("gsr: {line}");
                            // Recordings get their own "saved" pop-up on stop.
                            if line.ends_with(".mp4") && line.rsplit('/').next().is_some_and(|n| n.starts_with("Replay")) {
                                let name = line.rsplit('/').next().unwrap_or(&line).to_string();
                                notify(&format!("Saved {name}"), "replay");
                            }
                        }
                    });
                }
                if let Some(err) = child.stderr.take() {
                    let tail = self.stderr_tail.clone();
                    std::thread::spawn(move || {
                        use std::io::BufRead;
                        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                            log::debug!("gsr: {line}");
                            let mut t = tail.lock().unwrap();
                            t.push(line);
                            let n = t.len();
                            if n > 20 {
                                t.drain(..n - 20);
                            }
                        }
                    });
                }
                log::info!(
                    "recording: started gpu-screen-recorder ({}), pid {}",
                    if replay { format!("instant replay, last {} s", self.s.replay_secs) } else { file.display().to_string() },
                    child.id()
                );
                self.proc = Some(Proc {
                    child,
                    replay,
                    started: Instant::now(),
                    rec_started: (!replay).then(Instant::now),
                    stopping: false,
                });
                self.note = None;
                true
            }
            Err(e) => {
                self.note = Some(format!("failed to start gpu-screen-recorder: {e}"));
                false
            }
        }
    }

    fn signal(&self, sig: i32) {
        if let Some(p) = &self.proc {
            unsafe { libc::kill(p.child.id() as i32, sig) };
        }
    }

    pub fn start_recording(&mut self) {
        self.want_record = true;
        match &mut self.proc {
            Some(p) if p.replay && p.rec_started.is_none() => {
                p.rec_started = Some(Instant::now());
                self.signal(libc::SIGRTMIN());
            }
            Some(_) => {}
            None => {
                if !self.spawn(false) {
                    self.want_record = false;
                    return;
                }
            }
        }
        notify("Recording started", "record");
    }

    pub fn stop_recording(&mut self) {
        self.want_record = false;
        let Some(p) = &mut self.proc else { return };
        if p.replay {
            if p.rec_started.take().is_some() {
                self.signal(libc::SIGRTMIN());
                notify("Recording saved", "record");
            }
        } else {
            p.stopping = true;
            self.signal(libc::SIGINT);
            notify("Recording saved", "record");
        }
    }

    pub fn start_replay(&mut self) {
        if self.proc.as_ref().is_some_and(|p| !p.replay) {
            self.note = Some("stop the recording before starting instant replay".into());
            return;
        }
        self.want_replay = true;
        if self.proc.is_none() {
            if !self.spawn(true) {
                self.want_replay = false;
                return;
            }
            notify(&format!("Instant replay on ({} s)", self.s.replay_secs), "replay");
        }
    }

    pub fn stop_replay(&mut self) {
        if self.proc.as_ref().is_some_and(|p| p.rec_started.is_some()) {
            self.note = Some("stop the recording before turning instant replay off".into());
            return;
        }
        self.want_replay = false;
        if let Some(p) = &mut self.proc {
            if p.replay {
                p.stopping = true;
                self.signal(libc::SIGINT);
                notify("Instant replay off", "replay");
            }
        }
    }

    pub fn save_replay(&mut self) {
        if self.proc.as_ref().is_some_and(|p| p.replay && !p.stopping) {
            self.signal(libc::SIGUSR1);
            log::info!("recording: saving replay");
        } else {
            self.note = Some("instant replay is off".into());
        }
    }

    /// Reap the child, restart after unexpected exits. Call periodically.
    pub fn poll(&mut self, card_ready: bool) {
        if let Some(p) = &mut self.proc {
            if let Ok(Some(st)) = p.child.try_wait() {
                let was_stopping = p.stopping;
                self.proc = None;
                if was_stopping {
                    log::info!("recording: gpu-screen-recorder finished ({st})");
                } else {
                    let tail = self.stderr_tail.lock().unwrap().iter().rev().find(|l| l.contains("error")).cloned();
                    let msg = format!("gpu-screen-recorder exited ({st}){}", tail.map(|t| format!(": {t}")).unwrap_or_default());
                    log::warn!("recording: {msg}");
                    self.note = Some(msg);
                    self.failures += 1;
                    if self.active() {
                        let backoff = Duration::from_secs(2u64.saturating_pow(self.failures.min(5)));
                        self.restart_at = Some(Instant::now() + backoff);
                    }
                }
            }
        }
        if self.proc.is_none() && self.active() && card_ready && self.restart_at.is_some_and(|t| Instant::now() >= t) {
            self.restart_at = None;
            self.relaunch();
        }
        if self.proc.as_ref().is_some_and(|p| p.started.elapsed() > Duration::from_secs(10)) {
            self.failures = 0;
        }
    }

    fn relaunch(&mut self) {
        let (rec, replay) = (self.want_record, self.want_replay);
        if replay {
            if self.spawn(true) && rec {
                if let Some(p) = &mut self.proc {
                    p.rec_started = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(300));
                self.signal(libc::SIGRTMIN());
            }
        } else if rec {
            self.spawn(false);
        }
    }

    /// The source changed size: GSR's stream is locked to the old size, so
    /// stop it (saving what it has) and start again in a new file/buffer.
    pub fn restart_for_source_change(&mut self) {
        if self.proc.is_none() {
            return;
        }
        log::info!("recording: source changed, restarting gpu-screen-recorder");
        self.stop_blocking(Duration::from_secs(3));
        self.restart_at = Some(Instant::now() + Duration::from_millis(500));
    }

    fn stop_blocking(&mut self, timeout: Duration) {
        if let Some(mut p) = self.proc.take() {
            if p.replay && p.rec_started.is_some() {
                unsafe { libc::kill(p.child.id() as i32, libc::SIGRTMIN()) };
                std::thread::sleep(Duration::from_millis(500));
            }
            unsafe { libc::kill(p.child.id() as i32, libc::SIGINT) };
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = p.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            log::warn!("recording: gpu-screen-recorder didn't stop, killing it");
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }

    /// On exit: stop and let GSR finish writing files.
    pub fn shutdown(&mut self) {
        self.want_record = false;
        self.want_replay = false;
        self.stop_blocking(Duration::from_secs(5));
    }

    pub fn dir(&self) -> &std::path::Path {
        &self.s.dir
    }
}

/// Find the capture card's own audio input in GSR's device list.
fn find_card_audio(gsr: &PathBuf, card_name: &str) -> Option<String> {
    let out = Command::new(gsr).arg("--list-audio-devices").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let key = card_name.trim();
    if key.is_empty() {
        return None;
    }
    text.lines()
        .filter_map(|l| l.split_once('|'))
        .find(|(name, desc)| !name.ends_with(".monitor") && desc.contains(key))
        .map(|(name, _)| name.to_string())
}
