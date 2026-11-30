//! Live numbers for LookinGlass's controller overlay and status line.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct Inner {
    /// ms each packet waited in the adapter.
    adapter: VecDeque<f32>,
    /// ms from a button press to its report going to the adapter.
    wait: VecDeque<f32>,
    /// Send times, for reports/s.
    sent: VecDeque<Instant>,
    streaming: bool,
    link_ms: f32,
    input: String,
    state: String,
    console: Option<String>,
    player: Option<u8>,
}

#[derive(Default)]
pub struct Stats(Mutex<Inner>);

impl Stats {
    pub fn adapter_delay(&self, ms: f32) {
        let mut s = self.0.lock().unwrap();
        if s.adapter.len() >= 200 {
            s.adapter.pop_front();
        }
        s.adapter.push_back(ms);
    }
    pub fn press_wait(&self, ms: f32) {
        let mut s = self.0.lock().unwrap();
        if s.wait.len() >= 60 {
            s.wait.pop_front();
        }
        s.wait.push_back(ms);
    }
    pub fn report_sent(&self) {
        let now = Instant::now();
        let mut s = self.0.lock().unwrap();
        s.sent.push_back(now);
        while s.sent.front().is_some_and(|t| now.duration_since(*t).as_secs_f32() > 1.0) {
            s.sent.pop_front();
        }
    }
    pub fn set_link_ms(&self, v: f32) {
        self.0.lock().unwrap().link_ms = v;
    }
    pub fn set_streaming(&self, v: bool) {
        self.0.lock().unwrap().streaming = v;
    }
    pub fn set_input(&self, v: &str) {
        self.0.lock().unwrap().input = v.to_string();
    }
    pub fn set_state(&self, v: &str) {
        self.0.lock().unwrap().state = v.to_string();
    }
    pub fn set_console(&self, v: Option<String>) {
        self.0.lock().unwrap().console = v;
    }
    pub fn set_player(&self, v: Option<u8>) {
        self.0.lock().unwrap().player = v;
    }

    /// One JSON line: {"type":"stats", ...}.
    pub fn json(&self, enabled: bool, bonded: bool, devices: serde_json::Value) -> String {
        let mut s = self.0.lock().unwrap();
        let now = Instant::now();
        while s.sent.front().is_some_and(|t| now.duration_since(*t).as_secs_f32() > 1.0) {
            s.sent.pop_front();
        }
        let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        serde_json::json!({
            "type": "stats",
            "t": t,
            "enabled": enabled,
            "bonded": bonded,
            "state": s.state,
            "console": s.console,
            "player": s.player,
            "connected": s.streaming,
            "link_ms": s.link_ms as f64,
            "rate": s.sent.len(),
            "mode": "single",
            "input": if s.input.is_empty() { "none" } else { s.input.as_str() },
            "adapter": s.adapter.iter().map(|v| (*v as f64 * 100.0).round() / 100.0).collect::<Vec<_>>(),
            "devices": devices,
            "wait": s.wait.iter().map(|v| (*v as f64 * 100.0).round() / 100.0).collect::<Vec<_>>(),
        })
        .to_string()
    }
}
