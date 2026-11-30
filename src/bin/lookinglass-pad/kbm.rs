//! Keyboard and mouse as a Pro Controller 2 (INPUT.md phase 3).
//!
//! Keys map to buttons, WASD to the left stick (normalised diagonals, walk
//! key), and the mouse either to the right stick (velocity -> deflection with
//! a deadzone offset, curve and short hold) or to the controller's
//! orientation (gyro aim: yaw about world up, pitch about the controller's
//! own x axis), or stick with gyro while the aim button is held.
//!
//! While sending, the devices are grabbed (EVIOCGRAB) so the desktop doesn't
//! also act on them. Right Ctrl releases / re-takes them; Ctrl+Alt+Esc always
//! releases; Super and Alt+Tab release and are passed on to the desktop
//! through a uinput keyboard, so they work on the first press.

use crate::pad::Pad;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEY_ESC: u16 = 1;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_RIGHTALT: u16 = 100;
const KEY_CAPSLOCK: u16 = 58;
const BTN_LEFT: u16 = 272;
const KEY_TAB: u16 = 15;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;
const MODIFIERS: [u16; 8] =
    [KEY_LEFTCTRL, KEY_RIGHTCTRL, KEY_LEFTALT, KEY_RIGHTALT, KEY_LEFTSHIFT, KEY_RIGHTSHIFT, KEY_LEFTMETA, KEY_RIGHTMETA];
/// Our virtual keyboard (passes desktop shortcuts on after releasing capture).
const VKBD_NAME: &str = "LookinGlass passthrough";

/// What a key or mouse button does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Out {
    /// Report byte (2..4) and bit.
    Button(usize, u8),
    /// Left stick direction (x right, y up).
    Move(i8, i8),
    /// Hold for a walk (partial) left-stick deflection.
    Walk,
    /// Flip mouse between stick and gyro.
    ToggleMouse,
}

/// Switch button by name -> (report byte, bit).
pub fn button(name: &str) -> Option<(usize, u8)> {
    Some(match name {
        "B" => (2, 0x01),
        "A" => (2, 0x02),
        "Y" => (2, 0x04),
        "X" => (2, 0x08),
        "R" => (2, 0x10),
        "ZR" => (2, 0x20),
        "Plus" => (2, 0x40),
        "RS" => (2, 0x80),
        "Down" => (3, 0x01),
        "Right" => (3, 0x02),
        "Left" => (3, 0x04),
        "Up" => (3, 0x08),
        "L" => (3, 0x10),
        "ZL" => (3, 0x20),
        "Minus" => (3, 0x40),
        "LS" => (3, 0x80),
        "Home" => (4, 0x01),
        "Capture" => (4, 0x02),
        "GR" => (4, 0x04),
        "GL" => (4, 0x08),
        "C" => (4, 0x10),
        _ => return None,
    })
}

/// Default PC-style layout (evdev codes).
pub fn default_bindings() -> HashMap<u16, Out> {
    let b = |n: &str| Out::Button(button(n).unwrap().0, button(n).unwrap().1);
    HashMap::from([
        (17, Out::Move(0, 1)),  // W
        (30, Out::Move(-1, 0)), // A
        (31, Out::Move(0, -1)), // S
        (32, Out::Move(1, 0)),  // D
        (KEY_LEFTALT, Out::Walk),
        (KEY_CAPSLOCK, Out::ToggleMouse),
        (57, b("B")),      // Space
        (18, b("A")),      // E
        (19, b("X")),      // R
        (33, b("Y")),      // F
        (16, b("L")),      // Q
        (34, b("R")),      // G
        (42, b("LS")),     // Left Shift
        (46, b("RS")),     // C
        (KEY_ESC, b("Plus")),
        (15, b("Minus")),  // Tab
        (35, b("Home")),   // H
        (88, b("Capture")), // F12
        (103, b("Up")),
        (108, b("Down")),
        (105, b("Left")),
        (106, b("Right")),
        (2, b("Up")),      // 1
        (3, b("Right")),   // 2
        (4, b("Down")),    // 3
        (5, b("Left")),    // 4
        (BTN_LEFT, b("ZR")),
        (273, b("ZL")),    // right button
        (274, b("RS")),    // middle
        (275, b("L")),     // side (back)
        (276, b("R")),     // extra (forward)
    ])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseMode {
    Stick,
    Gyro,
    /// Stick, gyro while the aim button is held.
    Hybrid,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    pub mode: MouseMode,
    /// Report byte/bit that switches Hybrid to gyro (default ZL).
    pub aim_button: (usize, u8),
    /// Mouse sensitivity: seconds of full-tilt turning per 1000 counts.
    pub stick_sens: f32,
    /// The game's inner stick deadzone (no camera movement below it).
    pub stick_deadzone: f32,
    /// The game's response: camera speed ~ ((s - deadzone) / (1 - deadzone))^curve.
    /// We send the inverse, so camera speed follows mouse speed.
    pub stick_curve: f32,
    /// Most turning owed after a fast flick, in seconds of full tilt.
    pub stick_max_owed: f32,
    /// Owed turning is delivered over about this long (lower = snappier).
    pub stick_catchup_ms: f32,
    /// Degrees per mouse count in gyro mode.
    pub gyro_sens: f32,
    pub invert_y: bool,
    /// Right-stick smoothing time constant (0 = off, the default).
    pub stick_smooth_ms: f32,
    /// The mouse counts as stopped this long after its last movement.
    pub stick_hold_ms: f32,
    /// Start boost: extra deflection when a movement begins (0 = off),
    /// decaying over `stick_boost_ms`, to beat the game's deadzone and
    /// camera ramp-up.
    pub stick_boost: f32,
    pub stick_boost_ms: f32,
    /// Stop brake: a brief push the other way when the mouse stops (0 =
    /// off), to cancel the game's camera easing-out.
    pub stick_brake: f32,
    pub stick_brake_ms: f32,
    /// Left-stick deflection while the walk key is held.
    pub walk: f32,
    pub bindings: HashMap<u16, Out>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: MouseMode::Hybrid,
            aim_button: button("ZL").unwrap(),
            // 1000 counts (~1.6 cm at 1600 DPI) = 0.25 s of full-tilt turning.
            stick_sens: 0.25,
            stick_deadzone: 0.15,
            stick_curve: 1.0,
            stick_max_owed: 0.5,
            stick_catchup_ms: 12.0,
            gyro_sens: 0.05,
            invert_y: false,
            stick_smooth_ms: 0.0,
            stick_hold_ms: 20.0,
            stick_boost: 0.5,
            stick_boost_ms: 70.0,
            stick_brake: 0.0,
            stick_brake_ms: 30.0,
            walk: 0.45,
            bindings: default_bindings(),
        }
    }
}

#[derive(Default)]
struct State {
    keys: HashSet<u16>,
    /// Recent mouse movement (time, dx, dy), newest last.
    moves: std::collections::VecDeque<(Instant, i32, i32)>,
    last_sample: Option<Instant>,
    /// Right-stick output (after smoothing).
    smooth: (f32, f32),
    /// The current movement began at (for the start boost).
    move_start: Option<Instant>,
    /// Last deflection while moving (for the stop brake).
    last_out: (f32, f32),
    brake: Option<(Instant, (f32, f32))>,
    /// Turning owed to the mouse, in seconds of full tilt (x, y up).
    owed: (f32, f32),
    /// Camera speed (fraction of full tilt, x, y) of the deflection last sent.
    sending: (f32, f32),
    /// Mouse mode flipped by the toggle key.
    toggled: bool,
}

/// What keyboard and mouse add to one report.
#[derive(Default, Debug, PartialEq)]
pub struct Contribution {
    pub buttons: [u8; 3],
    pub left: Option<(f32, f32)>,
    pub right: Option<(f32, f32)>,
}

pub struct Kbm {
    pub cfg: Mutex<Config>,
    st: Mutex<State>,
    /// Devices are grabbed (input goes only to the console).
    pub captured: AtomicBool,
    /// The user released them with Right Ctrl / Ctrl+Alt+Esc.
    pub released: AtomicBool,
    /// Capture is allowed now (enabled, bridge on, console connected,
    /// LookinGlass focused).
    pub eligible: AtomicBool,
    /// LookinGlass says its window is focused; refreshed every second, so a
    /// closed or stuck LookinGlass releases the devices within 3 s.
    pub focus_until: Mutex<Option<Instant>>,
    devices: Mutex<Vec<(String, Arc<File>, bool, bool)>>,
    /// Virtual keyboard (uinput) for passing desktop shortcuts on.
    vkbd: Mutex<Option<File>>,
    /// Keys pressed on the virtual keyboard, released when the real key is.
    mirrored: Mutex<HashSet<u16>>,
}

impl Default for Kbm {
    fn default() -> Self {
        Self {
            cfg: Mutex::new(Config::default()),
            st: Mutex::new(State::default()),
            captured: AtomicBool::new(false),
            released: AtomicBool::new(false),
            eligible: AtomicBool::new(false),
            focus_until: Mutex::new(None),
            devices: Mutex::new(Vec::new()),
            vkbd: Mutex::new(None),
            mirrored: Mutex::new(HashSet::new()),
        }
    }
}

impl Kbm {
    pub fn focused(&self) -> bool {
        self.focus_until.lock().unwrap().is_some_and(|t| Instant::now() < t)
    }

    /// LookinGlass focus report. Gaining focus re-captures (like clicking
    /// back into a PC game).
    pub fn set_focus(&self, focused: bool) {
        let was = self.focused();
        *self.focus_until.lock().unwrap() = focused.then(|| Instant::now() + Duration::from_secs(3));
        if focused && !was {
            self.released.store(false, Ordering::SeqCst);
        }
    }

    /// Evdev codes held now, for the Key map window. Empty unless captured:
    /// what's typed on the desktop (passwords included) must never be published.
    pub fn held(&self) -> Vec<u16> {
        if !self.active() {
            return Vec::new();
        }
        let mut v: Vec<u16> = self.st.lock().unwrap().keys.iter().copied().collect();
        v.sort();
        v
    }

    /// Keyboard and mouse are driving the controller right now.
    pub fn active(&self) -> bool {
        self.captured.load(Ordering::SeqCst)
    }

    /// (keyboards, mice) found.
    pub fn counts(&self) -> (usize, usize) {
        let d = self.devices.lock().unwrap();
        (d.iter().filter(|x| x.2).count(), d.iter().filter(|x| x.3).count())
    }

    /// Is the mouse in gyro mode at this moment?
    pub fn mouse_is_gyro(&self, pad_bits: [u8; 3]) -> bool {
        let cfg = self.cfg.lock().unwrap();
        let st = self.st.lock().unwrap();
        let aim = {
            let (byte, mask) = cfg.aim_button;
            let from_keys = st.keys.iter().any(|k| cfg.bindings.get(k) == Some(&Out::Button(byte, mask)));
            from_keys || pad_bits[byte - 2] & mask != 0
        };
        let base = match cfg.mode {
            MouseMode::Stick => false,
            MouseMode::Gyro => true,
            MouseMode::Hybrid => aim,
        };
        base != st.toggled
    }

    /// Grab or release every device.
    fn set_grab(&self, on: bool) {
        if self.captured.swap(on, Ordering::SeqCst) == on {
            return;
        }
        for (name, f, ..) in self.devices.lock().unwrap().iter() {
            let r = unsafe { libc::ioctl(f.as_raw_fd(), 0x4004_4590u64 as _, on as libc::c_int) }; // EVIOCGRAB
            if r < 0 {
                log::warn!("kbm: can't {} {name}: {}", if on { "grab" } else { "release" }, std::io::Error::last_os_error());
            }
        }
        if !on {
            let mut st = self.st.lock().unwrap();
            let toggled = st.toggled;
            *st = State { toggled, ..Default::default() };
        }
        log::info!("keyboard and mouse {}", if on { "captured (Right Ctrl releases)" } else { "released" });
    }

    /// Re-evaluate capture (called a few times a second and on hotkeys).
    pub fn update_grab(&self) {
        let want = self.eligible.load(Ordering::SeqCst) && !self.released.load(Ordering::SeqCst);
        self.set_grab(want);
    }

    /// Buttons, left stick (WASD) and right stick (mouse in stick mode) for
    /// the report being built now.
    pub fn sample(&self, now: Instant, pad_bits: [u8; 3]) -> Contribution {
        if !self.active() {
            return Contribution::default();
        }
        let gyro = self.mouse_is_gyro(pad_bits);
        let cfg = self.cfg.lock().unwrap();
        let mut st = self.st.lock().unwrap();
        let mut c = Contribution::default();
        let (mut mx, mut my, mut walk) = (0i32, 0i32, false);
        for k in &st.keys {
            match cfg.bindings.get(k) {
                Some(Out::Button(byte, mask)) => c.buttons[byte - 2] |= mask,
                Some(Out::Move(x, y)) => {
                    mx += *x as i32;
                    my += *y as i32;
                }
                Some(Out::Walk) => walk = true,
                _ => {}
            }
        }
        // WASD: opposite keys cancel, diagonals have length 1.
        if mx != 0 || my != 0 {
            let (x, y) = (mx.signum() as f32, my.signum() as f32);
            let n = (x * x + y * y).sqrt().max(1e-6);
            let s = if walk { cfg.walk } else { 1.0 };
            c.left = Some((x / n * s, y / n * s));
        }
        // Mouse -> right stick.
        let dt_ms = st.last_sample.map_or(5.0, |t| now.duration_since(t).as_secs_f32() * 1000.0).clamp(1.0, 50.0);
        st.last_sample = Some(now);
        if gyro {
            st.moves.clear();
            st.owed = (0.0, 0.0);
            st.smooth = (0.0, 0.0);
            st.move_start = None;
            st.brake = None;
        } else if let Some(out) = stick_owed(&cfg, &mut st, dt_ms) {
            let a = if cfg.stick_smooth_ms <= 0.5 { 1.0 } else { 1.0 - (-dt_ms / cfg.stick_smooth_ms).exp() };
            st.smooth = (st.smooth.0 + a * (out.0 - st.smooth.0), st.smooth.1 + a * (out.1 - st.smooth.1));
            c.right = Some(st.smooth);
        } else {
            st.smooth = (0.0, 0.0);
        }
        c
    }

    /// Press (1) or release (0) a key on the virtual keyboard.
    fn inject(&self, code: u16, value: i32) {
        use std::io::Write;
        let mut g = self.vkbd.lock().unwrap();
        let Some(f) = g.as_mut() else { return };
        let ev = |typ: u16, code: u16, val: i32| {
            let mut e = [0u8; 24];
            e[16..18].copy_from_slice(&typ.to_ne_bytes());
            e[18..20].copy_from_slice(&code.to_ne_bytes());
            e[20..24].copy_from_slice(&val.to_ne_bytes());
            e
        };
        let _ = f.write_all(&ev(1, code, value));
        let _ = f.write_all(&ev(0, 0, 0));
    }

    fn key(&self, pad: &Pad, code: u16, down: bool) {
        // A key the virtual keyboard pressed for the desktop: release it there.
        if !down && self.mirrored.lock().unwrap().remove(&code) {
            self.inject(code, 0);
        }
        // Desktop shortcuts (Super, Alt+Tab) leave the game like a PC game:
        // release capture, then pass the shortcut on so it works first time.
        if down && self.active() {
            let held: Vec<u16> = {
                let st = self.st.lock().unwrap();
                MODIFIERS.iter().copied().filter(|m| st.keys.contains(m)).collect()
            };
            let alt = held.contains(&KEY_LEFTALT) || held.contains(&KEY_RIGHTALT);
            if code == KEY_LEFTMETA || code == KEY_RIGHTMETA || (code == KEY_TAB && alt) {
                self.released.store(true, Ordering::SeqCst);
                self.update_grab();
                let mut m = self.mirrored.lock().unwrap();
                for k in held.into_iter().chain([code]) {
                    self.inject(k, 1);
                    m.insert(k);
                }
                log::info!("desktop shortcut: keyboard and mouse released");
                return;
            }
        }
        // Hotkeys work whether or not the devices are captured.
        {
            let st = self.st.lock().unwrap();
            let ctrl = st.keys.contains(&KEY_LEFTCTRL) || st.keys.contains(&KEY_RIGHTCTRL);
            let alt = st.keys.contains(&KEY_LEFTALT) || st.keys.contains(&KEY_RIGHTALT);
            drop(st);
            if down && code == KEY_ESC && ctrl && alt {
                self.released.store(true, Ordering::SeqCst);
                self.update_grab();
                return;
            }
            if down && code == KEY_RIGHTCTRL && self.eligible.load(Ordering::SeqCst) {
                let r = !self.released.load(Ordering::SeqCst);
                self.released.store(r, Ordering::SeqCst);
                self.update_grab();
                return;
            }
        }
        let active = self.active();
        // Lock order everywhere: cfg, then st.
        let cfg = self.cfg.lock().unwrap();
        let mut st = self.st.lock().unwrap();
        // Not captured: this is desktop typing. Keep only the modifiers the
        // release hotkeys need.
        if !down {
            st.keys.remove(&code);
        } else if active || MODIFIERS.contains(&code) {
            st.keys.insert(code);
        }
        if !active {
            return;
        }
        if down && cfg.bindings.get(&code) == Some(&Out::ToggleMouse) {
            st.toggled = !st.toggled;
            log::info!("mouse: {}", if st.toggled { "toggled" } else { "back to its mode" });
        }
        let bound = cfg.bindings.contains_key(&code);
        drop(cfg);
        drop(st);
        if bound {
            pad.kbm_input(down);
        }
    }

    fn mouse(&self, pad: &Pad, dx: i32, dy: i32) {
        if !self.active() {
            return;
        }
        if self.mouse_is_gyro(pad.button_bits()) {
            let (sens, inv) = {
                let c = self.cfg.lock().unwrap();
                (c.gyro_sens, c.invert_y)
            };
            // Mouse right = turn right (negative yaw about up); mouse up
            // (dy < 0) = nose up (positive pitch).
            let yaw = -dx as f32 * sens;
            let pitch = -dy as f32 * sens * if inv { -1.0 } else { 1.0 };
            pad.rotate_aim(yaw, pitch);
        } else {
            let mut st = self.st.lock().unwrap();
            st.moves.push_back((Instant::now(), dx, dy));
        }
        pad.kbm_input(false);
    }
}

/// Mouse -> right stick, preserving distance (like XIM's translators, which
/// model each game's stick response and turn cap): mouse counts become
/// turning owed, in seconds of full-tilt; each report sends the deflection
/// that, through the game's deadzone and response curve, delivers the owed
/// turning over the next `stick_catchup_ms`. Small moves sit just past the
/// deadzone instead of vanishing in it; flicks faster than the game's turn cap
/// hold full tilt longer until the camera has turned the whole way.
fn stick_owed(cfg: &Config, st: &mut State, dt_ms: f32) -> Option<(f32, f32)> {
    let (mut dx, mut dy) = (0i32, 0i32);
    for (_, x, y) in st.moves.drain(..) {
        dx += x;
        dy += y;
    }
    let c = cfg.stick_sens / 1000.0;
    let sy = if cfg.invert_y { 1.0 } else { -1.0 }; // mouse down = +; stick up = +
    // What the deflection held since the last report has turned the camera.
    let dt = (dt_ms / 1000.0).clamp(0.0, 0.05);
    let (px, py) = st.owed;
    let (mut ox, mut oy) = (px - st.sending.0 * dt, py - st.sending.1 * dt);
    // Never overshoot into a reverse turn.
    if ox * px < 0.0 {
        ox = 0.0;
    }
    if oy * py < 0.0 {
        oy = 0.0;
    }
    ox += dx as f32 * c;
    oy += dy as f32 * c * sy;
    let m = (ox * ox + oy * oy).sqrt();
    if m > cfg.stick_max_owed {
        ox *= cfg.stick_max_owed / m;
        oy *= cfg.stick_max_owed / m;
    }
    let m = (ox * ox + oy * oy).sqrt();
    if m < 1e-5 {
        st.owed = (0.0, 0.0);
        st.sending = (0.0, 0.0);
        return None;
    }
    let horizon = (cfg.stick_catchup_ms / 1000.0).max(1e-3);
    // Speed needed, as a fraction of the game's full-tilt speed.
    let need = (m / horizon).min(1.0);
    st.owed = (ox, oy);
    st.sending = (ox / m * need, oy / m * need);
    // Invert the game's response: speed fraction -> stick deflection.
    let s = cfg.stick_deadzone + (1.0 - cfg.stick_deadzone) * need.powf(1.0 / cfg.stick_curve.max(0.1));
    let s = s.min(1.0);
    Some((ox / m * s, oy / m * s))
}

/// Mouse movement -> right-stick deflection, or None when the stick should
/// rest. (Speed-based; superseded by `stick_owed`.)
///
/// Speed is measured over an adaptive window: just the newest reports when the
/// mouse moves fast (no added lag), stretching up to 30 ms for slow movement
/// until there are enough counts for a steady reading (a slow mouse sends
/// single counts, which per report would flicker between 0 and something).
/// Output starts just past the game's deadzone; a decaying start boost beats
/// the deadzone and the camera's ramp-up; an optional stop brake pushes the
/// other way briefly to cancel the camera's easing-out.
#[allow(dead_code)]
fn stick_from_mouse(cfg: &Config, st: &mut State, now: Instant) -> Option<(f32, f32)> {
    const MIN_COUNTS: i32 = 4;
    const MIN_WINDOW_MS: f32 = 4.0;
    const MAX_WINDOW_MS: f32 = 30.0;
    let age = |t: Instant| now.saturating_duration_since(t).as_secs_f32() * 1000.0;
    while st.moves.front().is_some_and(|m| age(m.0) > MAX_WINDOW_MS + cfg.stick_hold_ms) {
        st.moves.pop_front();
    }
    let moving = st.moves.back().is_some_and(|m| age(m.0) <= cfg.stick_hold_ms.max(4.0));
    if !moving {
        // Just stopped: brake once, then rest.
        if st.move_start.take().is_some() {
            let (x, y) = st.last_out;
            let m = (x * x + y * y).sqrt();
            if cfg.stick_brake > 0.0 && m > cfg.stick_deadzone + 0.05 {
                let b = (cfg.stick_deadzone + cfg.stick_brake * (m - cfg.stick_deadzone)).min(1.0);
                let until = now + Duration::from_secs_f32(cfg.stick_brake_ms / 1000.0);
                st.brake = Some((until, (-x / m * b, -y / m * b)));
            }
        }
        st.moves.clear();
        return match st.brake {
            Some((until, v)) if now < until => Some(v),
            _ => {
                st.brake = None;
                None
            }
        };
    }
    st.brake = None;
    // Adaptive window, newest backwards.
    let (mut sx, mut sy, mut span) = (0i32, 0i32, 0.0f32);
    for &(t, dx, dy) in st.moves.iter().rev() {
        let a = age(t);
        if a > MAX_WINDOW_MS {
            break;
        }
        sx += dx;
        sy += dy;
        span = a;
        if sx.abs() + sy.abs() >= MIN_COUNTS && a >= MIN_WINDOW_MS {
            break;
        }
    }
    let span = span.max(MIN_WINDOW_MS);
    let sy_sign = if cfg.invert_y { 1.0 } else { -1.0 }; // mouse down = +; stick up = +
    let (vx, vy) = (sx as f32 / span * cfg.stick_sens, sy as f32 / span * cfg.stick_sens * sy_sign);
    let m = (vx * vx + vy * vy).sqrt();
    if m < 1e-5 {
        return None;
    }
    let start = *st.move_start.get_or_insert(now);
    let since = now.duration_since(start).as_secs_f32() * 1000.0;
    let boost = 1.0 + cfg.stick_boost * (-since / cfg.stick_boost_ms.max(1.0)).exp();
    let shaped = (m.min(1.0).powf(cfg.stick_curve) * boost).min(1.0);
    let out = cfg.stick_deadzone + (1.0 - cfg.stick_deadzone) * shaped;
    st.last_out = (vx / m * out, vy / m * out);
    Some(st.last_out)
}

/// The layout for the Key map window: (keys label, evdev codes, what it does).
pub fn layout() -> Vec<(&'static str, Vec<u16>, &'static str)> {
    vec![
        ("W A S D", vec![17, 30, 31, 32], "Left stick"),
        ("Left Alt", vec![KEY_LEFTALT], "Walk (hold)"),
        ("Mouse", vec![], "Right stick, gyro while aiming"),
        ("Left click", vec![BTN_LEFT], "ZR"),
        ("Right click", vec![273], "ZL (aim)"),
        ("Middle click / C", vec![274, 46], "Right stick click"),
        ("Left Shift", vec![42], "Left stick click"),
        ("Space", vec![57], "B"),
        ("E", vec![18], "A"),
        ("R", vec![19], "X"),
        ("F", vec![33], "Y"),
        ("Q / Mouse back", vec![16, 275], "L"),
        ("G / Mouse forward", vec![34, 276], "R"),
        ("1 / Up", vec![2, 103], "D-pad up"),
        ("2 / Right", vec![3, 106], "D-pad right"),
        ("3 / Down", vec![4, 108], "D-pad down"),
        ("4 / Left", vec![5, 105], "D-pad left"),
        ("Esc", vec![KEY_ESC], "Plus"),
        ("Tab", vec![15], "Minus"),
        ("H", vec![35], "Home"),
        ("F12", vec![88], "Capture"),
        ("Caps Lock", vec![KEY_CAPSLOCK], "Swap mouse stick / gyro"),
        ("Right Ctrl", vec![KEY_RIGHTCTRL], "Release / capture"),
    ]
}

// ---------------------------------------------------------------- devices

/// The `capabilities/<kind>` bitmap of an input device.
fn caps(ev: &str, kind: &str) -> Vec<u64> {
    let t = std::fs::read_to_string(format!("/sys/class/input/{ev}/device/capabilities/{kind}")).unwrap_or_default();
    t.split_whitespace().rev().map(|w| u64::from_str_radix(w, 16).unwrap_or(0)).collect()
}

fn has(bits: &[u64], n: usize) -> bool {
    bits.get(n / 64).is_some_and(|w| w >> (n % 64) & 1 == 1)
}

/// (path, name, is keyboard, is mouse) for every keyboard/mouse node.
fn find() -> Vec<(String, String, bool, bool)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/input") else { return out };
    for e in rd.flatten() {
        let ev = e.file_name().to_string_lossy().into_owned();
        if !ev.starts_with("event") {
            continue;
        }
        let name = std::fs::read_to_string(format!("/sys/class/input/{ev}/device/name")).unwrap_or_default().trim().to_string();
        if name.contains("DualSense") || name.contains("Wireless Controller") || name == VKBD_NAME {
            continue;
        }
        let (key, rel) = (caps(&ev, "key"), caps(&ev, "rel"));
        let kb = has(&key, 30) && has(&key, 57) && has(&key, 17); // A, Space, W
        let mouse = has(&rel, 0) && has(&rel, 1) && has(&key, BTN_LEFT as usize);
        if kb || mouse {
            out.push((format!("/dev/input/{ev}"), name, kb, mouse));
        }
    }
    out.sort();
    out
}

fn read_dev(f: Arc<File>, kbm: &Kbm, pad: &Pad) -> std::io::Result<()> {
    let mut buf = [0u8; 24 * 64];
    let (mut dx, mut dy) = (0i32, 0i32);
    loop {
        let n = (&*f).read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        for ev in buf[..n].chunks_exact(24) {
            let typ = u16::from_ne_bytes([ev[16], ev[17]]);
            let code = u16::from_ne_bytes([ev[18], ev[19]]);
            let val = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
            match typ {
                1 if val != 2 => kbm.key(pad, code, val == 1), // EV_KEY, ignore autorepeat
                2 if code == 0 => dx += val,                    // REL_X
                2 if code == 1 => dy += val,                    // REL_Y
                0 if code == 0 && (dx != 0 || dy != 0) => {
                    kbm.mouse(pad, dx, dy);
                    dx = 0;
                    dy = 0;
                }
                _ => {}
            }
        }
    }
}

/// A uinput keyboard that can send any key (for desktop shortcuts).
fn open_vkbd() -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput")?;
    let fd = f.as_raw_fd();
    let io = |req: u64, arg: libc::c_ulong| -> std::io::Result<()> {
        if unsafe { libc::ioctl(fd, req as _, arg) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    };
    io(0x4004_5564, 1)?; // UI_SET_EVBIT EV_KEY
    for k in 1..=248u64 {
        io(0x4004_5565, k)?; // UI_SET_KEYBIT
    }
    // struct uinput_setup: input_id (bustype, vendor, product, version), name[80], ff_effects_max.
    let mut setup = [0u8; 92];
    setup[0..2].copy_from_slice(&0x06u16.to_ne_bytes()); // BUS_VIRTUAL
    setup[8..8 + VKBD_NAME.len()].copy_from_slice(VKBD_NAME.as_bytes());
    if unsafe { libc::ioctl(fd, 0x405c_5503u64 as _, setup.as_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error()); // UI_DEV_SETUP
    }
    io(0x5501, 0)?; // UI_DEV_CREATE
    Ok(f)
}

/// Pick up keyboards and mice as they come and go.
pub fn spawn(pad: Arc<Pad>) {
    match open_vkbd() {
        Ok(f) => *pad.kbm.vkbd.lock().unwrap() = Some(f),
        Err(e) => log::warn!("kbm: no virtual keyboard for desktop shortcuts ({e}); they'll need a second press"),
    }
    std::thread::Builder::new()
        .name("kbm-watch".into())
        .spawn(move || {
            let mut active: HashMap<String, std::thread::JoinHandle<()>> = HashMap::new();
            loop {
                active.retain(|p, h| {
                    let alive = !h.is_finished();
                    if !alive {
                        pad.kbm.devices.lock().unwrap().retain(|d| &d.0 != p);
                    }
                    alive
                });
                for (path, name, kb, mouse) in find() {
                    if active.contains_key(&path) {
                        continue;
                    }
                    let Ok(f) = File::open(&path) else { continue };
                    let f = Arc::new(f);
                    if pad.kbm.active() {
                        unsafe { libc::ioctl(f.as_raw_fd(), 0x4004_4590u64 as _, 1 as libc::c_int) };
                    }
                    log::info!("kbm: {name} ({path}){}{}", if kb { " keyboard" } else { "" }, if mouse { " mouse" } else { "" });
                    pad.kbm.devices.lock().unwrap().push((path.clone(), f.clone(), kb, mouse));
                    let pad2 = pad.clone();
                    let h = std::thread::spawn(move || {
                        let _ = read_dev(f, &pad2.kbm, &pad2);
                    });
                    active.insert(path, h);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .expect("spawn kbm watcher");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kbm_on() -> Kbm {
        let k = Kbm::default();
        k.cfg.lock().unwrap().enabled = true;
        k.captured.store(true, Ordering::SeqCst);
        k
    }

    #[test]
    fn wasd_diagonal_is_unit_and_opposites_cancel() {
        let k = kbm_on();
        k.st.lock().unwrap().keys.extend([17u16, 32]); // W + D
        let c = k.sample(Instant::now(), [0; 3]);
        let (x, y) = c.left.unwrap();
        assert!((x * x + y * y - 1.0).abs() < 1e-5 && x > 0.0 && y > 0.0);
        k.st.lock().unwrap().keys = HashSet::from([30u16, 32]); // A + D
        assert_eq!(k.sample(Instant::now(), [0; 3]).left, None);
        k.st.lock().unwrap().keys = HashSet::from([17u16, KEY_LEFTALT]); // walk
        let (_, y) = k.sample(Instant::now(), [0; 3]).left.unwrap();
        assert!((y - 0.45).abs() < 1e-5);
    }

    #[test]
    fn desktop_typing_is_not_recorded_or_published() {
        let pad = Pad::new();
        for code in [30u16, 57, 18, KEY_LEFTCTRL] {
            pad.kbm.key(&pad, code, true);
        }
        assert!(pad.kbm.held().is_empty());
        assert_eq!(pad.kbm.st.lock().unwrap().keys, HashSet::from([KEY_LEFTCTRL]));
        pad.kbm.captured.store(true, Ordering::SeqCst);
        pad.kbm.key(&pad, 57, true);
        assert!(pad.kbm.held().contains(&57));
    }

    #[test]
    fn buttons_map() {
        let k = kbm_on();
        k.st.lock().unwrap().keys.extend([57u16, BTN_LEFT]); // Space = B, LMB = ZR
        let c = k.sample(Instant::now(), [0; 3]);
        assert_eq!(c.buttons, [0x01 | 0x20, 0, 0]);
    }

    fn stick_kbm() -> Kbm {
        let k = kbm_on();
        k.cfg.lock().unwrap().mode = MouseMode::Stick;
        k
    }

    /// Feed mouse reports and sample every 5 ms; returns the stick x per report.
    fn run(k: &Kbm, t0: Instant, dx: i32, every_ms: u64, move_ms: u64, total_ms: u64) -> Vec<f32> {
        let mut out = Vec::new();
        let mut next = 0;
        for t in 0..total_ms {
            let now = t0 + Duration::from_millis(t);
            if t < move_ms && t >= next {
                k.st.lock().unwrap().moves.push_back((now, dx, 0));
                next += every_ms;
            }
            if t % 5 == 4 {
                out.push(k.sample(now, [0; 3]).right.map_or(0.0, |r| r.0));
            }
        }
        out
    }

    /// Turning delivered (full-tilt seconds) through the game model.
    fn delivered(k: &Kbm, xs: &[f32]) -> f32 {
        let c = k.cfg.lock().unwrap();
        xs.iter()
            .map(|s| if *s <= c.stick_deadzone + 1e-6 { 0.0 } else { ((s - c.stick_deadzone) / (1.0 - c.stick_deadzone)).powf(c.stick_curve) })
            .sum::<f32>()
            * 0.005
    }

    #[test]
    fn distance_is_preserved_slow_and_fast() {
        let k = stick_kbm();
        let t0 = Instant::now();
        // Slow: 1 count every 4 ms for 200 ms (50 counts).
        let slow = run(&k, t0, 1, 4, 200, 400);
        let want = 50.0 * 0.25 / 1000.0;
        assert!((delivered(&k, &slow) - want).abs() < want * 0.1, "{} vs {want}", delivered(&k, &slow));
        assert!(slow[5..38].iter().all(|x| *x > 0.15), "slow movement never drops into the deadzone");
        // Fast flick: 40 counts/ms for 30 ms = 1200 counts = 0.3 s of full tilt,
        // longer than the flick: full tilt continues after the mouse stops.
        let fast = run(&k, t0 + Duration::from_secs(1), 40, 1, 30, 700);
        let want = 1200.0 * 0.25 / 1000.0;
        assert!((delivered(&k, &fast) - want).abs() < want * 0.1, "{} vs {want}", delivered(&k, &fast));
        assert!(fast[20] > 0.99, "still at full tilt 100 ms after a 30 ms flick");
        assert_eq!(*fast.last().unwrap(), 0.0, "rests once caught up");
    }

    #[test]
    fn owed_turning_is_capped() {
        let k = stick_kbm();
        let huge = run(&k, Instant::now(), 500, 1, 30, 2000);
        assert!(delivered(&k, &huge) <= 0.55, "{}", delivered(&k, &huge));
    }

    #[test]
    fn hybrid_uses_gyro_while_aiming() {
        let k = kbm_on();
        assert!(!k.mouse_is_gyro([0; 3]));
        assert!(k.mouse_is_gyro([0, 0x20, 0])); // ZL held on the controller
        k.st.lock().unwrap().keys.insert(273); // right mouse button = ZL
        assert!(k.mouse_is_gyro([0; 3]));
    }
}
