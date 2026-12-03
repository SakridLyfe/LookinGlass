//! Measuring a game's stick response from the picture (Controls >
//! Measure stick response): hold the right stick at a series of
//! deflections, track how fast the picture moves at each, and fit a
//! `Response`. Short vertical and diagonal pushes then tell the vertical speed
//! and whether the game treats the stick's axes separately. Only ratios to
//! full tilt matter, so no knowledge of the game is needed.

use crate::capture::{Frame, PixelFormat};
use crate::response::{Response, STILL};
use std::collections::{HashMap, VecDeque};

// ------------------------------------------------------------ picture motion

/// Small greyscale image of the part of the picture that is tracked.
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

const W: usize = 480;
/// Square cells for a 16:9 picture.
const H: usize = 156;
/// Part of the picture used, top to bottom: the upper two thirds, below the
/// top edge. The character and the HUD's bottom corners are mostly outside.
const TOP: f32 = 0.08;
const BOTTOM: f32 = 0.66;

impl Gray {
    /// Box-averaged luma (horizontally exact, every few rows vertically).
    pub fn from_frame(f: &Frame) -> Option<Self> {
        Self::from_bytes(f.data.bytes(), f.format.width as usize, f.format.height as usize, f.format.stride as usize, f.format.pixel)
    }

    pub fn from_bytes(d: &[u8], fw: usize, fh: usize, stride: usize, pixel: PixelFormat) -> Option<Self> {
        if fw < W || fh < 2 * H || d.len() < stride * fh {
            return None;
        }
        // Byte step and offset of the luma-like channel (green for BGR).
        let (step, off) = match pixel {
            PixelFormat::Yuyv => (2, 0),
            PixelFormat::Bgr24 => (3, 1),
        };
        let mut px = vec![0.0; W * H];
        for y in 0..H {
            let fy = fh as f32 * (TOP + (BOTTOM - TOP) * (y as f32 + 0.5) / H as f32);
            let row = &d[fy as usize * stride..][..fw * step];
            for x in 0..W {
                let (a, b) = (x * fw / W, (x + 1) * fw / W);
                let mut s = 0u32;
                for p in row[a * step + off..b * step].iter().step_by(step) {
                    s += *p as u32;
                }
                px[y * W + x] = s as f32 / (b - a) as f32;
            }
        }
        Some(Self { w: W, h: H, px })
    }
}

const BW: usize = 40;
const BH: usize = 24;
/// Assumed focal length (cells, ~77° wide). Turning moves the picture's edges
/// faster than its middle; shifts are converted to angles with this so that
/// which blocks match doesn't matter. It needn't be exact.
const FOCAL: f32 = 300.0;
/// Picture row (cells from the tracked part's top) of the optical centre.
const MID_Y: f32 = (0.5 - TOP) / (BOTTOM - TOP) * H as f32;

/// Shift `d` of something `x` cells from the middle, as the turn that causes
/// it (in cells at the middle of the picture), and back.
fn turn(x: f32, d: f32) -> f32 {
    (((x + d) / FOCAL).atan() - (x / FOCAL).atan()) * FOCAL
}
fn shift_at(x: f32, turn: f32) -> f32 {
    ((x / FOCAL).atan() + turn / FOCAL).tan() * FOCAL - x
}

/// Quarter-size copy, for finding large shifts.
fn quarter(g: &Gray) -> Gray {
    let (w, h) = (g.w / 4, g.h / 4);
    let mut px = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut s = 0.0;
            for yy in 0..4 {
                s += g.px[(y * 4 + yy) * g.w + x * 4..][..4].iter().sum::<f32>();
            }
            px[y * w + x] = s / 16.0;
        }
    }
    Gray { w, h, px }
}

/// Largest shift found, in quarter-size cells.
const CX: i32 = 15;
const CY: i32 = 8;

/// Rough turn (cells), from quarter-size images. (The picture as a whole moves
/// about 1.1x its middle.)
fn coarse(a: &Gray, b: &Gray) -> Option<(f32, f32)> {
    let (x0, x1) = (CX as usize, a.w - CX as usize);
    let (y0, y1) = (CY as usize, a.h - CY as usize);
    let n = ((x1 - x0) * (y1 - y0)) as f32;
    let (mut sa, mut saa) = (0.0f32, 0.0f32);
    for y in y0..y1 {
        for v in &a.px[y * a.w + x0..y * a.w + x1] {
            sa += v;
            saa += v * v;
        }
    }
    let va = saa - sa * sa / n;
    if va / n < 4.0 {
        return None;
    }
    let mut best = (-1.0f32, 0, 0);
    for dy in -CY..=CY {
        for dx in -CX..=CX {
            let (mut sb, mut sbb, mut sab) = (0.0f32, 0.0f32, 0.0f32);
            for y in y0..y1 {
                let ra = &a.px[y * a.w + x0..y * a.w + x1];
                let o = (y as i32 + dy) as usize * b.w + (x0 as i32 + dx) as usize;
                for (p, q) in ra.iter().zip(&b.px[o..o + ra.len()]) {
                    sb += q;
                    sbb += q * q;
                    sab += p * q;
                }
            }
            let vb = sbb - sb * sb / n;
            let c = if vb <= 1.0 { -1.0 } else { (sab - sa * sb / n) / (va * vb).sqrt() };
            if c > best.0 {
                best = (c, dx, dy);
            }
        }
    }
    (best.0 > 0.4).then_some((best.1 as f32 * 4.0 / 1.1, best.2 as f32 * 4.0))
}

/// Blocks of the picture that don't move with the camera (HUD): how often each
/// stood still while the rest moved.
#[derive(Default)]
struct Mask(HashMap<(usize, usize), (u32, u32)>);

impl Mask {
    fn fixed(&self, b: (usize, usize)) -> bool {
        self.0.get(&b).is_some_and(|(still, seen)| *still >= 6 && *still * 2 > *seen)
    }
}

/// Turn from `a` to `b` (cells, x and y): blocks of `a` are looked for in `b`
/// around the guessed turn, and the median of those that match is returned.
fn match_turn(a: &Gray, b: &Gray, guess: (f32, f32), mask: &mut Mask) -> Option<(f32, f32)> {
    let mut found: Vec<((usize, usize), f32, f32)> = Vec::new();
    for by in 0..a.h / BH {
        // The middle 3/4.
        for bx in 3..2 * a.w / BW - 4 {
            let (x0, y0) = (bx * BW / 2, by * BH);
            if mask.fixed((x0, y0)) {
                continue;
            }
            let (cx, cy) = ((x0 + BW / 2) as f32 - a.w as f32 / 2.0, (y0 + BH / 2) as f32 - MID_Y);
            let around = (shift_at(cx, guess.0).round() as i32, shift_at(cy, guess.1).round() as i32);
            if let Some((dx, dy)) = block_shift(a, b, x0, y0, around) {
                found.push(((x0, y0), turn(cx, dx), turn(cy, dy)));
            }
        }
    }
    if found.len() < 6 {
        return None;
    }
    let median = |mut v: Vec<f32>| {
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };
    let (mx, my) = (median(found.iter().map(|f| f.1).collect()), median(found.iter().map(|f| f.2).collect()));
    // Most blocks have to agree with the median, or it isn't one camera move.
    let tol = 0.6 + 0.25 * mx.hypot(my);
    let near: Vec<_> = found.iter().filter(|f| (f.1 - mx).hypot(f.2 - my) <= tol).collect();
    if near.len() * 2 < found.len() || near.len() < 6 {
        return None;
    }
    let n = near.len() as f32;
    Some((near.iter().map(|f| f.1).sum::<f32>() / n, near.iter().map(|f| f.2).sum::<f32>() / n))
}

/// While the picture moves a lot: which blocks stay exactly where they were?
fn vote(a: &Gray, b: &Gray, mask: &mut Mask) {
    for by in 0..a.h / BH {
        for bx in 3..2 * a.w / BW - 4 {
            let (x0, y0) = (bx * BW / 2, by * BH);
            if let Some(c) = zncc(a, b, x0, y0, 0, 0) {
                let e = mask.0.entry((x0, y0)).or_default();
                e.1 += 1;
                e.0 += (c > 0.9) as u32;
            }
        }
    }
}

/// Correlation of a block with the other image, shifted. None: nothing to see.
fn zncc(a: &Gray, b: &Gray, x0: usize, y0: usize, dx: i32, dy: i32) -> Option<f32> {
    let (x1, y1) = (x0 as i32 + dx, y0 as i32 + dy);
    if x1 < 0 || y1 < 0 || x1 as usize + BW > b.w || y1 as usize + BH > b.h {
        return None;
    }
    let n = (BW * BH) as f32;
    let (mut sa, mut saa, mut sb, mut sbb, mut sab) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for y in 0..BH {
        let ra = &a.px[(y0 + y) * a.w + x0..][..BW];
        let rb = &b.px[(y1 as usize + y) * b.w + x1 as usize..][..BW];
        for (p, q) in ra.iter().zip(rb) {
            sa += p;
            saa += p * p;
            sb += q;
            sbb += q * q;
            sab += p * q;
        }
    }
    let (va, vb) = (saa - sa * sa / n, sbb - sb * sb / n);
    // Flat blocks (sky, walls) say nothing.
    (va / n >= 9.0 && vb > 1.0).then(|| (sab - sa * sb / n) / (va * vb).sqrt())
}

/// Search radius around the guess.
const R: i32 = 4;

fn block_shift(a: &Gray, b: &Gray, x0: usize, y0: usize, (gx, gy): (i32, i32)) -> Option<(f32, f32)> {
    const N: usize = (2 * R + 1) as usize;
    let mut s = [[-1.0f32; N]; N];
    let mut best = (-1.0f32, 0usize, 0usize);
    for j in 0..N {
        for i in 0..N {
            let Some(c) = zncc(a, b, x0, y0, gx + i as i32 - R, gy + j as i32 - R) else { continue };
            s[j][i] = c;
            if c > best.0 {
                best = (c, i, j);
            }
        }
    }
    let (c, i, j) = best;
    if c < 0.8 || i == 0 || j == 0 || i + 1 == N || j + 1 == N {
        return None;
    }
    let (l, r, u, d) = (s[j][i - 1], s[j][i + 1], s[j - 1][i], s[j + 1][i]);
    if l.min(r).min(u).min(d) <= -1.0 {
        return None;
    }
    // Too flat in one direction to place (a lone horizontal or vertical edge).
    if c - l.max(r) < 0.0005 && c - l.min(r) < 0.002 || c - u.max(d) < 0.0005 && c - u.min(d) < 0.002 {
        return None;
    }
    let sub = |l: f32, r: f32| {
        let den = l - 2.0 * c + r;
        if den < -1e-6 { (0.5 * (l - r) / den).clamp(-0.5, 0.5) } else { 0.0 }
    };
    Some(((gx + i as i32 - R) as f32 + sub(l, r), (gy + j as i32 - R) as f32 + sub(u, d)))
}

type P = (f64, f64);

/// Accumulated picture position. Compares with a reference frame up to 0.3 s
/// old while the picture stays near it, so slow movement isn't lost in
/// per-frame noise.
#[derive(Default)]
pub struct Tracker {
    /// Image, its quarter, position and time.
    reference: Option<(Gray, Gray, P, f64)>,
    pos: P,
    /// Speed over the last tenth of a second or so (a game running at 30
    /// frames/s repeats every frame, so frame to frame it reads 0 half the
    /// time).
    vel: P,
    /// Recent tracked positions, for `vel`.
    hist: VecDeque<(f64, P)>,
    last_t: f64,
    mask: Mask,
}

impl Tracker {
    /// New frame at time `t` (s): (position, tracked). When the match fails
    /// the position is carried on at the last speed and `tracked` is false.
    pub fn push(&mut self, g: Gray, t: f64) -> (P, bool) {
        let dt = (t - self.last_t).max(0.0);
        self.last_t = t;
        let q = quarter(&g);
        let Some((rg, rq, base, rt)) = &self.reference else {
            self.reference = Some((g, q, self.pos, t));
            return (self.pos, true);
        };
        let (base, rt) = (*base, *rt);
        let guess = ((self.pos.0 - base.0) as f32, (self.pos.1 - base.1) as f32);
        let next = (guess.0 + (self.vel.0 * dt) as f32, guess.1 + (self.vel.1 * dt) as f32);
        // The rough whole-picture shift can't get stuck on a wrong guess; the
        // last speed is the fallback.
        let m = coarse(rq, &q)
            .and_then(|c| {
                let d = match_turn(rg, &g, c, &mut self.mask)?;
                // A far-off guess leaves out the blocks it doesn't reach.
                if (d.0 - c.0).hypot(d.1 - c.1) > 1.0 { match_turn(rg, &g, d, &mut self.mask).or(Some(d)) } else { Some(d) }
            })
            .or_else(|| match_turn(rg, &g, next, &mut self.mask))
            .or_else(|| match_turn(rg, &g, guess, &mut self.mask));
        match m {
            Some((dx, dy)) => {
                let moved = dx.hypot(dy);
                if (7.0..40.0).contains(&moved) {
                    vote(rg, &g, &mut self.mask);
                }
                let pos = (base.0 + dx as f64, base.1 + dy as f64);
                while self.hist.front().is_some_and(|h| t - h.0 > 0.3) {
                    self.hist.pop_front();
                }
                if let Some((ht, hp)) = self.hist.iter().rev().find(|h| t - h.0 >= 0.06) {
                    self.vel = ((pos.0 - hp.0) / (t - ht), (pos.1 - hp.1) / (t - ht));
                }
                self.hist.push_back((t, pos));
                self.pos = pos;
                if moved > 10.0 || t - rt > 0.3 {
                    self.reference = Some((g, q, pos, t));
                }
                (pos, true)
            }
            None => {
                self.pos = (self.pos.0 + self.vel.0 * dt, self.pos.1 + self.vel.1 * dt);
                // Keep a recent reference: the next frame may match it from
                // the carried-on position.
                if t - rt > 0.3 {
                    self.reference = Some((g, q, self.pos, t));
                }
                (self.pos, false)
            }
        }
    }
}

/// One frame of the measurement.
#[derive(Clone, Copy)]
pub struct Sample {
    t: f64,
    stick: (f32, f32),
    pos: P,
    ok: bool,
}

/// Velocity (per second) over a run, None if too much couldn't be tracked.
fn speed(run: &[Sample]) -> Option<P> {
    let bad = run.iter().filter(|s| !s.ok).count();
    if run.len() < 8 || bad * 5 > run.len() {
        return None;
    }
    let n = run.len() as f64;
    let mean = |f: &dyn Fn(&Sample) -> f64| run.iter().map(f).sum::<f64>() / n;
    let (mt, mx, my) = (mean(&|s| s.t), mean(&|s| s.pos.0), mean(&|s| s.pos.1));
    let (mut nx, mut ny, mut den) = (0.0, 0.0, 0.0);
    for s in run {
        nx += (s.t - mt) * (s.pos.0 - mx);
        ny += (s.t - mt) * (s.pos.1 - my);
        den += (s.t - mt) * (s.t - mt);
    }
    if den <= 0.0 {
        return None;
    }
    // A single wrong match is a jump, which bends the regression: the median of
    // short slopes doesn't see it (but is coarser).
    let k = (run.len() / 5).clamp(4, 8);
    let med = |f: &dyn Fn(&Sample) -> f64| {
        let mut v: Vec<f64> = run.windows(k + 1).map(|w| (f(&w[k]) - f(&w[0])) / (w[k].t - w[0].t).max(1e-3)).collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let pick = |r: f64, m: f64| if (r - m).abs() > 1.5 + 0.04 * m.abs() { m } else { r };
    Some((pick(nx / den, med(&|s| s.pos.0)), pick(ny / den, med(&|s| s.pos.1))))
}

/// The part of a vertical swing before the camera stopped at the end of its
/// range.
fn until_stopped(mut run: Vec<Sample>) -> Vec<Sample> {
    let (Some(first), Some(end)) = (run.first().map(|s| s.pos.1), run.last().map(|s| s.pos.1)) else { return run };
    let near = (0.03 * (end - first).abs()).max(1.0);
    // Up to the first sample that arrived where it ended.
    let keep = run.iter().rposition(|s| (s.pos.1 - end).abs() > near).map_or(0, |i| i + 2);
    run.truncate(keep);
    run
}

// --------------------------------------------------------------------- sweep

/// Holds (slow tilts): time for the press to reach the game and the picture to
/// come back, then the time measured (s).
const SETTLE: f64 = 0.55;
const MEASURE: f64 = 0.7;
/// Bisection steps to pin down the edge of the dead zone.
const REFINE: usize = 4;
/// Swings (everything faster): out, back through the start, back again and
/// home, so the camera stays around the view it started with. Nearby scenery
/// elsewhere would move differently from the distance (the camera circles the
/// character).
const SWING: [(f64, f32); 5] = [(0.2, 1.0), (0.4, -1.0), (0.4, 1.0), (0.2, -1.0), (0.35, 0.0)];
/// Tilts from here up are measured by swings.
const FAST: f32 = 0.42;
/// Vertical and diagonal swings: full tilt to one end of the camera's
/// vertical range first (most games limit it, some to a narrow band), then a
/// stroke away from it and one back, each measured until the camera stops.
const TO_END: f64 = 0.5;
const STROKE: f64 = 0.45;

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Hold the stick here, for at most this many ms.
    Hold((f32, f32), u64),
    /// Nothing to change.
    Wait,
    Done(Result<Response, String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Job {
    /// First full tilts: learns the HUD, not counted.
    WarmUp,
    /// Slow: right, then left.
    Hold(f32),
    Swing(f32, f32),
}

/// The measurement: feed every frame, do what `Step` says.
pub struct Sweep {
    tracker: Tracker,
    /// Still to do (last first).
    todo: Vec<Job>,
    /// After the horizontal part and its refinement.
    shape_jobs: Vec<Job>,
    total: usize,
    done: usize,
    cur: Job,
    /// Stage of the current job and when each began.
    stage: usize,
    starts: Vec<f64>,
    /// (deflection, speed, right, left), cells/s: sideways only.
    results: Vec<(f32, f64, f64, f64)>,
    refined: usize,
    retried: bool,
    /// Which end of the vertical range the vertical swings start from (stick
    /// y); swapped when one can't be measured (e.g. it faces the sky).
    end: f32,
    /// A third full tilt was measured, as the first two differed.
    extra_full: bool,
    lost: usize,
    /// (stick, velocity size) of vertical and diagonal swings.
    push_results: Vec<((f32, f32), P)>,
    stick: (f32, f32),
    /// Every frame.
    trace: Vec<Sample>,
    finished: bool,
}

impl Default for Sweep {
    fn default() -> Self {
        let mut todo = vec![Job::WarmUp, Job::WarmUp, Job::Swing(1.0, 0.0), Job::Hold(0.0)];
        todo.extend((1..=19).map(|i| i as f32 * 0.05).map(|s| if s < FAST { Job::Hold(s) } else { Job::Swing(s, 0.0) }));
        todo.push(Job::Swing(1.0, 0.0));
        todo.reverse();
        let mut shape_jobs: Vec<Job> = [0.4, 0.5, 0.6, 0.7, 0.8, 0.9].map(|y| Job::Swing(0.0, y)).to_vec();
        shape_jobs.extend([Job::Swing(0.5, 0.5), Job::Swing(0.6, 0.6), Job::Swing(-0.5, 0.5), Job::Swing(-0.6, 0.6)]);
        shape_jobs.reverse();
        Self {
            tracker: Tracker::default(),
            total: todo.len() + REFINE + shape_jobs.len(),
            cur: todo.pop().unwrap(),
            todo,
            shape_jobs,
            done: 0,
            stage: 0,
            starts: Vec::new(),
            results: Vec::new(),
            refined: 0,
            retried: false,
            end: 1.0,
            extra_full: false,
            lost: 0,
            push_results: Vec::new(),
            stick: (0.0, 0.0),
            trace: Vec::new(),
            finished: false,
        }
    }
}

impl Sweep {
    /// 0..1
    pub fn progress(&self) -> f32 {
        (self.done as f32 / self.total as f32).min(1.0)
    }

    pub fn stick(&self) -> (f32, f32) {
        self.stick
    }

    /// The stages of a job: (seconds, stick).
    fn stages(&self) -> Vec<(f64, (f32, f32))> {
        let swing = |x: f32, y: f32| SWING.iter().map(|(t, k)| (*t, (x * k, y * k))).collect();
        match self.cur {
            Job::WarmUp => swing(1.0, 0.0),
            Job::Swing(x, 0.0) => swing(x, 0.0),
            Job::Swing(x, y) => {
                let a = -self.end;
                vec![(TO_END, (0.0, self.end)), (STROKE, (x * a, y * a)), (STROKE, (-x * a, -y * a)), (0.25, (0.0, 0.0))]
            }
            Job::Hold(s) => vec![(SETTLE + MEASURE, (s, 0.0)), (SETTLE + MEASURE, (-s, 0.0))],
        }
    }

    /// The first full-tilt speed (cells/s).
    fn full(&self) -> f64 {
        self.results.iter().find(|r| r.0 == 1.0).map_or(0.0, |r| r.1)
    }

    /// Speed that counts as moving: above what standing still measured.
    fn moving(&self) -> f64 {
        let still = self.results.iter().find(|r| r.0 == 0.0).map_or(0.0, |r| r.1.abs().max(r.2.abs()).max(r.3.abs()));
        (3.0 * still).max(STILL as f64 * self.full())
    }

    /// Stick to picture delay: first full tilt until the picture moved.
    fn lag(&self) -> f64 {
        let Some(a) = self.trace.iter().position(|s| s.stick.0 == 1.0) else { return 0.12 };
        let (t0, p0) = (self.trace[a].t, self.trace[a].pos.0);
        let m = self.trace[a..].iter().find(|s| (s.pos.0 - p0).abs() > 3.0);
        m.map_or(0.12, |s| (s.t - t0).clamp(0.03, 0.25))
    }

    /// Samples in (from, to].
    fn between(&self, from: f64, to: f64) -> Vec<Sample> {
        self.trace.iter().copied().filter(|s| s.t > from && s.t <= to).collect()
    }

    fn fail(&mut self, why: &str) -> Step {
        self.finished = true;
        Step::Done(Err(why.into()))
    }

    fn begin(&mut self, job: Job) -> Step {
        self.cur = job;
        self.stage = 0;
        self.starts.clear();
        self.starts.push(self.trace.last().map_or(0.0, |s| s.t));
        self.hold_stage()
    }

    fn hold_stage(&mut self) -> Step {
        self.stick = self.stages()[self.stage].1;
        Step::Hold(self.stick, 2000)
    }

    pub fn frame(&mut self, g: Gray, t: f64) -> Step {
        if self.finished {
            return Step::Wait;
        }
        let (pos, ok) = self.tracker.push(g, t);
        self.trace.push(Sample { t, stick: self.stick, pos, ok });
        if self.starts.is_empty() {
            return self.begin(self.cur);
        }
        let stages = self.stages();
        // Half a frame early rather than late, so stage lengths stay even.
        if t - self.starts[self.stage] < stages[self.stage].0 - 0.008 {
            return Step::Wait;
        }
        self.starts.push(t);
        self.stage += 1;
        if self.stage < stages.len() {
            return self.hold_stage();
        }
        self.measured()
    }

    /// The job's stages are over: take its speeds.
    fn measured(&mut self) -> Step {
        let st = self.starts.clone();
        let lag = self.lag();
        // (velocity one way, velocity the other way)
        let (a, b) = match self.cur {
            Job::WarmUp => return self.next(),
            Job::Hold(_) => (speed(&self.between(st[0] + SETTLE, st[1])), speed(&self.between(st[1] + SETTLE, st[2]))),
            Job::Swing(_, y) => {
                // Stage one way, stage the other way. Turning sideways has no end.
                let (a, b) = if y == 0.0 { (2, 1) } else { (1, 2) };
                let w = |i: usize| {
                    let run = self.between(st[i] + lag + 0.05, st[i + 1] + lag - 0.03);
                    speed(&if y == 0.0 { run } else { until_stopped(run) })
                };
                (w(a), w(b))
            }
        };
        let (Some(a), Some(b)) = (a, b) else { return self.again_or_skip() };
        let v = ((a.0 - b.0) / 2.0, (a.1 - b.1) / 2.0);
        let off = (a.0 + b.0).hypot(a.1 + b.1);
        let size = v.0.hypot(v.1);
        // Both ways should match; if not, the tracking slipped.
        let allowed = if self.retried { 0.4 } else { 0.12 };
        let slipped = off > allowed * size && off > (0.004 * self.full()).max(1.0);
        match self.cur {
            Job::Hold(s) | Job::Swing(s, 0.0) => {
                if self.results.is_empty() && (size < 10.0 || a.0 * b.0 > 0.0) {
                    return self.fail("The camera didn't turn. Be in the game, where the right stick turns the camera, and try again");
                }
                if slipped && s > 0.0 {
                    return self.again_or_skip();
                }
                // Well slower than a smaller tilt: measure it once more.
                if s > 0.0 && !self.retried && self.results.iter().any(|r| r.0 > 0.0 && r.0 < s && v.0.abs() < 0.9 * r.1) {
                    self.retried = true;
                    return self.begin(self.cur);
                }
                self.results.push((s, v.0.abs(), a.0, b.0));
            }
            Job::Swing(x, y) => {
                if slipped {
                    return self.again_or_skip();
                }
                self.push_results.push(((x, y), (v.0.abs(), v.1.abs())));
            }
            Job::WarmUp => {}
        }
        self.next()
    }

    /// The current tilt couldn't be measured: once more, else leave it out.
    fn again_or_skip(&mut self) -> Step {
        self.lost += 1;
        if let Job::Swing(_, y) = self.cur {
            if y != 0.0 {
                self.end = -self.end;
            }
        }
        if !self.retried {
            self.retried = true;
            return self.begin(self.cur);
        }
        if self.results.is_empty() || self.lost > 24 {
            return self.fail("Couldn't follow the picture. Face a detailed view in an open place, with nothing moving, and try again");
        }
        self.next()
    }

    fn next(&mut self) -> Step {
        self.retried = false;
        self.done += 1;
        if let Some(j) = self.todo.pop() {
            return self.begin(j);
        }
        // The two full tilts differ: a third decides which one counts.
        let fulls: Vec<f64> = self.results.iter().filter(|r| r.0 == 1.0).map(|r| r.1).collect();
        if !self.extra_full && fulls.len() == 2 && (fulls[0] - fulls[1]).abs() > 0.08 * fulls[0].max(fulls[1]) {
            self.extra_full = true;
            self.total += 1;
            return self.begin(Job::Swing(1.0, 0.0));
        }
        // Bisect between the largest still and the smallest moving deflection.
        let (still, moves) = self.edge(self.moving());
        if self.refined < REFINE && moves - still > 0.004 {
            self.refined += 1;
            return self.begin(Job::Hold((still + moves) / 2.0));
        }
        self.refined = REFINE;
        self.done = self.total - self.shape_jobs.len();
        if let Some(j) = self.shape_jobs.pop() {
            return self.begin(j);
        }
        self.finished = true;
        Step::Done(self.fit())
    }

    /// (largest deflection that stands still, smallest that moves above it).
    fn edge(&self, thr: f64) -> (f32, f32) {
        let moves = self.results.iter().filter(|r| r.1 > thr).map(|r| r.0).fold(1.0f32, f32::min);
        let still = self.results.iter().filter(|r| r.0 < moves).map(|r| r.0).fold(0.0f32, f32::max);
        (still, moves)
    }

    /// The results that count: of three full tilts, the one furthest from the
    /// other two is left out.
    fn counted(&self) -> Vec<(f32, f64, f64, f64)> {
        let mut fulls: Vec<(usize, f64)> = self.results.iter().enumerate().filter(|r| r.1.0 == 1.0).map(|(i, r)| (i, r.1)).collect();
        fulls.sort_by(|a, b| a.1.total_cmp(&b.1));
        let out = match fulls[..] {
            [lo, mid, hi, ..] => Some(if mid.1 - lo.1 > hi.1 - mid.1 { lo.0 } else { hi.0 }),
            _ => None,
        };
        self.results.iter().enumerate().filter(|(i, _)| Some(*i) != out).map(|(_, r)| *r).collect()
    }

    fn fit(&self) -> Result<Response, String> {
        let results = self.counted();
        let fulls: Vec<f64> = results.iter().filter(|r| r.0 == 1.0).map(|r| r.1).collect();
        if fulls.len() < 2 || results.len() < 14 {
            return Err("Lost the picture too often to measure it. Try a more detailed view with nothing moving".into());
        }
        let (a, b) = (fulls[0], *fulls.last().unwrap());
        if (a - b).abs() > 0.15 * a.max(b) {
            return Err(format!(
                "The same stick position turned at different speeds ({:.0}% apart), so the result isn't reliable. Try again from an open place, facing a distant view",
                100.0 * (a - b).abs() / a.max(b)
            ));
        }
        let thr = self.moving();
        if thr > 0.1 * a {
            return Err("The picture moves by itself too much here. Try a place where nothing is moving".into());
        }
        // A larger tilt well slower than a smaller one: the picture misled us.
        let mut top = 0.0f64;
        let mut m: Vec<(f32, f64)> = results.iter().map(|r| (r.0, if r.1 > thr { r.1 } else { 0.0 })).collect();
        m.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (s, v) in &m {
            if *v < 0.88 * top {
                return Err(format!("The speeds don't add up at {:.0}% tilt, so the result isn't reliable. Try again from an open place, facing a distant view", s * 100.0));
            }
            top = top.max(*v);
        }
        let m: Vec<(f32, f32)> = m.into_iter().map(|(s, v)| (s, v as f32)).collect();
        let mut r = Response::fit(&m).ok_or("The measured speeds don't form a usable response")?;
        if let Some((y, yp, axial)) = self.shape(&r) {
            (r.y, r.yp, r.axial) = (y, yp, axial);
        }
        Ok(r)
    }

    /// Vertical speed at full tilt (of horizontal), the vertical curve, and
    /// whether the axes are separate, from the vertical and diagonal swings.
    /// None if they weren't clear.
    fn shape(&self, r: &Response) -> Option<(f32, f32, bool)> {
        // Full speed: what the fit called 1.
        let results = self.counted();
        let full = results.iter().filter(|p| p.0 >= r.full_at()).map(|p| p.1 as f32).sum::<f32>()
            / results.iter().filter(|p| p.0 >= r.full_at()).count().max(1) as f32;
        // Sideways speed of a diagonal: where between "each axis alone" (0)
        // and "distance from the centre" (1) is it?
        let mut d: Vec<f32> = (self.push_results.iter())
            .filter(|p| p.0.0 != 0.0)
            .map(|((s, _), v)| {
                let each = full * r.forward(s.abs());
                let round = full * r.forward(s.abs() * std::f32::consts::SQRT_2) / std::f32::consts::SQRT_2;
                if (round - each).abs() < 0.1 * each { f32::NAN } else { (v.0 as f32 - each) / (round - each) }
            })
            .filter(|d| d.is_finite())
            .collect();
        if d.is_empty() {
            return None;
        }
        d.sort_by(f32::total_cmp);
        let axial = (d[(d.len() - 1) / 2] + d[d.len() / 2]) / 2.0 < 0.5;
        // log vertical speed = log y + yp * log g, over all swings.
        let pts: Vec<(f32, f32)> = (self.push_results.iter())
            .map(|((x, y), v)| {
                let len = x.hypot(*y);
                let g = if axial { r.forward(*y) } else { r.forward(len) * y / len };
                (g, v.1 as f32 / full)
            })
            .filter(|(g, v)| *g > 0.02 && *v > 0.003)
            .map(|(g, v)| (g.ln(), v.ln()))
            .collect();
        if pts.len() < 4 {
            return None;
        }
        // Median of slopes, so one bad swing doesn't bend it.
        let med = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        let mut slopes = Vec::new();
        for (i, p) in pts.iter().enumerate() {
            for q in &pts[..i] {
                if (p.0 - q.0).abs() > 0.2 {
                    slopes.push((p.1 - q.1) / (p.0 - q.0));
                }
            }
        }
        if slopes.is_empty() {
            return None;
        }
        let yp = med(slopes);
        let y = med(pts.iter().map(|p| p.1 - yp * p.0).collect()).exp();
        log::info!("stick shape: vertical {y:.3} * g^{yp:.2}, diagonals {d:?} (0 = separate axes, 1 = round)");
        ((0.15..=3.0).contains(&y) && (0.5..=4.0).contains(&yp)).then_some((y, yp, axial))
    }

    /// Whether the vertical and diagonal swings gave an answer.
    pub fn shape_known(&self, r: &Response) -> bool {
        self.shape(r).is_some()
    }

    /// The measurement as text, for looking into bad results.
    pub fn log(&self) -> String {
        let mut s = String::from("# deflection speed right left (cells/s, 480 cells = picture width)\n");
        for r in &self.results {
            s += &format!("{:.4} {:.2} {:.2} {:.2}\n", r.0, r.1, r.2, r.3);
        }
        s += &format!("# lag {:.3} s, lost {}, HUD blocks {:?}\n# push x y: speed x y\n", self.lag(), self.lost, {
            let mut v: Vec<_> = self.tracker.mask.0.keys().copied().filter(|b| self.tracker.mask.fixed(*b)).collect();
            v.sort();
            v
        });
        for ((x, y), v) in &self.push_results {
            s += &format!("push {x:.2} {y:.2}: {:.1} {:.1}\n", v.0, v.1);
        }
        s += "# time stick x y position x y tracked\n";
        for t in &self.trace {
            s += &format!("{:.4} {:.3} {:.3} {:.3} {:.3} {}\n", t.t, t.stick.0, t.stick.1, t.pos.0, t.pos.1, t.ok as u8);
        }
        s
    }
}

// --------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    /// Random panorama (wraps sideways, 12 samples per degree).
    struct World {
        n: usize,
        rows: usize,
        px: Vec<f32>,
    }

    const PER_DEG: f64 = 12.0;

    impl World {
        fn new() -> Self {
            let (n, rows) = ((360.0 * PER_DEG) as usize, (120.0 * PER_DEG) as usize);
            let mut seed = 12345u32;
            let mut rnd = || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed % 1000) as f32 / 1000.0
            };
            let mut px = vec![90.0f32; n * rows];
            // Random boxes of many sizes, like distant scenery.
            for _ in 0..30000 {
                let (w, h) = (6 + (rnd() * 120.0) as usize, 6 + (rnd() * 90.0) as usize);
                let (x, y, v) = ((rnd() * n as f32) as usize, (rnd() * rows as f32) as usize, 30.0 + rnd() * 190.0);
                for yy in y..(y + h).min(rows) {
                    for xx in x..x + w {
                        px[yy * n + xx % n] = v;
                    }
                }
            }
            Self { n, rows, px }
        }

        /// Perspective view facing `yaw`, `pitch` degrees up, plus noise, HUD
        /// in fixed places, a moving character, sky, and grass that changes.
        fn view(&self, yaw: f64, pitch: f64, frame: u32, fov: f64) -> Gray {
            let mut g = Gray { w: W, h: H, px: vec![0.0; W * H] };
            let mid = W as f64 / 2.0;
            let f = mid / (fov / 2.0).to_radians().tan();
            let (sp, cp) = pitch.to_radians().sin_cos();
            for y in 0..H {
                let cy = -(y as f64 + 0.5 - MID_Y as f64) / f;
                for x in 0..W {
                    let cx = (x as f64 + 0.5 - mid) / f;
                    // Camera ray to world: pitch about x, then yaw.
                    let (fy, fz) = (cy * cp + sp, cp - cy * sp);
                    let az = cx.atan2(fz).to_degrees() + yaw;
                    let el = fy.atan2((cx * cx + fz * fz).sqrt()).to_degrees();
                    let u = az.rem_euclid(360.0) * PER_DEG;
                    let v = ((60.0 - el) * PER_DEG).clamp(0.0, self.rows as f64 - 2.0);
                    let (iu, iv, tu, tv) = (u as usize, v as usize, u.fract() as f32, v.fract() as f32);
                    let at = |r: usize, c: usize| self.px[r * self.n + c % self.n];
                    let top = at(iv, iu) * (1.0 - tu) + at(iv, iu + 1) * tu;
                    let bot = at(iv + 1, iu) * (1.0 - tu) + at(iv + 1, iu + 1) * tu;
                    let mut p = top * (1.0 - tv) + bot * tv;
                    if y > 125 {
                        // Grass: partly scenery, partly changing every few frames.
                        let h = ((x as u32 / 3 * 73 + y as u32 / 3 * 151 + frame / 8 * 7919).wrapping_mul(2654435761) >> 26) as f32;
                        p = 0.5 * p + h;
                    }
                    if (190..290).contains(&x) && y > 90 {
                        p = 60.0 + ((x * 7 + y * 13 + frame as usize / 6) % 40) as f32;
                    }
                    if (60..180).contains(&x) && y < 40 {
                        p = if (x / 7 + y / 6) % 2 == 0 { 220.0 } else { 40.0 };
                    }
                    let n = ((x as u32 * 31 + y as u32 * 17 + frame * 101).wrapping_mul(2654435761) >> 28) as f32;
                    g.px[y * W + x] = p + n * 0.4;
                }
            }
            g
        }
    }

    #[test]
    fn tracks_slow_and_fast_turns_in_proportion() {
        let w = World::new();
        for fov in [60.0, 75.0, 90.0] {
            let run = |dps: f64, pdps: f64| {
                let mut tr = Tracker::default();
                // A fast turn first, so the HUD is known (as the sweep does).
                for i in 0..40u32 {
                    tr.push(w.view(120.0 * i as f64 / 60.0 - 60.0, 0.0, i, fov), i as f64 / 60.0 - 10.0);
                }
                tr.reference = None;
                tr.vel = (0.0, 0.0);
                tr.hist.clear();
                let mut out = Vec::new();
                for i in 0..45u32 {
                    let t = i as f64 / 60.0;
                    let (pos, ok) = tr.push(w.view(20.0 + dps * t, pdps * (t - 0.37), i, fov), t);
                    out.push(Sample { t, stick: (0.0, 0.0), pos, ok });
                }
                speed(&out).unwrap_or_else(|| panic!("{dps} {pdps} lost"))
            };
            let full = run(120.0, 0.0).0;
            for dps in [0.5, 2.2, 5.0, 15.0, 60.0, 100.0, -40.0] {
                let r = run(dps, 0.0).0 / full;
                let want = dps / 120.0;
                eprintln!("fov {fov} {dps}: {r:.4} vs {want:.4} ({:+.1}%)", (r / want - 1.0) * 100.0);
                assert!((r - want).abs() < (0.07 * want.abs()).max(0.002), "{dps}: {r} vs {want}");
            }
            // Vertical (picture moves down when the camera looks up) and diagonal.
            let v = run(0.0, 30.0);
            let d = run(30.0, 30.0);
            eprintln!("fov {fov} up 30: {:.3}; diagonal {:.3} {:.3}", v.1 / full * 4.0, d.0 / full * 4.0, d.1 / full * 4.0);
            assert!((v.1.abs() / full.abs() * 4.0 - 1.0).abs() < 0.12 && v.0.abs() < 0.05 * v.1.abs(), "{v:?} {full}");
            assert!((d.0.abs() / full.abs() * 4.0 - 1.0).abs() < 0.12, "{d:?} {full}");
            assert!(run(0.0, 0.0).0.abs() < 0.3);
        }
    }

    /// A game at 30 frames/s (every frame shown twice) where some frames
    /// can't be matched (here: blank): the position is carried on at the speed
    /// so far, which repeated frames mustn't make 0.
    #[test]
    fn tracks_a_30_fps_game_through_unmatched_frames() {
        let w = World::new();
        let run = |dps: f64| {
            let mut tr = Tracker::default();
            let mut out = Vec::new();
            let mut lost = 0;
            for i in 0..80u32 {
                let t = i as f64 / 60.0;
                let shown = i / 2;
                let g = if shown % 5 == 4 { Gray { w: W, h: H, px: vec![128.0; W * H] } } else { w.view(20.0 + dps * (shown * 2) as f64 / 60.0, 0.0, shown, 77.0) };
                let (pos, ok) = tr.push(g, t);
                lost += !ok as u32;
                out.push(Sample { t, stick: (0.0, 0.0), pos, ok: true });
            }
            (speed(&out[10..]).map_or(f64::NAN, |v| v.0), lost)
        };
        let (slow, _) = run(5.0);
        let (fast, lost) = run(40.0);
        eprintln!("slow {slow:.1} fast {fast:.1} ratio {:.3}, lost {lost}", fast / slow);
        assert!((fast / slow / 8.0 - 1.0).abs() < 0.05, "{slow} {fast}");
    }

    #[derive(Clone, Copy)]
    struct Game {
        axial: bool,
        y: f64,
        yp: f64,
        full: f64,
        fps: u32,
        lag: f64,
        /// Vertical range (degrees) and where the camera starts in it.
        pitch: (f64, f64, f64),
    }

    const WIDE: (f64, f64, f64) = (-35.0, 35.0, 0.0);

    /// Play a whole measurement against a pretend game.
    fn play(resp: impl Fn(f32) -> f64, gm: Game) -> Result<Response, String> {
        let w = World::new();
        let mut s = Sweep::default();
        let (mut yaw, mut pitch, mut shown) = (30.0f64, gm.pitch.2, (30.0f64, gm.pitch.2));
        let mut sent: Vec<(f64, (f32, f32))> = vec![(0.0, (0.0, 0.0))];
        for i in 0..60 * 150u32 {
            let t = i as f64 / 60.0;
            let (x, y) = sent.iter().rev().find(|x| x.0 + gm.lag <= t).map_or((0.0, 0.0), |x| x.1);
            let (vx, vy) = if gm.axial {
                (resp(x.abs()) * x.signum() as f64, resp(y.abs()) * y.signum() as f64)
            } else {
                let m = x.hypot(y).max(1e-6);
                let v = resp(m.min(1.0));
                (v * (x / m) as f64, v * (y / m) as f64)
            };
            yaw += vx / 60.0;
            let vy = (vy.abs() / gm.full).powf(gm.yp) * gm.full * gm.y * vy.signum();
            pitch = (pitch + vy / 60.0).clamp(gm.pitch.0, gm.pitch.1);
            if i % (60 / gm.fps) == 0 {
                shown = (yaw, pitch);
            }
            match s.frame(w.view(shown.0, shown.1, i, 77.0), t) {
                Step::Hold(x, _) => sent.push((t, x)),
                Step::Wait => {}
                Step::Done(r) => {
                    if let Err(e) = &r {
                        eprintln!("{e}");
                    }
                    let f = resp(1.0);
                    for q in &s.results {
                        eprintln!("{:.3} {:.4} true {:.4}  ({:.1} {:.1})", q.0, q.1 / s.full(), resp(q.0) / f, q.2, q.3);
                    }
                    return r;
                }
            }
        }
        panic!("never finished");
    }

    /// Close to what Zelda measured: 16% dead zone, squared, full from 85%.
    fn zelda(s: f32) -> f64 {
        if s <= 0.165 { 0.0 } else { (((s - 0.165) / 0.685).min(1.0) as f64).powi(2) * 115.0 }
    }

    fn check(r: &Response, game: impl Fn(f32) -> f64, full: f64, tol: f64) {
        for want in [0.01f32, 0.03, 0.05, 0.15, 0.4, 0.7, 0.95] {
            let (d, _) = r.inverse(want);
            let got = game(d) / full;
            assert!((got - want as f64).abs() < 0.004 + tol * want as f64, "{want}: {d} gives {got}");
        }
    }

    #[test]
    fn measures_a_game_with_separate_axes() {
        let r = play(zelda, Game { axial: true, y: 0.7, yp: 1.0, full: 115.0, fps: 60, lag: 0.12, pitch: WIDE }).unwrap();
        check(&r, zelda, 115.0, 0.04);
        assert!(r.axial && (r.y - 0.7).abs() < 0.08 && (r.yp - 1.0).abs() < 0.12, "{} {} {}", r.axial, r.y, r.yp);
        assert!(r.slowest() < 0.01, "{:?}", r.points());
    }

    #[test]
    fn measures_a_round_game_at_30_fps() {
        let r = play(zelda, Game { axial: false, y: 0.77, yp: 2.1, full: 115.0, fps: 30, lag: 0.15, pitch: WIDE }).unwrap();
        check(&r, zelda, 115.0, 0.08);
        assert!(!r.axial && (r.y - 0.77).abs() < 0.1 && (r.yp - 2.1).abs() < 0.25, "{} {} {}", r.axial, r.y, r.yp);
    }

    /// Like Pokémon Sword: 30 frames/s, a narrow vertical range with the
    /// camera starting at one end of it, fast vertical turning.
    #[test]
    fn measures_a_narrow_vertical_range() {
        let r = play(zelda, Game { axial: false, y: 1.6, yp: 1.3, full: 115.0, fps: 30, lag: 0.12, pitch: (-6.0, 9.0, 9.0) }).unwrap();
        check(&r, zelda, 115.0, 0.08);
        assert!(!r.axial && (r.y - 1.6).abs() < 0.2 && (r.yp - 1.3).abs() < 0.25, "{} {} {}", r.axial, r.y, r.yp);
    }

    #[test]
    fn measures_a_step_at_the_dead_zone() {
        // Jumps to 8% speed at the edge of a 12.3% dead zone.
        let game = |s: f32| if s < 0.123 { 0.0 } else { (0.08 + 0.92 * ((s - 0.123) / 0.877) as f64) * 120.0 };
        let r = play(game, Game { axial: true, y: 0.6, yp: 1.0, full: 120.0, fps: 60, lag: 0.1, pitch: WIDE }).unwrap();
        assert!((r.deadzone() - 0.123).abs() < 0.006, "{}", r.deadzone());
        assert!((r.points()[0].1 - 0.08).abs() < 0.02, "{:?}", r.points()[0]);
    }

    #[test]
    fn a_still_camera_is_reported() {
        let e = play(|_| 0.0, Game { axial: true, y: 1.0, yp: 1.0, full: 1.0, fps: 60, lag: 0.1, pitch: WIDE }).unwrap_err();
        assert!(e.contains("didn't turn"), "{e}");
    }

    #[test]
    fn luma_comes_from_both_pixel_formats() {
        let (fw, fh) = (960usize, 540usize);
        let mut yuyv = vec![128u8; fw * 2 * fh];
        let mut bgr = vec![7u8; fw * 3 * fh];
        for y in 0..fh {
            for x in 0..fw {
                let v = (x / 2 % 250) as u8;
                yuyv[y * fw * 2 + x * 2] = v;
                bgr[y * fw * 3 + x * 3 + 1] = v;
            }
        }
        let a = Gray::from_bytes(&yuyv, fw, fh, fw * 2, PixelFormat::Yuyv).unwrap();
        let b = Gray::from_bytes(&bgr, fw, fh, fw * 3, PixelFormat::Bgr24).unwrap();
        assert_eq!(a.px, b.px);
        assert_eq!(a.px[100], 100.0);
    }

    /// cargo test --release frame_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn frame_cost() {
        let (fw, fh) = (3840usize, 2160usize);
        let buf = vec![90u8; fw * 2 * fh];
        let t = std::time::Instant::now();
        for _ in 0..50 {
            std::hint::black_box(Gray::from_bytes(&buf, fw, fh, fw * 2, PixelFormat::Yuyv));
        }
        eprintln!("downscale 4K: {:.2} ms", t.elapsed().as_secs_f32() * 20.0);
        let w = World::new();
        let mut tr = Tracker::default();
        let views: Vec<Gray> = (0..50).map(|i| w.view(i as f64 * 2.0, 0.0, i, 77.0)).collect();
        let t = std::time::Instant::now();
        for (i, v) in views.into_iter().enumerate() {
            tr.push(v, i as f64 / 60.0);
        }
        eprintln!("track: {:.2} ms", t.elapsed().as_secs_f32() * 20.0);
    }
}
