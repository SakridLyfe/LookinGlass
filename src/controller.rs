//! The Switch 2 controller bridge, seen from LookinGlass: live stats for the
//! overlay, and commands for the Input menu.
//!
//! The bridge is the lookinglass-pad service (src/bin/lookinglass-pad), reached
//! over /run/lookinglass/pad.sock with one JSON object per line. The Python
//! prototype (tools/switch2_pair_test.py) instead writes
//! $XDG_RUNTIME_DIR/lookinglass-controller.stats as "key value..." lines; that
//! is read when the service isn't running. Stats older than 2 s are ignored.

use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

/// The lookinglass-pad service is Linux-only, so elsewhere connecting always
/// fails and the client just stays unavailable.
#[cfg(not(unix))]
struct UnixStream(std::convert::Infallible);

#[cfg(not(unix))]
impl UnixStream {
    fn connect(_path: &str) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn try_clone(&self) -> std::io::Result<Self> {
        match self.0 {}
    }
}

#[cfg(not(unix))]
impl std::io::Read for UnixStream {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        match self.0 {}
    }
}

#[cfg(not(unix))]
impl std::io::Write for UnixStream {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        match self.0 {}
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self.0 {}
    }
}
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SOCKET: &str = "/run/lookinglass/pad.sock";

#[derive(Clone, Debug, Default)]
pub struct ControllerStats {
    pub connected: bool,
    pub link_ms: f32,
    pub rate: u32,
    /// "split" (kernel splits each report into 27-byte packets) or "single".
    pub mode: String,
    /// How the DualSense reaches the PC: "USB", "Bluetooth" or "none".
    pub input: String,
    /// Per packet: time it waited in the Bluetooth adapter (ms).
    pub adapter: Vec<f32>,
    /// Per button press: press -> report handed to the adapter (ms).
    pub wait: Vec<f32>,
    /// Service only: bridge switched on, paired, its state ("off", "pairing",
    /// "waiting", "connecting", "connected") and the console's player number.
    pub enabled: bool,
    pub bonded: bool,
    pub state: String,
    pub player: Option<u8>,
    /// Paired console address.
    pub console: Option<String>,
    /// Controllers the bridge can read.
    pub devices: Vec<Device>,
    /// The service predates controller reporting: reinstall it.
    pub outdated: bool,
    pub kbm: KbmStatus,
}

/// Keyboard-and-mouse state from the service.
#[derive(Clone, Debug, Default)]
pub struct KbmStatus {
    /// The service supports it (newer than phase 2).
    pub supported: bool,
    pub captured: bool,
    pub released: bool,
    /// "stick" or "gyro": where the mouse goes right now.
    pub mouse: String,
    pub keyboards: u32,
    pub mice: u32,
    /// Evdev codes held now (for the Key map window).
    pub held: Vec<u16>,
    /// The service takes per-game bindings.
    pub rebind: bool,
    /// The service can hold the stick for a measurement.
    pub calibrate: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub connection: String,
    pub battery: Option<u32>,
    pub charging: bool,
}

fn parse_json(line: &str) -> Option<ControllerStats> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v["type"] != "stats" {
        return None;
    }
    let nums = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect()).unwrap_or_default();
    Some(ControllerStats {
        connected: v["connected"].as_bool().unwrap_or(false),
        link_ms: v["link_ms"].as_f64().unwrap_or(0.0) as f32,
        rate: v["rate"].as_u64().unwrap_or(0) as u32,
        mode: v["mode"].as_str().unwrap_or("single").to_string(),
        input: v["input"].as_str().unwrap_or("none").to_string(),
        adapter: nums("adapter"),
        wait: nums("wait"),
        enabled: v["enabled"].as_bool().unwrap_or(false),
        bonded: v["bonded"].as_bool().unwrap_or(false),
        state: v["state"].as_str().unwrap_or("").to_string(),
        player: v["player"].as_u64().map(|p| p as u8),
        console: v["console"].as_str().map(String::from),
        outdated: v.get("devices").is_none(),
        kbm: KbmStatus {
            supported: v.get("kbm").is_some(),
            captured: v["kbm"]["captured"].as_bool().unwrap_or(false),
            released: v["kbm"]["released"].as_bool().unwrap_or(false),
            mouse: v["kbm"]["mouse"].as_str().unwrap_or("").into(),
            keyboards: v["kbm"]["keyboards"].as_u64().unwrap_or(0) as u32,
            mice: v["kbm"]["mice"].as_u64().unwrap_or(0) as u32,
            held: v["kbm"]["held"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as u16).collect()).unwrap_or_default(),
            rebind: v["kbm"]["rebind"].as_bool().unwrap_or(false),
            calibrate: v["kbm"]["calibrate"].as_bool().unwrap_or(false),
        },
        devices: v["devices"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| Device {
                        id: d["id"].as_str().unwrap_or("").into(),
                        name: d["name"].as_str().unwrap_or("Controller").into(),
                        connection: d["connection"].as_str().unwrap_or("").into(),
                        battery: d["battery"].as_u64().map(|b| b as u32),
                        charging: d["charging"].as_bool().unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Keys held now, from the service's update between stats.
fn parse_held(line: &str) -> Option<Vec<u16>> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    (v["type"] == "held").then(|| v["held"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as u16).collect()).unwrap_or_default())
}

/// Connection to the lookinglass-pad service: a background thread keeps it
/// subscribed (reconnecting every 2 s) and holds the newest stats.
#[derive(Clone, Default)]
pub struct PadClient {
    latest: Arc<Mutex<Option<(Instant, ControllerStats)>>>,
    writer: Arc<Mutex<Option<UnixStream>>>,
    /// Bumped on every (re)connect, so settings get sent again.
    generation: Arc<std::sync::atomic::AtomicU64>,
}

impl PadClient {
    pub fn start() -> Self {
        let c = Self::default();
        let me = c.clone();
        std::thread::Builder::new()
            .name("pad-client".into())
            .spawn(move || loop {
                if let Ok(s) = UnixStream::connect(SOCKET) {
                    log::info!("connected to the controller bridge service");
                    if let Ok(mut w) = s.try_clone() {
                        let _ = writeln!(w, "{}", serde_json::json!({"cmd": "subscribe"}));
                        *me.writer.lock().unwrap() = Some(w);
                        me.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    for line in BufReader::new(s).lines() {
                        let Ok(line) = line else { break };
                        if let Some(st) = parse_json(&line) {
                            *me.latest.lock().unwrap() = Some((Instant::now(), st));
                        } else if let Some(h) = parse_held(&line) {
                            if let Some((_, st)) = me.latest.lock().unwrap().as_mut() {
                                st.kbm.held = h;
                            }
                        }
                    }
                    *me.writer.lock().unwrap() = None;
                    *me.latest.lock().unwrap() = None;
                }
                std::thread::sleep(Duration::from_secs(2));
            })
            .expect("spawn pad client");
        c
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the service is reachable.
    pub fn available(&self) -> bool {
        self.writer.lock().unwrap().is_some()
    }

    /// Newest service stats (even when the bridge is off).
    pub fn stats(&self) -> Option<ControllerStats> {
        self.latest.lock().unwrap().as_ref().filter(|(t, _)| t.elapsed() < Duration::from_secs(2)).map(|(_, s)| s.clone())
    }

    /// Send one command object, e.g. json!({"cmd": "enable"}).
    pub fn send(&self, v: serde_json::Value) -> bool {
        let mut g = self.writer.lock().unwrap();
        match g.as_mut() {
            Some(w) => writeln!(w, "{v}").is_ok(),
            None => false,
        }
    }
}

fn path() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(std::path::Path::new(&dir).join("lookinglass-controller.stats"))
}

fn parse(text: &str) -> Option<ControllerStats> {
    let mut s = ControllerStats::default();
    let mut t = 0.0f64;
    let nums = |v: &str| v.split_whitespace().filter_map(|x| x.parse::<f32>().ok()).collect::<Vec<_>>();
    for line in text.lines() {
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "t" => t = v.parse().ok()?,
            "connected" => s.connected = v == "1",
            "link_ms" => s.link_ms = v.parse().unwrap_or(0.0),
            "rate" => s.rate = v.parse().unwrap_or(0),
            "mode" => s.mode = v.to_string(),
            "input" => s.input = v.to_string(),
            "adapter" => s.adapter = nums(v),
            "wait" => s.wait = nums(v),
            _ => {}
        }
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    (now - t < 2.0).then_some(s)
}

/// Stats for the overlay: the service's while its bridge is on, otherwise the
/// prototype's stats file (re-read at most every 200 ms).
#[derive(Default)]
pub struct ControllerReader {
    last: Option<Instant>,
    cached: Option<ControllerStats>,
    pub client: Option<PadClient>,
}

impl ControllerReader {
    /// Reader that also talks to the lookinglass-pad service.
    pub fn with_service() -> Self {
        Self { client: Some(PadClient::start()), ..Default::default() }
    }

    pub fn get(&mut self) -> Option<ControllerStats> {
        if let Some(s) = self.client.as_ref().and_then(|c| c.stats()).filter(|s| s.enabled) {
            return Some(s);
        }
        if self.last.is_none_or(|t| t.elapsed() >= Duration::from_millis(200)) {
            self.last = Some(Instant::now());
            self.cached = path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse(&t));
        }
        self.cached.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_update_between_stats() {
        assert_eq!(parse_held(r#"{"type":"held","held":[17,57]}"#), Some(vec![17, 57]));
        assert_eq!(parse_held(r#"{"type":"held","held":[]}"#), Some(vec![]));
        assert_eq!(parse_held(r#"{"type":"ok"}"#), None);
    }

    #[test]
    fn parses_fresh_and_rejects_stale() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        let text = format!(
            "t {now:.3}\nconnected 1\nlink_ms 5.00\nrate 59\nmode split\ninput USB\nadapter 9.5 10.1\nwait 0.40 2.10 1.0\n"
        );
        let s = parse(&text).unwrap();
        assert!(s.connected);
        assert_eq!(s.rate, 59);
        assert_eq!(s.mode, "split");
        assert_eq!(s.input, "USB");
        assert_eq!(s.adapter, vec![9.5, 10.1]);
        assert_eq!(s.wait.len(), 3);
        assert!(parse(&format!("t {:.3}\nconnected 1\n", now - 10.0)).is_none());
        assert!(parse("adapter \nwait \n").is_none());
    }
}
