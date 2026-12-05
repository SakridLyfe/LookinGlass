//! Per-frame timing records and the exit summary.

use crate::feedback::Feedback;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, Default)]
pub struct Record {
    pub sequence: u32,
    pub generation: u64,
    /// Driver capture timestamp.
    pub t_capture: u64,
    /// Userspace DQBUF.
    pub t_dequeue: u64,
    /// Render thread took the frame from the mailbox.
    pub t_take: u64,
    /// write_texture returned (data is in the GPU upload heap).
    pub t_upload: u64,
    /// Swapchain image acquired.
    pub t_acquire: u64,
    /// queue.submit returned.
    pub t_submit: u64,
    /// queue.present returned.
    pub t_present: u64,
    /// Compositor scanout time (wp_presentation), if reported.
    pub t_shown: Option<u64>,
    pub refresh_ns: u32,
    pub fb_flags: u32,
    pub discarded: bool,
    /// Predicted ms to the next vblank at present time (NaN = unknown/held).
    pub d_ms: f32,
    /// How long phase pacing held this present (ns).
    pub held_ns: u64,
    /// Estimated audio capture → speaker latency at this frame (ms; NaN = no audio).
    pub audio_ms: f32,
    /// Time the frame waited for its A/V sync presentation slot (ns).
    pub sync_ns: u64,
}

#[derive(Default)]
pub struct Stats {
    pub records: Vec<Record>,
    pub warmup: usize,
}

fn ms(ns: i64) -> f64 {
    ns as f64 / 1e6
}

struct Dist {
    v: Vec<f64>,
}

impl Dist {
    fn new(mut v: Vec<f64>) -> Self {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Dist { v }
    }
    fn q(&self, p: f64) -> f64 {
        if self.v.is_empty() {
            return f64::NAN;
        }
        let i = ((self.v.len() - 1) as f64 * p).round() as usize;
        self.v[i]
    }
    fn mean(&self) -> f64 {
        self.v.iter().sum::<f64>() / self.v.len() as f64
    }
    fn sd(&self) -> f64 {
        let m = self.mean();
        (self.v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / self.v.len() as f64).sqrt()
    }
    fn row(&self, name: &str) -> String {
        if self.v.is_empty() {
            return format!("  {name:<26} (no data)\n");
        }
        format!(
            "  {name:<26} {:>8.3} {:>8.3} {:>8.3} {:>8.3}   n={}\n",
            self.q(0.5),
            self.q(0.99),
            self.v[self.v.len() - 1],
            self.mean(),
            self.v.len()
        )
    }
}

impl Stats {
    pub fn push(&mut self, r: Record) -> usize {
        self.records.push(r);
        self.records.len() - 1
    }

    pub fn apply_feedback(&mut self, tag: usize, fb: Feedback) {
        if let Some(r) = self.records.get_mut(tag) {
            match fb {
                Feedback::Presented { t_ns, refresh_ns, flags } => {
                    r.t_shown = Some(t_ns);
                    r.refresh_ns = refresh_ns;
                    r.fb_flags = flags;
                }
                Feedback::Discarded => r.discarded = true,
            }
        }
    }

    fn steady(&self, from: usize) -> &[Record] {
        let start = from.max(self.warmup).min(self.records.len());
        &self.records[start..]
    }

    /// One-line live status over records[from..].
    pub fn live_line(&self, from: usize, secs: f64) -> String {
        let r = &self.records[from.min(self.records.len())..];
        let shown: Vec<f64> = r
            .iter()
            .filter_map(|r| r.t_shown.map(|s| ms(s as i64 - r.t_capture as i64)))
            .collect();
        let d = Dist::new(shown);
        format!(
            "{:.1} fps presented, capture->screen p50 {:.2} ms p99 {:.2} ms",
            r.len() as f64 / secs,
            d.q(0.5),
            d.q(0.99)
        )
    }

    pub fn summary(&self, header: &str, counters: &str) -> String {
        let r = self.steady(0);
        let mut s = String::new();
        let _ = writeln!(s, "\n=== {} summary ===\nbuild: {}\n{header}", crate::paths::APP_NAME, crate::paths::build_desc());
        if r.len() < 2 {
            let _ = writeln!(s, "not enough frames ({})", r.len());
            return s;
        }
        let span = ms(r[r.len() - 1].t_capture as i64 - r[0].t_capture as i64) / 1000.0;
        let pairs = || r.windows(2).filter(|w| w[0].generation == w[1].generation);
        let cap_iv = Dist::new(
            pairs()
                .filter(|w| w[1].sequence == w[0].sequence.wrapping_add(1))
                .map(|w| ms(w[1].t_capture as i64 - w[0].t_capture as i64))
                .collect(),
        );
        let _ = writeln!(
            s,
            "presented {} frames over {:.1} s ({:.3} fps; first {} skipped as warm-up)",
            r.len(),
            span,
            (r.len() - 1) as f64 / span,
            self.warmup.min(self.records.len())
        );
        let _ = writeln!(
            s,
            "driver frame interval: mean {:.3} ms, sd {:.3} ms, p1 {:.3}, p99 {:.3}, max {:.3}",
            cap_iv.mean(),
            cap_iv.sd(),
            cap_iv.q(0.01),
            cap_iv.q(0.99),
            cap_iv.v.last().copied().unwrap_or(f64::NAN)
        );
        let _ = writeln!(s, "{counters}");
        let _ = writeln!(s, "\n  (*) excluding the phase-pacing hold");
        let _ = writeln!(s, "  stage (ms)                      p50      p99      max     mean");
        let d = |f: &dyn Fn(&Record) -> Option<i64>| Dist::new(r.iter().filter_map(f).map(ms).collect());
        s += &d(&|r| Some(r.t_dequeue as i64 - r.t_capture as i64)).row("driver ts -> dequeue");
        s += &d(&|r| Some(r.t_take as i64 - r.t_dequeue as i64)).row("dequeue -> render take");
        s += &d(&|r| Some(r.t_upload as i64 - r.t_take as i64)).row("take -> uploaded");
        s += &d(&|r| Some(r.t_acquire as i64 - r.t_upload as i64)).row("uploaded -> image acquired");
        s += &d(&|r| Some(r.t_present as i64 - r.t_acquire as i64 - r.held_ns as i64)).row("acquired -> present done*");
        s += &d(&|r| Some(r.held_ns as i64)).row("phase-pacing hold");
        s += &d(&|r| Some(r.sync_ns as i64)).row("A/V sync wait");
        s += &d(&|r| Some(r.t_present as i64 - r.t_dequeue as i64 - r.sync_ns as i64 - r.held_ns as i64)).row("dequeue -> present done*");
        s += &d(&|r| Some(r.t_present as i64 - r.t_capture as i64)).row("driver ts -> present done");
        s += &d(&|r| r.t_shown.map(|t| t as i64 - r.t_present as i64)).row("present done -> on screen");
        s += &d(&|r| r.t_shown.map(|t| t as i64 - r.t_capture as i64)).row("driver ts -> ON SCREEN");

        let shown_iv: Vec<f64> = pairs()
            .filter(|w| w[1].sequence == w[0].sequence.wrapping_add(1))
            .filter_map(|w| Some(ms(w[1].t_shown? as i64 - w[0].t_shown? as i64)))
            .collect();
        let n_shown = r.iter().filter(|r| r.t_shown.is_some()).count();
        let n_disc = r.iter().filter(|r| r.discarded).count();
        let n_none = r.len() - n_shown - n_disc;
        let _ = writeln!(
            s,
            "\ncompositor feedback: {n_shown} shown, {n_disc} discarded, {n_none} without feedback"
        );
        if !shown_iv.is_empty() {
            let iv = Dist::new(shown_iv);
            let nominal = cap_iv.q(0.5);
            let off2 = iv.v.iter().filter(|x| (*x - nominal).abs() > 2.0).count();
            let _ = writeln!(
                s,
                "on-screen interval: mean {:.3} ms, sd {:.3} ms, p1 {:.3}, p99 {:.3}; {} of {} \
                 intervals off by >2 ms from {:.3} (judder)",
                iv.mean(),
                iv.sd(),
                iv.q(0.01),
                iv.q(0.99),
                off2,
                iv.v.len(),
                nominal
            );
            // Histogram, 0.1 ms buckets, most common first.
            let mut h: std::collections::BTreeMap<i64, usize> = Default::default();
            for x in &iv.v {
                *h.entry((x * 10.0).round() as i64).or_default() += 1;
            }
            let mut hv: Vec<_> = h.into_iter().collect();
            hv.sort_by(|a, b| b.1.cmp(&a.1));
            let top: Vec<String> =
                hv.iter().take(6).map(|(k, n)| format!("{:.1}ms x{}", *k as f64 / 10.0, n)).collect();
            let _ = writeln!(s, "on-screen interval histogram: {}", top.join(", "));
            let refresh: Vec<u32> = r.iter().filter(|r| r.t_shown.is_some()).map(|r| r.refresh_ns).collect();
            if let Some(&rf) = refresh.last() {
                let flags = r.iter().rev().find(|r| r.t_shown.is_some()).map(|r| r.fb_flags).unwrap_or(0);
                let _ = writeln!(
                    s,
                    "compositor refresh {:.3} ms ({:.1} Hz), feedback flags 0x{flags:x} \
                     (1=vsync 2=hw_clock 4=hw_completion 8=zero_copy)",
                    rf as f64 / 1e6,
                    if rf > 0 { 1e9 / rf as f64 } else { 0.0 }
                );
            }
        }
        s
    }

    pub fn write_csv(&self, path: &str) -> std::io::Result<()> {
        let mut s = String::from(
            "sequence,generation,t_capture,t_dequeue,t_take,t_upload,t_acquire,t_submit,t_present,t_shown,refresh_ns,flags,discarded,d_ms,held_ns\n",
        );
        for r in &self.records {
            let _ = writeln!(
                s,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                r.sequence,
                r.generation,
                r.t_capture,
                r.t_dequeue,
                r.t_take,
                r.t_upload,
                r.t_acquire,
                r.t_submit,
                r.t_present,
                r.t_shown.map(|v| v.to_string()).unwrap_or_default(),
                r.refresh_ns,
                r.fb_flags,
                r.discarded as u8,
                r.d_ms,
                r.held_ns
            );
        }
        std::fs::write(path, s)
    }
}
