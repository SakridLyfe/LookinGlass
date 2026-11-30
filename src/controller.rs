//! Stats from the Switch 2 controller bridge (tools/switch2_pair_test.py),
//! shown in the performance overlay. The bridge writes
//! $XDG_RUNTIME_DIR/lookinglass-controller.stats a few times a second as
//! "key value..." lines; it's ignored once it's more than 2 s old.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// Re-reads the stats file at most every 200 ms.
#[derive(Default)]
pub struct ControllerReader {
    last: Option<Instant>,
    cached: Option<ControllerStats>,
}

impl ControllerReader {
    pub fn get(&mut self) -> Option<ControllerStats> {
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
