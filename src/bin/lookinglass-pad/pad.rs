//! The controller being sent: DualSense input (evdev) folded into the Pro
//! Controller 2 input report, including motion.
//!
//! Motion uses the 30-byte motion carrier: its format, smallest-three
//! quaternion packing, 800 Hz timing and DualSense axis frame follow
//! notsosaelin/PicoSwitch2 (Apache-2.0, firmware/src/motion/ns2_ds5_motion.c),
//! which validated it on a real Switch 2. Re-implemented here.

use crate::proto::{decode_cal, flash_blocks};
use crate::stats::Stats;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEADZONE: f32 = 0.05;

/// Settings that shape what's sent (from LookinGlass).
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub motion: bool,
    pub gyro_gain: f32,
    pub invert_pitch: bool,
    pub invert_yaw: bool,
    /// Xbox-style faces: bottom = A, right = B, left = X, top = Y (default:
    /// Nintendo positions, right = A, bottom = B, top = X, left = Y).
    pub swap_ab: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { motion: true, gyro_gain: 1.0, invert_pitch: false, invert_yaw: false, swap_ab: false }
    }
}

/// The physical controller being read.
#[derive(Clone, Debug, Default)]
pub struct DevInfo {
    pub name: String,
    /// evdev node of the buttons/sticks.
    pub path: String,
    /// The kernel input device ("input182"): prefix of its LED names.
    pub input: String,
    /// Bluetooth address / serial.
    pub uniq: String,
    pub connection: String,
}

impl DevInfo {
    /// (percent, charging) from the DualSense's power supply.
    pub fn battery(&self) -> Option<(u32, bool)> {
        let dir = format!("/sys/class/power_supply/ps-controller-battery-{}", self.uniq.to_lowercase());
        let cap = std::fs::read_to_string(format!("{dir}/capacity")).ok()?.trim().parse().ok()?;
        let st = std::fs::read_to_string(format!("{dir}/status")).unwrap_or_default();
        Some((cap, st.trim() == "Charging"))
    }

    fn led(&self, name: &str, file: &str, v: &str) {
        let _ = std::fs::write(format!("/sys/class/leds/{}:{name}/{file}", self.input), v);
    }

    /// Light the player LEDs the way a PlayStation numbers players
    /// (1: centre; 2: two inner; 3: centre and outer; 4: all but centre).
    pub fn set_player_leds(&self, player: Option<u8>) {
        let on: &[u8] = match player {
            Some(1) => &[3],
            Some(2) => &[2, 4],
            Some(3) => &[1, 3, 5],
            Some(4) => &[1, 2, 4, 5],
            Some(_) => &[1, 2, 3, 4, 5],
            None => &[],
        };
        for i in 1..=5u8 {
            self.led(&format!("white:player-{i}"), "brightness", if on.contains(&i) { "1" } else { "0" });
        }
    }

    /// Identify: two short rumbles and a light-bar flash.
    pub fn identify(&self) {
        let d = self.clone();
        std::thread::spawn(move || {
            let bar = |f: &str| std::fs::read_to_string(format!("/sys/class/leds/{}:rgb:indicator/{f}", d.input)).ok();
            let (old_i, old_b) = (bar("multi_intensity"), bar("brightness"));
            for _ in 0..2 {
                d.led("rgb:indicator", "multi_intensity", "255 255 255");
                d.led("rgb:indicator", "brightness", "255");
                let _ = rumble(&d.path, Duration::from_millis(250));
                d.led("rgb:indicator", "brightness", "0");
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Some(v) = old_i {
                d.led("rgb:indicator", "multi_intensity", v.trim());
            }
            d.led("rgb:indicator", "brightness", old_b.as_deref().map_or("255", str::trim));
        });
    }
}

/// One rumble through evdev force feedback (blocks for `len`).
fn rumble(path: &str, len: Duration) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    // struct ff_effect (48 bytes on 64-bit): type, id, direction, trigger,
    // replay {length, delay}, then the union at offset 16 (rumble: strong, weak).
    let mut e = [0u8; 48];
    e[0..2].copy_from_slice(&0x50u16.to_ne_bytes()); // FF_RUMBLE
    e[2..4].copy_from_slice(&(-1i16).to_ne_bytes()); // new effect
    e[10..12].copy_from_slice(&(len.as_millis() as u16).to_ne_bytes());
    e[16..18].copy_from_slice(&0xC000u16.to_ne_bytes());
    e[18..20].copy_from_slice(&0xC000u16.to_ne_bytes());
    let r = unsafe { libc::ioctl(f.as_raw_fd(), 0x4030_4580u64 as _, e.as_mut_ptr()) }; // EVIOCSFF
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let id = i16::from_ne_bytes([e[2], e[3]]);
    let mut ev = [0u8; 24];
    ev[16..18].copy_from_slice(&0x15u16.to_ne_bytes()); // EV_FF
    ev[18..20].copy_from_slice(&(id as u16).to_ne_bytes());
    ev[20..24].copy_from_slice(&1i32.to_ne_bytes());
    f.write_all(&ev)?;
    std::thread::sleep(len);
    unsafe { libc::ioctl(f.as_raw_fd(), 0x4004_4581u64 as _, id as libc::c_int) }; // EVIOCRMFF
    Ok(())
}

pub struct State {
    /// Button bytes 2..4 of the report.
    b: [u8; 5],
    /// DualSense sticks 0..255: LX, LY, RX, RY.
    axes: [i32; 4],
    hat: [i32; 2],
    /// Wall-clock time of the oldest button change not yet sent.
    press_t: Option<f64>,
    pub sent_press: Option<f64>,
    /// DualSense motion: accel x, y, z, gyro x, y, z (raw) and units per g / per deg/s.
    motion: [i32; 6],
    acc_res: f32,
    gyro_res: f32,
    motion_us: Option<u32>,
    motion_last_us: Option<u32>,
    motion_last_t: Option<f64>,
    /// Orientation (w, x, y, z), integrated from the gyro in the body frame.
    quat: [f32; 4],
    omitted: usize,
    tick800: u16,
    tick_pending: u16,
    motion_t: Option<Instant>,
    motion_pending_t: Option<Instant>,
    pub opts: Options,
    /// Send gravity derived from the orientation (keyboard/mouse active).
    synth_gravity: bool,
    cal_left: [f32; 6],
    cal_right: [f32; 6],
}

pub struct Pad {
    pub state: Mutex<State>,
    /// Bumped on every input change; waiters re-check `changes`.
    pub changed: Condvar,
    pub changes: Mutex<u64>,
    /// Button-down count (wake trigger).
    pub pressed: Mutex<u64>,
    /// The controller being read, if any.
    pub dev: Mutex<Option<DevInfo>>,
    /// Keyboard and mouse as the controller.
    pub kbm: crate::kbm::Kbm,
}

impl Pad {
    pub fn new() -> Arc<Self> {
        // Only the stick calibration is read here.
        let f = flash_blocks(&[0; 6]);
        Arc::new(Self {
            state: Mutex::new(State {
                b: [0; 5],
                axes: [128; 4],
                hat: [0; 2],
                press_t: None,
                sent_press: None,
                motion: [0, 8192, 0, 0, 0, 0],
                acc_res: 8192.0,
                gyro_res: 1024.0,
                motion_us: None,
                motion_last_us: None,
                motion_last_t: None,
                quat: [1.0, 0.0, 0.0, 0.0],
                omitted: 0,
                tick800: 0,
                tick_pending: 0,
                motion_t: None,
                motion_pending_t: None,
                opts: Options::default(),
                synth_gravity: false,
                cal_left: decode_cal(&f[2].1[0x28..0x31]),
                cal_right: decode_cal(&f[3].1[0x28..0x31]),
            }),
            changed: Condvar::new(),
            changes: Mutex::new(0),
            pressed: Mutex::new(0),
            dev: Mutex::new(None),
            kbm: Default::default(),
        })
    }

    fn bump(&self) {
        *self.changes.lock().unwrap() += 1;
        self.changed.notify_all();
    }

    /// Wait until the input changes or `timeout` passes; returns the change count.
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        let g = self.changes.lock().unwrap();
        if *g != seen {
            return *g;
        }
        let (g, _) = self.changed.wait_timeout(g, timeout).unwrap();
        *g
    }

    /// Nothing held, sticks centred (controller went away).
    pub fn reset(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.b = [0; 5];
            s.axes = [128; 4];
            s.hat = [0; 2];
        }
        self.bump();
    }

    /// The report just built was sent: time the next one from it.
    pub fn commit_motion(&self) {
        let mut s = self.state.lock().unwrap();
        if let Some(t) = s.motion_pending_t {
            s.motion_t = Some(t);
            s.tick800 = s.tick_pending;
        }
    }

    /// The physical controller's button bytes 2..4.
    pub fn button_bits(&self) -> [u8; 3] {
        let s = self.state.lock().unwrap();
        [s.b[2], s.b[3], s.b[4]]
    }

    /// Keyboard/mouse input arrived: send soon; a key press can also wake
    /// the console.
    pub fn kbm_input(&self, pressed: bool) {
        if pressed {
            *self.pressed.lock().unwrap() += 1;
        }
        self.bump();
    }

    /// Mouse aim through the orientation: yaw about world up (so turning
    /// stays level), pitch about the controller's own x axis.
    pub fn rotate_aim(&self, yaw_deg: f32, pitch_deg: f32) {
        let mut s = self.state.lock().unwrap();
        let (sy, sx) = (if s.opts.invert_yaw { -1.0 } else { 1.0 }, if s.opts.invert_pitch { -1.0 } else { 1.0 });
        let (hy, hp) = ((yaw_deg * sy).to_radians() / 2.0, (pitch_deg * sx).to_radians() / 2.0);
        let z = [hy.cos(), 0.0, 0.0, hy.sin()];
        let x = [hp.cos(), hp.sin(), 0.0, 0.0];
        let q = qmul(qmul(z, s.quat), x);
        let n = q.iter().map(|c| c * c).sum::<f32>().sqrt();
        s.quat = q.map(|c| c / n);
    }

    pub fn set_options(&self, o: Options) {
        self.state.lock().unwrap().opts = o;
    }

    /// Recenter: the current orientation becomes level/forward.
    pub fn recenter(&self) {
        self.state.lock().unwrap().quat = [1.0, 0.0, 0.0, 0.0];
    }
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

// DualSense evdev codes -> (report byte, bit). Positional Nintendo layout:
// Cross (south) = B, Circle (east) = A, Triangle (north) = X, Square (west) = Y.
fn button(code: u16) -> Option<(usize, u8)> {
    Some(match code {
        304 => (2, 0x01), // south -> B
        305 => (2, 0x02), // east -> A
        307 => (2, 0x08), // north -> X
        308 => (2, 0x04), // west -> Y
        311 => (2, 0x10), // R1 -> R
        313 => (2, 0x20), // R2 -> ZR
        315 => (2, 0x40), // Options -> Plus
        318 => (2, 0x80), // R3
        310 => (3, 0x10), // L1 -> L
        312 => (3, 0x20), // L2 -> ZL
        314 => (3, 0x40), // Create -> Minus
        317 => (3, 0x80), // L3
        316 => (4, 0x01), // PS -> Home
        _ => return None,
    })
}
const TOUCHPAD_CLICK: u16 = 272; // -> Capture

/// Xbox-style faces: south <-> east, west <-> north.
fn swap_face(code: u16) -> u16 {
    match code {
        304 => 305,
        305 => 304,
        307 => 308,
        308 => 307,
        c => c,
    }
}

fn now_wall() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

impl Pad {
    pub fn handle(&self, typ: u16, code: u16, val: i32, touchpad: bool, ts: f64) {
        let mut pressed = false;
        {
            let mut s = self.state.lock().unwrap();
            if s.press_t.is_none() && (typ == 1 || (typ == 3 && (code == 16 || code == 17))) {
                s.press_t = Some(ts);
            }
            if typ == 1 {
                let code = if s.opts.swap_ab && !touchpad { swap_face(code) } else { code };
                let bit = if touchpad { (code == TOUCHPAD_CLICK).then_some((4, 0x02)) } else { button(code) };
                if let Some((byte, mask)) = bit {
                    if val != 0 {
                        s.b[byte] |= mask;
                    } else {
                        s.b[byte] &= !mask;
                    }
                    pressed = val == 1;
                }
            } else if typ == 3 && !touchpad {
                match code {
                    0 => s.axes[0] = val,
                    1 => s.axes[1] = val,
                    3 => s.axes[2] = val,
                    4 => s.axes[3] = val,
                    16 => s.hat[0] = val,
                    17 => s.hat[1] = val,
                    _ => {}
                }
            }
        }
        if pressed {
            *self.pressed.lock().unwrap() += 1;
        }
        self.bump();
    }

    fn motion_event(&self, typ: u16, code: u16, val: i32, ts: f64) {
        let mut s = self.state.lock().unwrap();
        match (typ, code) {
            (3, 0..=5) => s.motion[code as usize] = val,
            (4, 5) => s.motion_us = Some(val as u32), // MSC_TIMESTAMP, microseconds
            (0, 0) => s.motion_sample(ts, !self.kbm.active()), // SYN_REPORT: one complete sample
            _ => {}
        }
    }

    /// The 63-byte Pro Controller 2 input report body.
    pub fn report(&self, counter: u8, features: u8) -> [u8; 63] {
        let mut k = self.kbm.sample(Instant::now(), self.button_bits());
        if let Some(h) = self.kbm.held_stick(Instant::now()) {
            k.right = Some(h);
        }
        let kbm_on = self.kbm.active();
        let mut s = self.state.lock().unwrap();
        s.synth_gravity = kbm_on;
        s.sent_press = s.press_t.take();
        let mut r = [0u8; 63];
        r[0] = counter;
        r[1] = (9 << 2) | 0x01; // battery full, external power
        r[2] = s.b[2];
        r[3] = s.b[3];
        r[4] = s.b[4];
        let (hx, hy) = (s.hat[0], s.hat[1]);
        r[3] = (r[3] & 0xF0)
            | if hy > 0 { 0x01 } else { 0 }
            | if hx > 0 { 0x02 } else { 0 }
            | if hx < 0 { 0x04 } else { 0 }
            | if hy < 0 { 0x08 } else { 0 };
        r[2] |= k.buttons[0];
        r[3] |= k.buttons[1];
        r[4] |= k.buttons[2];
        let (cl, cr) = (s.cal_left, s.cal_right);
        // Keyboard/mouse sticks win while they're deflected.
        let left = k.left.unwrap_or((norm(s.axes[0]), -norm(s.axes[1])));
        let right = k.right.unwrap_or((norm(s.axes[2]), -norm(s.axes[3])));
        stick(&mut r, 5, left, &cl);
        stick(&mut r, 8, right, &cr);
        r[0x0B] = if features & 0x20 != 0 { 0x38 } else { 0x30 };
        if features & 0x04 != 0 {
            r[0x0E] = 0x1E;
            if s.opts.motion {
                let m = s.motion_block30();
                r[0x0F..0x0F + 30].copy_from_slice(&m);
            }
        }
        r
    }
}

/// DualSense axis 0..255 -> -1..1 with a small deadzone.
fn norm(v: i32) -> f32 {
    let x = (v as f32 - 127.5) / 127.5;
    if x.abs() < DEADZONE {
        return 0.0;
    }
    ((x.abs() - DEADZONE) / (1.0 - DEADZONE)).min(1.0) * x.signum()
}

fn cal_axis(x: f32, centre: f32, plus: f32, minus: f32) -> u32 {
    (centre + x * if x > 0.0 { plus } else { minus }).round().clamp(0.0, 4095.0) as u32
}

/// Packed 12-bit stick at r[off..off+3] from (x, y) in -1..1 (y up), mapped
/// through the calibration this "controller" reports (the console maps raw
/// values through it).
fn stick(r: &mut [u8; 63], off: usize, (x, y): (f32, f32), cal: &[f32; 6]) {
    let xv = cal_axis(x, cal[0], cal[2], cal[4]);
    let yv = cal_axis(y, cal[1], cal[3], cal[5]);
    r[off] = (xv & 0xFF) as u8;
    r[off + 1] = (((yv & 0x0F) << 4) | ((xv >> 8) & 0x0F)) as u8;
    r[off + 2] = ((yv >> 4) & 0xFF) as u8;
}

impl State {
    /// DualSense motion in the Pro Controller 2 frame: x = pitch axis (right),
    /// y = roll axis (forward), z = yaw axis (up). DualSense: x right, y up out
    /// of the face, z toward the player. Returns (accel g, gyro deg/s).
    fn mapped(&self) -> ([f32; 3], [f32; 3]) {
        let m = &self.motion;
        let a = [m[0] as f32, -m[2] as f32, m[1] as f32];
        let g = [m[3] as f32, -m[5] as f32, m[4] as f32];
        let k = self.opts.gyro_gain;
        let mut gyr = [g[0] / self.gyro_res * k, g[1] / self.gyro_res * k, g[2] / self.gyro_res * k];
        if self.opts.invert_pitch {
            gyr[0] = -gyr[0];
        }
        if self.opts.invert_yaw {
            gyr[2] = -gyr[2];
        }
        ([a[0] / self.acc_res, a[1] / self.acc_res, a[2] / self.acc_res], gyr)
    }

    /// Fold one DualSense sample into the orientation, using the sensor's own
    /// timestamp so every sample counts with its real interval.
    fn motion_sample(&mut self, evdev_t: f64, integrate: bool) {
        let dt = match (self.motion_us, self.motion_last_us) {
            (Some(us), Some(last)) => us.wrapping_sub(last) as f64 / 1e6,
            _ => self.motion_last_t.map_or(0.0, |p| evdev_t - p),
        };
        self.motion_last_us = self.motion_us;
        self.motion_last_t = Some(evdev_t);
        if integrate && dt > 0.0 && dt < 0.05 {
            let (_, gyr) = self.mapped();
            self.integrate(gyr, dt as f32);
        }
    }

    /// Rotate the orientation by the body-frame rate (deg/s) over dt.
    fn integrate(&mut self, gyr: [f32; 3], dt: f32) {
        let (wx, wy, wz) = (gyr[0].to_radians() * dt, gyr[1].to_radians() * dt, gyr[2].to_radians() * dt);
        let ang = (wx * wx + wy * wy + wz * wz).sqrt();
        if ang < 1e-9 {
            return;
        }
        let s = (ang / 2.0).sin() / ang;
        let d = [(ang / 2.0).cos(), wx * s, wy * s, wz * s];
        let [w, x, y, z] = self.quat;
        let q = [
            w * d[0] - x * d[1] - y * d[2] - z * d[3],
            w * d[1] + x * d[0] + y * d[3] - z * d[2],
            w * d[2] - x * d[3] + y * d[0] + z * d[1],
            w * d[3] + x * d[2] - y * d[1] + z * d[0],
        ];
        let n = q.iter().map(|c| c * c).sum::<f32>().sqrt();
        self.quat = q.map(|c| c / n);
    }

    /// The 30-byte motion carrier (report byte 0x0E = 0x1E):
    ///   [0..1]   12-bit 800 Hz tick | ticks since the previous report << 12 (1..15)
    ///   [2..3]   00 0C (nominal temperature)
    ///   [4..15]  orientation, smallest-three: state k (0=w,1=x,2=y,3=z) omits
    ///            component k (made positive), the next three cyclically, each
    ///            c in ±1/√2 stored as (c/√2 + 0.5)·2^26 / 2^25 / 2^24 in lanes
    ///            G0 (5..7 + byte 8 bits 0-1), G1 (9..11 + byte 12 bits 0-1),
    ///            G2 (13..15 + byte 4 bits 0-1; state in its bits 24-25)
    ///   [16..27] accel x, y, z: int32 LE, g·4096·68963
    ///   [28..29] 00 02
    /// World "up" seen from the controller, from the orientation: the
    /// accelerometer reading a still controller in that orientation gives.
    fn gravity_from_orientation(&self) -> [f32; 3] {
        let [w, x, y, z] = self.quat;
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), w * w - x * x - y * y + z * z]
    }

    fn motion_block30(&mut self) -> [u8; 30] {
        let now = Instant::now();
        let count = self
            .motion_t
            .map_or(1, |t| ((now.duration_since(t).as_secs_f32() * 800.0).round() as i32).clamp(1, 15) as u16);
        self.motion_pending_t = Some(now);
        let tick = (self.tick800 + count) & 0xFFF;
        self.tick_pending = tick;
        // While the mouse drives the orientation, the (idle) controller's own
        // tilt would disagree with it and the game's motion fusion would pull
        // the aim towards that tilt; send the gravity that matches instead.
        let acc = if self.synth_gravity { self.gravity_from_orientation() } else { self.mapped().0 };
        let mut out = [0u8; 30];
        let timing = tick | (count << 12);
        out[0] = timing as u8;
        out[1] = (timing >> 8) as u8;
        out[3] = 0x0C;
        let (g0, g1, g2) = self.smallest_three();
        out[5..8].copy_from_slice(&g0.to_le_bytes()[..3]);
        out[8] = ((g0 >> 24) & 3) as u8;
        out[9..12].copy_from_slice(&g1.to_le_bytes()[..3]);
        out[12] = ((g1 >> 24) & 3) as u8;
        out[13..16].copy_from_slice(&g2.to_le_bytes()[..3]);
        out[4] = ((g2 >> 24) & 3) as u8;
        for (i, a) in acc.iter().enumerate() {
            let v = (*a as f64 * 4096.0 * 68963.0).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            out[16 + 4 * i..20 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        out[29] = 0x02;
        out
    }

    fn smallest_three(&mut self) -> (u32, u32, u32) {
        let wire = self.quat; // w, x, y, z
        let r2 = std::f32::consts::FRAC_1_SQRT_2;
        let mut om = self.omitted;
        if (0..4).any(|i| i != om && wire[i].abs() > r2) {
            om = (0..4).max_by(|&a, &b| wire[a].abs().total_cmp(&wire[b].abs())).unwrap();
            self.omitted = om;
        }
        let sign = if wire[om] < 0.0 { -1.0 } else { 1.0 };
        let c = [wire[(om + 1) & 3] * sign, wire[(om + 2) & 3] * sign, wire[(om + 3) & 3] * sign];
        let enc = |v: f32, bits: u32| -> u32 {
            let full = (1u64 << bits) as f64;
            let x = (v as f64 * r2 as f64 + 0.5) * full;
            if x <= 0.0 {
                0
            } else if x >= full - 1.0 {
                (full - 1.0) as u32
            } else {
                (x + 0.5) as u32
            }
        };
        (enc(c[0], 26), enc(c[1], 25), ((om as u32) << 24) | enc(c[2], 24))
    }
}

// ---------------------------------------------------------------- evdev

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Pad,
    Touchpad,
    Motion,
}

fn find_nodes() -> Vec<(String, String, Kind)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/input") else { return out };
    let mut names: Vec<String> =
        rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("event")).collect();
    names.sort();
    for e in names {
        let Ok(name) = std::fs::read_to_string(format!("/sys/class/input/{e}/device/name")) else { continue };
        let name = name.trim().to_string();
        if name.contains("DualSense") {
            let kind = if name.contains("Motion") {
                Kind::Motion
            } else if name.contains("Touchpad") {
                Kind::Touchpad
            } else {
                Kind::Pad
            };
            out.push((format!("/dev/input/{e}"), name, kind));
        }
    }
    out
}

/// EVIOCGABS(code).resolution.
fn abs_res(fd: i32, code: u32) -> Option<f32> {
    let mut info = [0i32; 6];
    let req = 0x8018_4540u64 + code as u64;
    let r = unsafe { libc::ioctl(fd, req as _, info.as_mut_ptr()) };
    (r == 0 && info[5] > 0).then_some(info[5] as f32)
}

fn read_node(path: &str, kind: Kind, pad: &Pad) -> std::io::Result<()> {
    let mut f = File::open(path)?;
    if kind == Kind::Motion {
        let fd = f.as_raw_fd();
        let mut s = pad.state.lock().unwrap();
        s.acc_res = abs_res(fd, 0).unwrap_or(8192.0);
        s.gyro_res = abs_res(fd, 3).unwrap_or(1024.0);
    }
    let mut buf = [0u8; 24 * 64];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        for ev in buf[..n].chunks_exact(24) {
            let sec = i64::from_ne_bytes(ev[0..8].try_into().unwrap());
            let usec = i64::from_ne_bytes(ev[8..16].try_into().unwrap());
            let typ = u16::from_ne_bytes([ev[16], ev[17]]);
            let code = u16::from_ne_bytes([ev[18], ev[19]]);
            let val = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
            let ts = sec as f64 + usec as f64 / 1e6;
            match kind {
                Kind::Motion => pad.motion_event(typ, code, val, ts),
                _ => pad.handle(typ, code, val, kind == Kind::Touchpad, ts),
            }
        }
    }
}

/// Pick up the DualSense whenever it (re)appears.
pub fn spawn_watcher(pad: Arc<Pad>, stats: Arc<Stats>) {
    std::thread::Builder::new()
        .name("input-watch".into())
        .spawn(move || {
            let mut active: std::collections::HashMap<String, std::thread::JoinHandle<()>> = Default::default();
            loop {
                active.retain(|_, h| !h.is_finished());
                for (path, name, kind) in find_nodes() {
                    if active.contains_key(&path) {
                        continue;
                    }
                    if kind == Kind::Pad {
                        let ev = std::path::Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
                        let sys = format!("/sys/class/input/{ev}/device");
                        let phys = std::fs::read_to_string(format!("{sys}/phys")).unwrap_or_default();
                        let connection = if phys.starts_with("usb") { "USB" } else { "Bluetooth" };
                        stats.set_input(connection);
                        let input = std::fs::canonicalize(&sys)
                            .ok()
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .unwrap_or_default();
                        let uniq = std::fs::read_to_string(format!("{sys}/uniq")).unwrap_or_default().trim().to_string();
                        *pad.dev.lock().unwrap() =
                            Some(DevInfo { name: name.clone(), path: path.clone(), input, uniq, connection: connection.into() });
                    }
                    log::info!("input: {name} ({path})");
                    let (pad, stats, p2) = (pad.clone(), stats.clone(), path.clone());
                    let h = std::thread::spawn(move || {
                        let _ = read_node(&p2, kind, &pad);
                        log::info!("input: {p2} closed");
                        if kind == Kind::Pad {
                            stats.set_input("none");
                            *pad.dev.lock().unwrap() = None;
                        }
                        pad.reset();
                    });
                    active.insert(path, h);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("spawn input watcher");
}

/// Wall time of the press carried by the report just built, if any.
pub fn press_age_ms(sent_press: Option<f64>) -> Option<f32> {
    sent_press.map(|t| ((now_wall() - t) * 1000.0).max(0.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(b: &[u8; 30]) -> [f32; 4] {
        let r2 = std::f32::consts::SQRT_2;
        let g0 = b[5] as u32 | (b[6] as u32) << 8 | (b[7] as u32) << 16 | ((b[8] & 3) as u32) << 24;
        let g1 = b[9] as u32 | (b[10] as u32) << 8 | (b[11] as u32) << 16 | ((b[12] & 3) as u32) << 24;
        let g2 = b[13] as u32 | (b[14] as u32) << 8 | (b[15] as u32) << 16 | ((b[4] & 3) as u32) << 24;
        let om = (g2 >> 24) as usize;
        let c = [
            (g0 as f32 / (1u32 << 26) as f32 - 0.5) * r2,
            (g1 as f32 / (1u32 << 25) as f32 - 0.5) * r2,
            ((g2 & 0xFFFFFF) as f32 / (1u32 << 24) as f32 - 0.5) * r2,
        ];
        let mut q = [0f32; 4];
        q[om] = (1.0 - c.iter().map(|x| x * x).sum::<f32>()).max(0.0).sqrt();
        for k in 0..3 {
            q[(om + k + 1) & 3] = c[k];
        }
        q
    }

    #[test]
    fn report_matches_prototype() {
        // Same input through tools/switch2_pair_test.py gives these bytes.
        let pad = Pad::new();
        pad.state.lock().unwrap().opts.motion = false;
        for (t, c, v) in [(1, 305, 1), (3, 0, 255), (3, 1, 0), (3, 3, 10), (3, 4, 200), (3, 16, -1), (1, 316, 1)] {
            pad.handle(t, c, v, false, 0.0);
        }
        let r = pad.report(7, 0x27);
        assert_eq!(r[..15], crate::proto::unhex("0725020401e1cde184724e3800001e")[..]);
    }

    #[test]
    fn identity_carrier() {
        let pad = Pad::new();
        let mut s = pad.state.lock().unwrap();
        let b = s.motion_block30();
        assert_eq!(b[3], 0x0C);
        assert_eq!(b[29], 0x02);
        assert_eq!(&b[5..9], &[0, 0, 0, 2]);
        assert_eq!(i32::from_le_bytes(b[24..28].try_into().unwrap()), 4096 * 68963);
    }

    #[test]
    fn quaternion_roundtrip() {
        let pad = Pad::new();
        let mut s = pad.state.lock().unwrap();
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        for _ in 0..2000 {
            let t = [rnd(), rnd(), rnd(), rnd()];
            let n = t.iter().map(|c| c * c).sum::<f32>().sqrt();
            let q = t.map(|c| c / n);
            s.quat = q;
            s.omitted = 0;
            let got = decode(&s.motion_block30());
            let dot: f32 = (0..4).map(|i| got[i] * q[i]).sum();
            let sg = dot.signum();
            for i in 0..4 {
                assert!((got[i] - sg * q[i]).abs() < 1e-4, "{q:?} -> {got:?}");
            }
        }
    }

    #[test]
    fn pitch_integration() {
        let pad = Pad::new();
        let mut s = pad.state.lock().unwrap();
        s.motion = [0, 8192, 0, 90 * 1024, 0, 0]; // 90 deg/s about DualSense x
        for i in 0..=250u32 {
            s.motion_us = Some(i * 4000);
            s.motion_sample(i as f64 * 0.004, true);
        }
        let q = s.quat;
        assert!((q[0] - 0.7071).abs() < 0.01 && (q[1] - 0.7071).abs() < 0.01, "{q:?}");
    }
}
