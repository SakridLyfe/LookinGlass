//! Vblank-phase pacing for fixed-refresh (non-VRR) outputs.
//!
//! Without VRR, a 60 Hz source on a 240 Hz display drifts slowly in phase
//! against the compositor's latch deadline. When the phase sits near that
//! deadline, tiny timing noise makes consecutive frames alternately catch
//! and miss a refresh. The result is 12.5/20.8 ms intervals instead of a
//! steady 16.7 ms: judder.
//!
//! From presentation feedback we learn the vblank grid and where the
//! compositor's deadline sits, measured as "time left before the next vblank
//! when we presented". If a frame would present inside the ambiguous zone
//! around the deadline, we hold it until just after the vblank. It then
//! lands on the same refresh it would have reached by missing, so this adds
//! no latency over the miss case. Hysteresis keeps us on one side of the
//! deadline, so judder shrinks from "every other frame" to one blip each
//! time the slow phase drift crosses the deadline. With VRR, presents are
//! never late, so no deadline is learned and nothing is ever held.

use std::collections::VecDeque;

const HIST: usize = 600;
const MARGIN_MS: f64 = 0.3;
const HYSTERESIS_MS: f64 = 0.5;
const AFTER_VBLANK_MS: f64 = 0.3;
/// A fixed-refresh display can't show a frame before the next vblank; one
/// that appears more than this much earlier means VRR.
const EARLY_TOLERANCE_MS: f64 = 0.25;
const GRID_WINDOW: usize = 120;
/// A learned "ambiguous zone" wider than this is noise, not a deadline.
const MAX_ZONE_HALF_MS: f64 = 0.75;
/// Feedback flag (beyond wp_presentation's kinds): the platform knows this
/// frame flipped at a fixed-grid vblank, not on arrival (DXGI: the vblank
/// began after the present). Never set on Wayland.
pub const FLAG_ON_GRID: u32 = 0x100;

#[derive(Default)]
pub struct Pacer {
    pub enabled: bool,
    anchor: Option<u64>,
    refresh: u64,
    /// (ms to vblank at present, extra refreshes before it was shown)
    hist: VecDeque<(f64, i64)>,
    /// Learned deadline: presents with more than this many ms left before
    /// vblank make it; fewer miss. (centre, half-width of the ambiguous zone)
    deadline: Option<(f64, f64)>,
    late: bool,
    /// Recent scanouts: did each respect the fixed refresh grid (shown no
    /// earlier than the predicted next vblank)? Under VRR frames flip as soon
    /// as they arrive, the grid (and any deadline learned from it) is
    /// meaningless, and pacing must stay off.
    on_grid: VecDeque<bool>,
    /// VRR seen on this output/mode: stays set until `reset` (fullscreen
    /// toggled, refresh changed). A VRR flip can occasionally land on the
    /// grid, so a rolling vote alone would let pacing switch back on.
    vrr_latched: bool,
    /// Recent present → on-screen times (ms).
    lat: VecDeque<f64>,
    /// Recent frames: did the platform confirm a fixed-grid flip
    /// (`FLAG_ON_GRID`)? Then the VRR guesses below don't apply: without a
    /// compositor (Windows fullscreen) a fixed-refresh flip can come right
    /// after the present and look like VRR.
    confirmed: VecDeque<bool>,
    pub held: u64,
    pub held_ns: u64,
    pub switches: u64,
}

impl Pacer {
    pub fn new(enabled: bool) -> Self {
        Pacer { enabled, ..Default::default() }
    }

    /// Time (ms) until the next predicted vblank.
    pub fn time_to_vblank(&self, now: u64) -> Option<f64> {
        let a = self.anchor?;
        if self.refresh == 0 {
            return None;
        }
        let r = self.refresh as i64;
        let rem = (now as i64 - a as i64).rem_euclid(r);
        Some((r - rem) as f64 / 1e6)
    }

    /// Is the refresh an integer divisor of the source period (e.g. 60 Hz on
    /// 60/120/240 Hz)? Otherwise the cadence is inherently uneven (60 on
    /// 144 Hz) and holding frames would only add latency.
    pub fn integer_ratio(&self, source_period_ns: u64) -> bool {
        if self.refresh == 0 {
            return false;
        }
        let ratio = source_period_ns as f64 / self.refresh as f64;
        ratio >= 0.98 && (ratio - ratio.round()).abs() < 0.01
    }

    /// Confirmed fixed-refresh output: enough recent scanouts, nearly all on
    /// the vblank grid.
    pub fn fixed_grid(&self) -> bool {
        !self.vrr_latched
            && self.on_grid.len() >= GRID_WINDOW / 2
            && self.on_grid.iter().filter(|&&g| !g).count() * 50 < self.on_grid.len()
    }

    /// Forget everything learned (call when the output or its mode changes).
    pub fn reset(&mut self) {
        let (enabled, held, held_ns, switches) = (self.enabled, self.held, self.held_ns, self.switches);
        *self = Pacer { enabled, held, held_ns, switches, ..Default::default() };
    }

    /// Short state for the performance overlay.
    pub fn mode_str(&self) -> &'static str {
        if self.vrr_like() {
            "VRR"
        } else if self.fixed_grid() {
            if self.enabled { "fixed refresh, paced" } else { "fixed refresh" }
        } else {
            "measuring…"
        }
    }

    pub fn vrr_like(&self) -> bool {
        self.vrr_latched
    }

    /// The platform says (nearly) every recent frame flipped on the grid.
    fn platform_fixed(&self) -> bool {
        self.confirmed.len() >= 30 && self.confirmed.iter().filter(|&&c| c).count() * 10 >= self.confirmed.len() * 9
    }

    /// Decide how long to hold a present that is about to happen at `now`.
    pub fn hold_ns(&mut self, now: u64, source_period_ns: u64) -> u64 {
        if !self.enabled || !self.fixed_grid() || !self.integer_ratio(source_period_ns) {
            self.late = false;
            return 0;
        }
        let (Some(d), Some((l, w))) = (self.time_to_vblank(now), self.deadline) else {
            return 0;
        };
        let zone_hi = l + w + MARGIN_MS;
        let was = self.late;
        self.late = if self.late { d < zone_hi + HYSTERESIS_MS } else { d < zone_hi };
        if self.late != was {
            self.switches += 1;
            log::debug!("pacing: {} (d={d:.2} ms, deadline {l:.2}±{w:.2})", if self.late { "hold" } else { "direct" });
        }
        if self.late && d > l - w - MARGIN_MS {
            // Might make the next vblank or might not: wait it out.
            let ns = ((d + AFTER_VBLANK_MS) * 1e6) as u64;
            self.held += 1;
            self.held_ns += ns;
            ns
        } else {
            0
        }
    }

    /// Feed back one presented frame.
    pub fn observe(&mut self, t_present: u64, d_ms: f32, t_shown: u64, refresh_ns: u32, flags: u32) {
        let vsync = flags & 1 != 0;
        if refresh_ns == 0 || !vsync {
            return;
        }
        self.anchor = Some(t_shown);
        if self.refresh != 0 && self.refresh != refresh_ns as u64 {
            self.reset();
        }
        self.confirmed.push_back(flags & FLAG_ON_GRID != 0);
        if self.confirmed.len() > GRID_WINDOW {
            self.confirmed.pop_front();
        }
        let platform_fixed = self.platform_fixed();
        self.refresh = refresh_ns as u64;
        if d_ms.is_nan() {
            return;
        }
        let latency = (t_shown as i64 - t_present as i64) as f64 / 1e6;
        self.lat.push_back(latency);
        if self.lat.len() > 60 {
            self.lat.pop_front();
        }
        // Second VRR signal: under VRR a frame flips well under one refresh
        // after present; a fixed-refresh compositor (KWin) adds at least a
        // refresh. At 60 Hz on a 240 Hz-max panel VRR flips also land on the
        // 240 Hz grid, so the "shown early" test alone can miss VRR.
        if !self.vrr_latched && !platform_fixed && self.lat.len() >= 30 {
            let mut v: Vec<f64> = self.lat.iter().copied().collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            if v[v.len() / 2] < 0.3 * self.refresh as f64 / 1e6 {
                self.vrr_latched = true;
                self.late = false;
                self.hist.clear();
                if self.deadline.take().is_some() {
                    log::info!("pacing: VRR detected (flips right after present); pacing off for this output");
                }
            }
        }
        // With the platform's word for it, an "early" flip is a prediction
        // error, not VRR.
        self.on_grid.push_back(platform_fixed || latency + EARLY_TOLERANCE_MS >= d_ms as f64);
        if self.on_grid.len() > GRID_WINDOW {
            self.on_grid.pop_front();
        }
        // A fixed-refresh display never shows a frame before the next vblank;
        // if ≥10 % of recent frames did, this is VRR. Latch it.
        let early = self.on_grid.iter().filter(|&&g| !g).count();
        if !self.vrr_latched && !platform_fixed && self.on_grid.len() >= 30 && early * 10 >= self.on_grid.len() {
            self.vrr_latched = true;
            self.late = false;
            self.hist.clear();
            if self.deadline.take().is_some() || self.held > 0 {
                log::info!("pacing: VRR detected; pacing off for this output");
            }
        }
        if !self.fixed_grid() {
            // VRR (or not yet confirmed): nothing to learn.
            if self.vrr_like() && self.deadline.take().is_some() {
                log::info!("pacing: scanouts are off the refresh grid (VRR); pacing off");
                self.hist.clear();
            }
            return;
        }
        let d = d_ms as f64;
        let r_ms = self.refresh as f64 / 1e6;
        // Whole refreshes between the next vblank and the one it hit. The
        // compositor may always add a fixed pipeline depth (KWin: 1), so
        // "made" means the minimum seen, "missed" means more than that.
        let extra = ((latency - d) / r_ms).round() as i64;
        self.hist.push_back((d, extra));
        if self.hist.len() > HIST {
            self.hist.pop_front();
        }
        let kmin = self.hist.iter().map(|h| h.1).min().unwrap_or(0);
        // Percentiles, not min/max: an occasional compositor stall makes a
        // frame "miss" with plenty of slack and must not widen the zone.
        let mut made: Vec<f64> = self.hist.iter().filter(|h| h.1 == kmin).map(|h| h.0).collect();
        let mut missed: Vec<f64> = self.hist.iter().filter(|h| h.1 > kmin).map(|h| h.0).collect();
        if made.len() < 20 || missed.len() < 5 {
            return;
        }
        made.sort_by(|a, b| a.partial_cmp(b).unwrap());
        missed.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let made_lo = made[made.len() / 50];
        let missed_hi = missed[missed.len() - 1 - missed.len() / 20];
        let (lo, hi) = if missed_hi < made_lo { (missed_hi, made_lo) } else { (made_lo, missed_hi) };
        let centre = (lo + hi) / 2.0;
        let half = if missed_hi < made_lo { 0.0 } else { (hi - lo) / 2.0 };
        if half > MAX_ZONE_HALF_MS {
            // No clean boundary: the compositor isn't missing on a fixed
            // deadline, so holding frames would only add latency.
            if self.deadline.take().is_some() {
                log::info!("pacing: no stable compositor deadline (±{half:.2} ms); pacing paused");
            }
            return;
        }
        if self.deadline.is_none() {
            log::info!("pacing: compositor deadline ≈ {centre:.2} ms before vblank (±{half:.2})");
        }
        self.deadline = Some((centre, half));
    }

    pub fn describe(&self) -> String {
        if !self.enabled {
            return "phase pacing: off".into();
        }
        if self.vrr_like() {
            return format!("phase pacing: idle (VRR: scanouts follow the source); held {} frames", self.held);
        }
        if self.refresh > 0 && self.held == 0 && self.deadline.is_some() && !self.integer_ratio(16_666_667) {
            return format!(
                "phase pacing: inactive ({:.1} Hz refresh is not a multiple of the source rate)",
                1e9 / self.refresh as f64
            );
        }
        match self.deadline {
            None => "phase pacing: idle (no missed deadlines seen; VRR or ample slack)".into(),
            Some((l, w)) => format!(
                "phase pacing: deadline ≈ {l:.2}±{w:.2} ms before vblank; held {} frames (mean {:.2} ms), {} mode switches",
                self.held,
                if self.held > 0 { self.held_ns as f64 / self.held as f64 / 1e6 } else { 0.0 },
                self.switches
            ),
        }
    }
}
