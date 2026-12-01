//! A game's measured stick response: how fast the camera turns (as a fraction
//! of full tilt) at each stick deflection. Measured by calibrate.rs, used by
//! the lookinglass-pad service to turn mouse movement into deflections.
//! Shared by both binaries.
#![allow(dead_code)]

/// (deflection, speed) points, both strictly increasing, the first being the
/// slowest deflection that moves the camera and the last having speed 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pts: Vec<(f32, f32)>,
    /// The game handles the stick's axes separately (dead zone and curve each);
    /// otherwise by its distance from the centre.
    pub axial: bool,
    /// Vertical camera speed at full tilt, as a fraction of the horizontal.
    pub y: f32,
    /// Vertical curve on top of the horizontal one: vertical speed is
    /// y * g^yp where g is the horizontal speed the same tilt would give.
    pub yp: f32,
}

/// Below this fraction of full speed a deflection counts as not moving.
pub const STILL: f32 = 0.002;

impl Response {
    pub fn new(points: Vec<(f32, f32)>) -> Option<Self> {
        let ok = points.len() >= 2
            && points.len() <= 64
            && points.iter().all(|p| p.0.is_finite() && p.1.is_finite() && (0.0..=1.0).contains(&p.0) && p.1 > 0.0)
            && points.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 > w[0].1)
            && (points.last()?.1 - 1.0).abs() < 1e-3;
        ok.then_some(Self { pts: points, axial: false, y: 1.0, yp: 1.0 })
    }

    /// From measured (deflection, speed) pairs, in any speed unit. Noise that
    /// makes a larger deflection look slower is averaged out (isotonic fit);
    /// deflections past the point where the game reaches full speed are dropped.
    pub fn fit(measured: &[(f32, f32)]) -> Option<Self> {
        let mut m: Vec<(f32, f32)> = measured.iter().copied().filter(|p| p.0.is_finite() && p.1.is_finite()).collect();
        m.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Pool adjacent violators: (first deflection, speed sum, count).
        let mut pools: Vec<(f32, f32, usize)> = Vec::new();
        for (s, v) in m {
            pools.push((s, v, 1));
            while let [.., a, b] = pools[..] {
                if a.1 / a.2 as f32 <= b.1 / b.2 as f32 {
                    break;
                }
                pools.truncate(pools.len() - 2);
                pools.push((a.0, a.1 + b.1, a.2 + b.2));
            }
        }
        let top = pools.last().map(|p| p.1 / p.2 as f32).filter(|v| *v > 0.0)?;
        let mut out: Vec<(f32, f32)> = Vec::new();
        for (s, sum, n) in pools {
            let v = sum / n as f32 / top;
            if v < STILL || out.last().is_some_and(|l| v <= l.1) {
                continue;
            }
            // Within 1.5% of the top is the top (measurement noise).
            if v > 0.985 {
                out.push((s, 1.0));
                break;
            }
            out.push((s, v));
        }
        Self::new(out)
    }

    /// Smallest deflection that moves the camera.
    pub fn deadzone(&self) -> f32 {
        self.pts[0].0
    }

    /// Deflection at which full speed is reached.
    pub fn full_at(&self) -> f32 {
        self.pts[self.pts.len() - 1].0
    }

    pub fn points(&self) -> &[(f32, f32)] {
        &self.pts
    }

    /// Deflection for a wanted speed, and the speed it really gives (the game
    /// can't go slower than its first step).
    pub fn inverse(&self, speed: f32) -> (f32, f32) {
        let p = &self.pts;
        if speed <= p[0].1 {
            return p[0];
        }
        for w in p.windows(2) {
            if speed <= w[1].1 {
                let t = (speed - w[0].1) / (w[1].1 - w[0].1);
                return (w[0].0 + t * (w[1].0 - w[0].0), speed);
            }
        }
        p[p.len() - 1]
    }

    /// Camera speed at a deflection (0 in the dead zone).
    pub fn forward(&self, s: f32) -> f32 {
        let p = &self.pts;
        if s < p[0].0 - 1e-6 {
            return 0.0;
        }
        for w in p.windows(2) {
            if s <= w[1].0 {
                return w[0].1 + (s - w[0].0) / (w[1].0 - w[0].0) * (w[1].1 - w[0].1);
            }
        }
        1.0
    }

    /// Slowest speed there is (the first step out of the dead zone).
    pub fn slowest(&self) -> f32 {
        self.pts[0].1
    }

    /// Stick for a wanted camera velocity (full horizontal tilt = 1 in x), and
    /// the velocity it really gives. Too fast wishes keep their direction.
    pub fn stick(&self, vx: f32, vy: f32) -> ((f32, f32), (f32, f32)) {
        // Undo the vertical curve: the velocity both axes would have had.
        let (wx, wy) = (vx, (vy.abs() / self.y).powf(1.0 / self.yp) * vy.signum());
        let vert = |g: f32| self.y * g.abs().powf(self.yp) * g.signum();
        let m = (wx * wx + wy * wy).sqrt();
        if m < 1e-9 {
            return ((0.0, 0.0), (0.0, 0.0));
        }
        if !self.axial {
            // Faster than full tilt: slower in the same camera direction.
            let mut k = 1.0f32;
            if m > 1.0 {
                let (mut lo, mut hi) = (0.0, 1.0f32);
                for _ in 0..16 {
                    let mid = (lo + hi) / 2.0;
                    if (wx * mid).hypot(wy * mid.powf(1.0 / self.yp)) <= 1.0 { lo = mid } else { hi = mid }
                }
                k = lo;
            }
            let (wx, wy) = (wx * k, wy * k.powf(1.0 / self.yp));
            let m = wx.hypot(wy).max(1e-9);
            let (s, v) = self.inverse(m);
            let (ux, uy) = (wx / m, wy / m);
            return ((ux * s, uy * s), (ux * v, vert(uy * v)));
        }
        // Each axis by itself; less than half the first step stays at rest.
        let axis = |w: f32| if w.abs() < 0.5 * self.slowest() { 0.0 } else { self.inverse(w.abs()).0 };
        let ky = |k: f32| k.powf(1.0 / self.yp);
        let mut k = (1.0 / wx.abs()).min(wy.abs().powf(-self.yp)).min(1.0);
        // The stick moves in a circle: slow down until the corner fits.
        let fits = |k: f32| axis(wx * k).hypot(axis(wy * ky(k))) <= 1.0;
        if !fits(k) {
            let (mut lo, mut hi) = (0.0, k);
            for _ in 0..16 {
                let mid = (lo + hi) / 2.0;
                if fits(mid) { lo = mid } else { hi = mid }
            }
            k = lo;
        }
        let (sx, sy) = (axis(wx * k), axis(wy * ky(k)));
        ((sx * wx.signum(), sy * wy.signum()), (self.forward(sx) * wx.signum(), vert(self.forward(sy) * wy.signum())))
    }

    /// Camera velocity below half the game's first step, per axis (`part` of
    /// it): too slow to be worth a pulse.
    pub fn rest(&self, part: f32) -> (f32, f32) {
        let g = 0.5 * self.slowest() * part;
        (g, self.y * g.powf(self.yp))
    }

    /// The length of a camera velocity in the game's stick response.
    pub fn length(&self, vx: f32, vy: f32) -> f32 {
        vx.hypot((vy.abs() / self.y).powf(1.0 / self.yp))
    }

    pub fn encode(&self) -> String {
        let mut t = format!("{} y={:.3} yp={:.3}", if self.axial { "axial" } else { "round" }, self.y, self.yp);
        for (s, v) in &self.pts {
            t += &format!(" {s:.4}:{v:.4}");
        }
        t
    }

    pub fn decode(t: &str) -> Option<Self> {
        let (mut axial, mut y, mut yp, mut pts) = (false, 1.0f32, 1.0f32, Vec::new());
        for p in t.split_whitespace() {
            match p {
                "axial" => axial = true,
                "round" => axial = false,
                _ if p.starts_with("yp=") => yp = p[3..].parse().ok().filter(|v| (0.3..=5.0).contains(v))?,
                _ if p.starts_with("y=") => y = p[2..].parse().ok().filter(|y| (0.1..=5.0).contains(y))?,
                _ => pts.push(p.split_once(':').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))?),
            }
        }
        Some(Self { axial, y, yp, ..Self::new(pts)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_inverts_a_game_with_dead_zone_curve_and_saturation() {
        let game = |s: f32| if s <= 0.18 { 0.0 } else { (((s - 0.18) / (0.92 - 0.18)).min(1.0)).powf(1.7) * 130.0 };
        let m: Vec<(f32, f32)> = (0..=40).map(|i| i as f32 / 40.0).map(|s| (s, game(s))).collect();
        let r = Response::fit(&m).unwrap();
        assert!((r.deadzone() - 0.2).abs() < 0.03, "{}", r.deadzone());
        assert!((r.full_at() - 0.92).abs() < 0.03, "{}", r.full_at());
        for want in [0.05f32, 0.1, 0.3, 0.6, 0.9] {
            let (s, v) = r.inverse(want);
            assert!((game(s) / 130.0 - want).abs() < 0.02, "{want}: {s}");
            assert!((r.forward(s) - v).abs() < 1e-3);
        }
        assert_eq!(r.forward(0.1), 0.0);
        assert!(r.inverse(2.0).1 > 0.999);
    }

    #[test]
    fn noise_is_made_monotonic_and_text_round_trips() {
        let r = Response::fit(&[(0.0, 0.0), (0.2, 10.0), (0.3, 9.0), (0.5, 30.0), (0.8, 99.5), (1.0, 100.0)]).unwrap();
        assert!(r.points().windows(2).all(|w| w[1].1 > w[0].1));
        let d = Response::decode(&Response { axial: true, y: 0.7, yp: 2.1, ..r.clone() }.encode()).unwrap();
        assert!(d.axial && d.y == 0.7 && d.yp == 2.1);
        assert!(d.points().len() == r.points().len());
        for bad in ["", "0.1:0.5", "0.5:1 0.1:0.2", "0.1:nan 1:1", "x", "0.1:0.2 1:0.5", "y=0 0.1:0.2 1:1"] {
            assert!(Response::decode(bad).is_none(), "{bad}");
        }
        assert!(Response::fit(&[(0.0, 0.0), (1.0, 0.0)]).is_none());
    }

    #[test]
    fn stick_gives_the_wanted_direction_on_both_kinds_of_game() {
        let v = |s: f32| if s <= 0.17 { 0.0 } else { ((s - 0.17) / 0.68).min(1.0).powi(2) };
        let m: Vec<(f32, f32)> = (0..=60).map(|i| i as f32 / 60.0).map(|s| (s, v(s))).collect();
        for (axial, yp) in [(false, 1.0f32), (true, 1.0), (false, 2.1), (true, 2.1)] {
            let r = Response { axial, y: 0.7, yp, ..Response::fit(&m).unwrap() };
            for deg in (5..90).step_by(10) {
                for want in [0.05f32, 0.2, 0.5, 1.5] {
                    let (dy, dx) = (deg as f32).to_radians().sin_cos();
                    let ((sx, sy), said) = r.stick(dx * want, dy * want);
                    assert!(sx.hypot(sy) <= 1.001);
                    // What the game does with it.
                    let (gx, gy_) = if axial { (v(sx), v(sy)) } else { let s = sx.hypot(sy); (v(s) * sx / s, v(s) * sy / s) };
                    let (vx, vy) = (gx, gy_.powf(yp) * 0.7);
                    let (gx, gy) = said;
                    assert!((vx - gx).abs() < 0.02 && (vy - gy).abs() < 0.02, "{axial} {deg} {want}: {vx},{vy} said {gx},{gy}");
                    let got = vy.atan2(vx).to_degrees();
                    assert!((got - deg as f32).abs() < 4.0, "{axial} {deg}° {want}: {got}");
                }
            }
        }
    }
}
