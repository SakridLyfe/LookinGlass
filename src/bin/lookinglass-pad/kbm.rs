//! Keyboard and mouse as a Pro Controller 2 (INPUT.md phase 3).
//!
//! Keys map to buttons, WASD to the left stick (normalised diagonals, walk
//! key), and the mouse either to the right stick (distance-preserving, through
//! a model of the game's deadzone and response) or to the controller's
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

/// What an action id (keymap.rs) does.
fn out(action: &str) -> Option<Out> {
    Some(match action {
        "MoveUp" => Out::Move(0, 1),
        "MoveLeft" => Out::Move(-1, 0),
        "MoveDown" => Out::Move(0, -1),
        "MoveRight" => Out::Move(1, 0),
        "Walk" => Out::Walk,
        "ToggleMouse" => Out::ToggleMouse,
        b => {
            let (byte, bit) = button(b)?;
            Out::Button(byte, bit)
        }
    })
}

pub fn bindings(m: &crate::keymap::Map) -> HashMap<u16, Out> {
    m.iter().filter_map(|(k, a)| Some((*k, out(a)?))).collect()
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
    /// Measured response of the game; replaces deadzone and curve when set.
    pub response: Option<crate::response::Response>,
    /// Most turning owed after a fast flick, in seconds of full tilt.
    pub stick_max_owed: f32,
    /// Owed turning is delivered over about this long (lower = snappier).
    pub stick_catchup_ms: f32,
    /// Degrees per mouse count in gyro mode.
    pub gyro_sens: f32,
    pub invert_y: bool,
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
            response: None,
            stick_max_owed: 0.5,
            stick_catchup_ms: 12.0,
            gyro_sens: 0.05,
            invert_y: false,
            walk: 0.45,
            bindings: bindings(&crate::keymap::defaults()),
        }
    }
}

#[derive(Default)]
struct State {
    keys: HashSet<u16>,
    /// Recent mouse movement (time, dx, dy), newest last.
    moves: std::collections::VecDeque<(Instant, i32, i32)>,
    last_sample: Option<Instant>,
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
    /// Right stick held by a stick measurement, until a time.
    hold: Mutex<Option<((f32, f32), Instant)>>,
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
            hold: Mutex::new(None),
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

    /// Hold the right stick for a measurement (at most 2 s, so it lets go by
    /// itself if LookinGlass stops; None lets go now).
    pub fn set_hold(&self, stick: Option<((f32, f32), Duration)>) {
        *self.hold.lock().unwrap() = stick.map(|(s, d)| (s, Instant::now() + d.min(Duration::from_secs(2))));
    }

    /// The held stick, while LookinGlass is focused.
    pub fn held_stick(&self, now: Instant) -> Option<(f32, f32)> {
        let h = (*self.hold.lock().unwrap())?;
        (now < h.1 && self.focused()).then_some(h.0)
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
            st.sending = (0.0, 0.0);
        } else {
            c.right = stick_owed(&cfg, &mut st, dt_ms);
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
    // Below the game's slowest turn speed the stick can only send pulses:
    // less than half a pulse owed waits. Overshoot up to that is remembered, so
    // slow movement keeps its distance, but always below what would turn back.
    let horizon = (cfg.stick_catchup_ms / 1000.0).max(1e-3);
    let rest = cfg.response.as_ref().map_or((0.0, 0.0), |r| {
        // Round games: the threshold is on the length, so each axis gets 0.7.
        let (x, y) = r.rest(if r.axial { 1.0 } else { 0.7 });
        (x * horizon, y * horizon)
    });
    if ox * px < 0.0 {
        ox = ox.clamp(-rest.0, rest.0) * 0.99;
    }
    if oy * py < 0.0 {
        oy = oy.clamp(-rest.1, rest.1) * 0.99;
    }
    ox += dx as f32 * c;
    oy += dy as f32 * c * sy;
    let m = (ox * ox + oy * oy).sqrt();
    if m > cfg.stick_max_owed {
        ox *= cfg.stick_max_owed / m;
        oy *= cfg.stick_max_owed / m;
    }
    let m = (ox * ox + oy * oy).sqrt();
    let still = match &cfg.response {
        Some(r) if r.axial => ox.abs() <= rest.0 && oy.abs() <= rest.1,
        Some(r) => r.length(ox / horizon, oy / horizon) <= 0.5 * r.slowest(),
        None => m < 1e-5,
    };
    if still {
        st.owed = if cfg.response.is_some() { (ox, oy) } else { (0.0, 0.0) };
        st.sending = (0.0, 0.0);
        return None;
    }
    st.owed = (ox, oy);
    let (stick, sending) = match &cfg.response {
        // Measured: the game's own axes and vertical speed.
        Some(r) => r.stick(ox / horizon, oy / horizon),
        // Speed needed, as a fraction of the game's full-tilt speed, through
        // the inverse of the game's dead zone and curve.
        None => {
            let need = (m / horizon).min(1.0);
            let s = (cfg.stick_deadzone + (1.0 - cfg.stick_deadzone) * need.powf(1.0 / cfg.stick_curve.max(0.1))).min(1.0);
            ((ox / m * s, oy / m * s), (ox / m * need, oy / m * need))
        }
    };
    st.sending = sending;
    Some(stick)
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
    fn every_action_does_something() {
        assert!(crate::keymap::ACTIONS.iter().all(|a| out(a.0).is_some()));
        assert_eq!(bindings(&crate::keymap::defaults()).len(), crate::keymap::defaults().len());
    }

    #[test]
    fn rebound_key_drives_its_new_button() {
        let k = kbm_on();
        k.cfg.lock().unwrap().bindings = bindings(&crate::keymap::decode("20:X"));
        k.st.lock().unwrap().keys.extend([20u16, 57]); // T = X; Space is unbound now
        assert_eq!(k.sample(Instant::now(), [0; 3]).buttons, [0x08, 0, 0]);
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
    fn distance_is_preserved_through_a_measured_response() {
        let k = stick_kbm();
        let game = |s: f32| if s <= 0.2 { 0.0 } else { 0.04 + 0.96 * ((s - 0.2) / 0.8).powf(1.8) };
        let m: Vec<(f32, f32)> = (0..=50).map(|i| i as f32 / 50.0).map(|s| (s, game(s))).collect();
        k.cfg.lock().unwrap().response = crate::response::Response::fit(&m);
        assert!(k.cfg.lock().unwrap().response.is_some());
        let t0 = Instant::now();
        for (i, (dx, every, ms)) in [(1, 8, 400), (3, 4, 200), (40, 1, 20)].into_iter().enumerate() {
            let xs = run(&k, t0 + Duration::from_secs(i as u64 * 2), dx, every, ms, ms + 600);
            let got: f32 = xs.iter().map(|s| game(*s)).sum::<f32>() * 0.005;
            let want = (ms / every) as f32 * dx as f32 * 0.25 / 1000.0;
            assert!((got - want).abs() < want * 0.1, "{dx}/{every}ms: {got} vs {want}");
        }
    }

    const ZELDA: &str = "0.3500:0.0618 0.4000:0.1400 0.4500:0.1980 0.5000:0.2659 0.5500:0.3473 0.6000:0.4381 0.6500:0.5354 0.7000:0.6409 0.7500:0.7556 0.8000:0.8735 0.8500:1.0000";

    /// Sample every 10 ms (uneven, like the real link); returns the sticks.
    fn run_xy(k: &Kbm, (dx, dy): (i32, i32), move_ms: u64, total_ms: u64) -> Vec<(u64, (f32, f32))> {
        let t0 = Instant::now();
        let mut out = Vec::new();
        let mut next = 5;
        for t in 0..total_ms {
            let now = t0 + Duration::from_millis(t);
            if t < move_ms {
                k.st.lock().unwrap().moves.push_back((now, dx, dy));
            }
            if t == next {
                let dt = [7, 11, 9, 14, 10][out.len() % 5];
                next = t + dt;
                out.push((dt, k.sample(now, [0; 3]).right.unwrap_or((0.0, 0.0))));
            }
        }
        out
    }

    #[test]
    fn stick_rests_after_the_mouse_stops() {
        for (dx, dy) in [(3, 2), (-5, 5), (1, 0), (7, -1), (20, 13)] {
            let k = stick_kbm();
            k.cfg.lock().unwrap().response = crate::response::Response::decode(ZELDA);
            let xs = run_xy(&k, (dx, dy), 60, 1500);
            // Past the longest catch-up: never moves again, and never turned back.
            assert!(xs[xs.len() - 30..].iter().all(|x| x.1 == (0.0, 0.0)), "{dx},{dy}: {:?}", &xs[xs.len() - 6..]);
            assert!(xs.iter().all(|x| x.1.0 * dx as f32 >= 0.0 && x.1.1 * -dy as f32 >= 0.0), "{dx},{dy} reversed");
        }
    }

    #[test]
    fn stick_rests_after_small_moves_on_an_uneven_link() {
        let mut seed = 7u32;
        let mut rnd = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut bad = 0;
        for _ in 0..300 {
            let k = stick_kbm();
            k.cfg.lock().unwrap().response = crate::response::Response::decode(ZELDA);
            let (dx, dy) = (rnd(41) as i32 - 20, rnd(41) as i32 - 20);
            let mut now = Instant::now();
            let mut xs = Vec::new();
            k.sample(now, [0; 3]);
            k.st.lock().unwrap().moves.push_back((now, dx, dy));
            for _ in 0..60 {
                now += Duration::from_millis([5, 8, 10, 12, 16, 25, 45][rnd(7) as usize]);
                xs.push(k.sample(now, [0; 3]).right.unwrap_or((0.0, 0.0)));
            }
            let reversed = xs.iter().any(|x| x.0 * (dx as f32) < 0.0 || x.1 * (dy as f32) > 0.0);
            let busy = xs[30..].iter().any(|x| *x != (0.0, 0.0));
            bad += (reversed || busy) as u32;
        }
        assert_eq!(bad, 0, "of 300 moves reversed or never rested");
    }

    #[test]
    fn measurement_hold_expires_and_needs_focus() {
        let k = Kbm::default();
        let now = Instant::now();
        k.set_hold(Some(((0.5, 0.0), Duration::from_secs(60))));
        assert_eq!(k.held_stick(now), None, "not focused");
        k.set_focus(true);
        assert_eq!(k.held_stick(now), Some((0.5, 0.0)));
        assert_eq!(k.held_stick(now + Duration::from_millis(2100)), None, "capped at 2 s");
        k.set_hold(None);
        assert_eq!(k.held_stick(now), None);
    }

    #[test]
    fn aiming_mid_flick_leaves_nothing_owed() {
        let k = stick_kbm();
        let t0 = Instant::now();
        run(&k, t0, 40, 1, 30, 40);
        k.cfg.lock().unwrap().mode = MouseMode::Gyro;
        k.sample(t0 + Duration::from_millis(45), [0; 3]);
        k.cfg.lock().unwrap().mode = MouseMode::Stick;
        assert_eq!(k.sample(t0 + Duration::from_millis(50), [0; 3]).right, None);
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
