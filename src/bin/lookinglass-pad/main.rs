//! lookinglass-pad: sends a PC controller to a Nintendo Switch 2 as a Pro
//! Controller 2, over this PC's own Bluetooth adapter.
//!
//! Runs as a system service (it needs the kernel Bluetooth management socket,
//! a raw HCI socket and the input devices). LookinGlass controls it through a
//! Unix socket with one JSON object per line:
//!
//!   -> {"cmd":"subscribe"}           stats every 200 ms: {"type":"stats",...}, and
//!                                      {"type":"held","held":[..]} when captured keys change
//!   -> {"cmd":"enable"} / {"cmd":"disable"}
//!   -> {"cmd":"pair"}                forget the console and advertise for pairing
//!   -> {"cmd":"forget"}
//!   -> {"cmd":"wake"}                send the wake/connect signal for 10 s
//!   -> {"cmd":"recenter"}            gyro: current orientation becomes forward
//!   -> {"cmd":"identify"}            rumble and flash the controller
//!   -> {"cmd":"kbm","enabled":true,"mouse":"hybrid|stick|gyro","aim_button":"ZL","bindings":"57:B 18:A",
//!       "stick_sens":0.25,"stick_deadzone":0.15,"stick_curve":1.0,"gyro_sens":0.05,"invert_y":false}
//!   -> {"cmd":"stick","x":0.5,"y":0,"ms":1500}  hold the right stick (measuring)
//!   -> {"cmd":"release"} / {"cmd":"capture"}   keyboard and mouse to the desktop / back
//!   -> {"cmd":"focus","focused":true}  LookinGlass focus, every second (capture needs it)
//!   -> {"cmd":"options","motion":true,"gyro_gain":1.0,"invert_pitch":false,"invert_yaw":false,"swap_ab":false}
//!   <- {"type":"ok"} / {"type":"error","message":...}
//!
//! How it works (no BlueZ GATT, which would put its own services at the low
//! handles the console addresses directly): kernel mgmt "Add Advertising" with
//! the Nintendo bytes; our own ATT server on an LE L2CAP socket with the real
//! controller's handle layout; the 0x15 pairing handshake, its key handed to
//! the kernel with "Load Long Term Keys"; whole input reports sent through a
//! raw HCI socket. The Python prototype is tools/switch2_pair_test.py.

// The bridge needs the kernel's Bluetooth management and raw HCI sockets and
// uinput, so everything below is Linux-only; elsewhere the binary only says so.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lookinglass-pad: the controller bridge needs Linux (kernel Bluetooth mgmt and HCI sockets)");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod bt;
#[cfg(target_os = "linux")]
mod kbm;
#[cfg(target_os = "linux")]
#[path = "../../response.rs"]
mod response;
#[cfg(target_os = "linux")]
#[path = "../../keymap.rs"]
mod keymap;
#[cfg(target_os = "linux")]
mod monitor;
#[cfg(target_os = "linux")]
mod pad;
#[cfg(target_os = "linux")]
mod proto;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod stats;

#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader, Write};
#[cfg(target_os = "linux")]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn on_signal(_: i32) {
    STOP.store(true, Ordering::SeqCst);
}

#[cfg(target_os = "linux")]
/// The console we paired with and the shared key, so it can reconnect without
/// pairing again (a real controller keeps this in its flash).
#[derive(Clone, Copy)]
pub struct Bond {
    pub console: [u8; 6],
    pub typ: u8,
    /// The console's identity address (goes in the reconnect advertisement).
    pub host: [u8; 6],
    pub ltk: [u8; 16],
}

#[cfg(target_os = "linux")]
pub struct Shared {
    pub mgmt: bt::Mgmt,
    pub raw: Option<bt::RawAcl>,
    pub link: Arc<Mutex<monitor::Link>>,
    pub pad: Arc<pad::Pad>,
    pub stats: Arc<stats::Stats>,
    pub local_le: [u8; 6],
    bond: Mutex<Option<Bond>>,
    state_dir: PathBuf,
    enabled: AtomicBool,
    connected: AtomicBool,
    /// An LTK was loaded into the kernel (replacing its LE key list); restart
    /// bluetooth.service when stopping so other devices get their keys back.
    ltk_loaded: AtomicBool,
    advertising: AtomicBool,
}

#[cfg(target_os = "linux")]
impl Shared {
    fn bond_path(&self) -> PathBuf {
        self.state_dir.join("bond.json")
    }

    fn load_bond(&self) {
        let b = std::fs::read_to_string(self.bond_path()).ok().and_then(|t| parse_bond(&t));
        *self.bond.lock().unwrap() = b;
        self.stats.set_console(b.map(|b| bt::fmt_addr(&b.console)));
    }

    pub fn save_bond(&self, b: Bond) {
        let j = serde_json::json!({
            "console": bt::fmt_addr(&b.console),
            "type": b.typ,
            "host": hexs(&b.host),
            "ltk": hexs(&b.ltk),
        });
        let _ = std::fs::create_dir_all(&self.state_dir);
        let path = self.bond_path();
        if let Err(e) = std::fs::write(&path, j.to_string()) {
            log::warn!("can't save {}: {e}", path.display());
        } else {
            set_mode(&path, 0o600);
        }
        *self.bond.lock().unwrap() = Some(b);
        self.stats.set_console(Some(bt::fmt_addr(&b.console)));
        self.ltk_loaded.store(true, Ordering::SeqCst);
        log::info!("bond saved to {}", path.display());
    }

    fn forget(&self) {
        let _ = std::fs::remove_file(self.bond_path());
        *self.bond.lock().unwrap() = None;
        self.stats.set_console(None);
    }

    /// Controllers the bridge can read (one for now), for the Controllers panel.
    fn devices_json(&self) -> serde_json::Value {
        let d = self.pad.dev.lock().unwrap().clone();
        serde_json::Value::Array(
            d.into_iter()
                .map(|d| {
                    let bat = d.battery();
                    serde_json::json!({
                        "id": if d.uniq.is_empty() { d.path.clone() } else { d.uniq.clone() },
                        "name": d.name,
                        "connection": d.connection,
                        "battery": bat.map(|b| b.0),
                        "charging": bat.is_some_and(|b| b.1),
                    })
                })
                .collect(),
        )
    }

    fn kbm_json(&self) -> serde_json::Value {
        let k = &self.pad.kbm;
        let (kb, mice) = k.counts();
        let enabled = k.cfg.lock().unwrap().enabled;
        serde_json::json!({
            "enabled": enabled,
            "captured": k.active(),
            "released": k.released.load(Ordering::SeqCst),
            "mouse": if k.mouse_is_gyro(self.pad.button_bits()) { "gyro" } else { "stick" },
            "focused": k.focused(),
            "held": k.held(),
            "rebind": true,
            "calibrate": true,
            "keyboards": kb,
            "mice": mice,
        })
    }

    /// The console's player number: show it on the controller's player LEDs.
    pub fn set_player(&self, p: Option<u8>) {
        self.stats.set_player(p);
        if let Some(d) = self.pad.dev.lock().unwrap().as_ref() {
            d.set_player_leds(p);
        }
    }

    fn bond(&self) -> Option<Bond> {
        *self.bond.lock().unwrap()
    }

    /// Advertise as a Pro Controller 2: for pairing (no bond), passively for
    /// reconnect, or with the "button pressed" flag that wakes the console.
    fn advertise(&self, wake: bool) {
        let mut m = proto::unhex("5305010003 7e05 6920 0001 00 000000000000 0f 00000000000000");
        if let Some(b) = self.bond() {
            m[0x0C..0x12].copy_from_slice(&b.host); // the console's identity marks a reconnect
            if wake {
                m[0x0B] = 0x81;
            }
        }
        let mut adv = vec![2, 0x01, 0x06, m.len() as u8 + 1, 0xFF];
        adv.extend_from_slice(&m);
        let mut scan = vec![proto::DEVICE_NAME.len() as u8 + 1, 0x09];
        scan.extend_from_slice(proto::DEVICE_NAME);
        match self.mgmt.add_advertising(&adv, &scan) {
            Ok(0) => self.advertising.store(true, Ordering::SeqCst),
            other => log::error!("Add Advertising failed: {other:?}"),
        }
    }

    fn stop_advertising(&self) {
        if self.advertising.swap(false, Ordering::SeqCst) {
            let _ = self.mgmt.remove_advertising();
        }
    }
}

#[cfg(target_os = "linux")]
fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(target_os = "linux")]
fn parse_bond(t: &str) -> Option<Bond> {
    let v: serde_json::Value = serde_json::from_str(t).ok()?;
    let console = bt::parse_addr(v["console"].as_str()?)?;
    let host: [u8; 6] = proto::unhex(v["host"].as_str()?).try_into().ok()?;
    let ltk: [u8; 16] = proto::unhex(v["ltk"].as_str()?).try_into().ok()?;
    Some(Bond { console, typ: v["type"].as_u64().unwrap_or(1) as u8, host, ltk })
}

#[cfg(target_os = "linux")]
fn set_mode(p: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}

#[cfg(target_os = "linux")]
enum Cmd {
    Enable,
    Disable,
    Pair,
    Forget,
    Wake,
}

#[cfg(target_os = "linux")]
fn socket_path() -> PathBuf {
    PathBuf::from(std::env::var("LOOKINGLASS_PAD_SOCKET").unwrap_or_else(|_| "/run/lookinglass/pad.sock".into()))
}

#[cfg(target_os = "linux")]
/// `lookinglass-pad ctl <enable|disable|pair|forget|wake|recenter|status>`
fn ctl(cmd: &str) -> anyhow::Result<()> {
    let mut s = UnixStream::connect(socket_path())?;
    let c = if cmd == "status" { "subscribe" } else { cmd };
    writeln!(s, "{}", serde_json::json!({ "cmd": c }))?;
    let mut lines = BufReader::new(s).lines();
    if cmd == "status" {
        for l in lines.by_ref() {
            let l = l?;
            if l.contains("\"stats\"") {
                println!("{l}");
                return Ok(());
            }
        }
    } else if let Some(l) = lines.next() {
        println!("{}", l?);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("ctl") {
        if let Err(e) = ctl(args.get(2).map_or("status", String::as_str)) {
            eprintln!("lookinglass-pad: {e} (is the service running?)");
            std::process::exit(1);
        }
        return;
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).format_timestamp_millis().init();
    if let Err(e) = run() {
        log::error!("{e:#}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
fn run() -> anyhow::Result<()> {
    if !proto::self_test() {
        anyhow::bail!("pairing crypto self-test failed");
    }
    let dev: u16 = std::env::var("LOOKINGLASS_PAD_HCI").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let state_dir = PathBuf::from(std::env::var("STATE_DIRECTORY").unwrap_or_else(|_| "/var/lib/lookinglass-pad".into()));
    let sock_path = socket_path();

    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }

    let mgmt = bt::Mgmt::open(dev)?;
    let info = mgmt.read_info()?;
    log::info!("adapter hci{dev} {} settings {:#x}", bt::fmt_addr(&info.addr), info.settings);
    if info.settings & (1 << 9) == 0 {
        anyhow::bail!("Bluetooth LE is not enabled on hci{dev}");
    }
    let stats = Arc::new(stats::Stats::default());
    stats.set_state("off");
    let link = Arc::new(Mutex::new(monitor::Link::default()));
    monitor::spawn(dev, link.clone(), stats.clone())?;
    let pad = pad::Pad::new();
    pad::spawn_watcher(pad.clone(), stats.clone());
    kbm::spawn(pad.clone());

    let sh = Arc::new(Shared {
        mgmt,
        raw: bt::RawAcl::open(dev).map_err(|e| log::warn!("raw HCI unavailable ({e}); reports go through L2CAP")).ok(),
        link,
        pad,
        stats,
        local_le: info.addr,
        bond: Mutex::new(None),
        state_dir: state_dir.clone(),
        enabled: AtomicBool::new(false),
        connected: AtomicBool::new(false),
        ltk_loaded: AtomicBool::new(false),
        advertising: AtomicBool::new(false),
    });
    sh.load_bond();
    if std::fs::read_to_string(state_dir.join("enabled")).is_ok_and(|v| v.trim() == "1") {
        sh.enabled.store(true, Ordering::SeqCst);
    }

    let (tx, rx) = mpsc::channel::<Cmd>();
    spawn_control(&sock_path, sh.clone(), tx.clone())?;
    spawn_wake_on_press(sh.clone());
    // Capture keyboard and mouse only while they can reach the console.
    {
        let sh = sh.clone();
        std::thread::spawn(move || loop {
            let k = &sh.pad.kbm;
            let on = k.cfg.lock().unwrap().enabled
                && sh.enabled.load(Ordering::SeqCst)
                && sh.connected.load(Ordering::SeqCst)
                && k.focused();

            k.eligible.store(on, Ordering::SeqCst);
            k.update_grab();
            std::thread::sleep(Duration::from_millis(100));
        });
    }

    manager(&sh, rx);

    // Shutting down.
    stop_bridge(&sh, None);
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

#[cfg(target_os = "linux")]
/// Runs the bridge while enabled: ATT listener, advertising, one console session.
fn manager(sh: &Arc<Shared>, rx: mpsc::Receiver<Cmd>) {
    let mut listener: Option<bt::AttListener> = None;
    let mut session: Option<Arc<session::Session>> = None;
    let mut session_thread: Option<std::thread::JoinHandle<()>> = None;
    let mut wake_until: Option<Instant> = None;
    let mut waking = false;
    while !STOP.load(Ordering::SeqCst) {
        while let Ok(c) = rx.try_recv() {
            match c {
                Cmd::Enable => set_enabled(sh, true),
                Cmd::Disable => set_enabled(sh, false),
                Cmd::Pair => {
                    stop_bridge(sh, session.take());
                    listener = None;
                    sh.forget();
                    set_enabled(sh, true);
                }
                Cmd::Forget => {
                    stop_bridge(sh, session.take());
                    listener = None;
                    sh.forget();
                }
                Cmd::Wake => wake_until = Some(Instant::now() + Duration::from_secs(10)),
            }
        }
        if !sh.enabled.load(Ordering::SeqCst) {
            if listener.is_some() || session.is_some() {
                stop_bridge(sh, session.take());
                listener = None;
            }
            sh.stats.set_state("off");
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        // Session ended?
        if session.as_ref().is_some_and(|s| !s.alive.load(Ordering::SeqCst)) {
            session = None;
            if let Some(t) = session_thread.take() {
                let _ = t.join();
            }
            sh.connected.store(false, Ordering::SeqCst);
            sh.stats.set_player(None);
            log::info!("disconnected; advertising passively (press a button to reconnect)");
        }
        if session.is_none() && std::mem::take(&mut sh.link.lock().unwrap().key_lost) {
            log::info!("reloading the console's key and listening again");
            listener = None;
        }
        if listener.is_none() {
            // Our ATT listener must be newer than bluetoothd's to get the console.
            if let Some(b) = sh.bond() {
                match sh.mgmt.load_ltk(b.console, b.typ, b.ltk) {
                    Ok(0) => sh.ltk_loaded.store(true, Ordering::SeqCst),
                    other => log::warn!("Load Long Term Keys: {other:?}"),
                }
            }
            match bt::AttListener::bind(sh.local_le) {
                Ok(l) => listener = Some(l),
                Err(e) => {
                    log::error!("can't listen for the console: {e}");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
            sh.advertise(false);
            waking = false; // a wake still wanted is sent again below
            log::info!(
                "{}",
                if sh.bond().is_some() {
                    "advertising as the paired Pro Controller (press a button to connect / wake the console)"
                } else {
                    "advertising for pairing: on the Switch 2 open Controllers > Pair New Controllers"
                }
            );
        }
        // Wake signal for a while after a button press / wake command.
        let want_wake = wake_until.is_some_and(|t| Instant::now() < t) && session.is_none();
        if want_wake != waking {
            waking = want_wake;
            if !want_wake {
                wake_until = None;
            }
            sh.advertise(want_wake);
        }
        sh.stats.set_state(if session.is_some() {
            if sh.connected.load(Ordering::SeqCst) { "connected" } else { "connecting" }
        } else if sh.bond().is_some() {
            "waiting"
        } else {
            "pairing"
        });
        if session.is_none() {
            match listener.as_ref().unwrap().accept(Duration::from_millis(200)) {
                Ok(Some((fd, peer, typ))) => {
                    log::info!("console connected: {}", bt::fmt_addr(&peer));
                    wake_until = None;
                    waking = false;
                    sh.connected.store(true, Ordering::SeqCst);
                    let s = session::Session::new(fd, (peer, typ), sh.clone());
                    let s2 = s.clone();
                    session_thread = std::thread::Builder::new().name("session".into()).spawn(move || s2.run()).ok();
                    session = Some(s);
                    sh.advertise(false);
                }
                Ok(None) => {}
                Err(e) => {
                    log::error!("accept: {e}");
                    listener = None;
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    if let Some(s) = session {
        s.close();
    }
    if let Some(t) = session_thread {
        let _ = t.join();
    }
}

#[cfg(target_os = "linux")]
fn set_enabled(sh: &Shared, on: bool) {
    sh.enabled.store(on, Ordering::SeqCst);
    let _ = std::fs::create_dir_all(&sh.state_dir);
    let _ = std::fs::write(sh.state_dir.join("enabled"), if on { "1" } else { "0" });
    log::info!("bridge {}", if on { "enabled" } else { "disabled" });
}

#[cfg(target_os = "linux")]
/// Stop advertising, drop the console link, and give bluetoothd its key list back.
fn stop_bridge(sh: &Shared, session: Option<Arc<session::Session>>) {
    if let Some(s) = session {
        s.close();
    }
    sh.stop_advertising();
    sh.connected.store(false, Ordering::SeqCst);
    sh.stats.set_streaming(false);
    sh.stats.set_player(None);
    if sh.ltk_loaded.swap(false, Ordering::SeqCst) {
        log::info!("restarting bluetooth.service to restore the kernel's LE key list");
        // --no-block: while systemd is stopping this service it won't stop
        // bluetooth.service (ordered after it) until we exit, so waiting here
        // would deadlock.
        let _ = std::process::Command::new("systemctl").args(["restart", "--no-block", "bluetooth.service"]).status();
        // Let bluetoothd finish starting (it opens its own ATT listener; ours
        // must come after it to receive the console).
        std::thread::sleep(Duration::from_secs(3));
    }
}

#[cfg(target_os = "linux")]
/// While disconnected (and paired), a button press sends the wake signal.
fn spawn_wake_on_press(sh: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut seen = *sh.pad.pressed.lock().unwrap();
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let now = *sh.pad.pressed.lock().unwrap();
            if now == seen {
                continue;
            }
            seen = now;
            if sh.enabled.load(Ordering::SeqCst) && !sh.connected.load(Ordering::SeqCst) && sh.bond().is_some() {
                log::info!("button pressed while disconnected: sending the wake/connect signal for 10 s");
                WAKE.store(true, Ordering::SeqCst);
            }
        }
    });
}

#[cfg(target_os = "linux")]
static WAKE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
fn spawn_control(path: &std::path::Path, sh: Arc<Shared>, tx: mpsc::Sender<Cmd>) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    set_mode(path, 0o660);
    if let Some(gid) = std::env::var("LOOKINGLASS_PAD_GROUP").ok().and_then(|g| group_id(&g)) {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        unsafe {
            libc::chown(c.as_ptr(), u32::MAX, gid);
        }
    }
    log::info!("control socket {}", path.display());
    // Wake requests from the button watcher go through the manager too.
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(50));
            if WAKE.swap(false, Ordering::SeqCst) {
                let _ = tx.send(Cmd::Wake);
            }
        });
    }
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (sh, tx) = (sh.clone(), tx.clone());
            std::thread::spawn(move || client(stream, sh, tx));
        }
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn group_id(g: &str) -> Option<u32> {
    if let Ok(n) = g.parse() {
        return Some(n);
    }
    let c = std::ffi::CString::new(g).ok()?;
    let p = unsafe { libc::getgrnam(c.as_ptr()) };
    (!p.is_null()).then(|| unsafe { (*p).gr_gid })
}

#[cfg(target_os = "linux")]
fn client(stream: UnixStream, sh: Arc<Shared>, tx: mpsc::Sender<Cmd>) {
    let Ok(w) = stream.try_clone() else { return };
    let w = Arc::new(Mutex::new(w));
    let reply = |w: &Mutex<UnixStream>, v: serde_json::Value| {
        let mut w = w.lock().unwrap();
        let _ = writeln!(w, "{v}");
    };
    let mut subscribed = false;
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            reply(&w, serde_json::json!({"type":"error","message":"bad json"}));
            continue;
        };
        let cmd = v["cmd"].as_str().unwrap_or("");
        let send = |c: Cmd| {
            let _ = tx.send(c);
        };
        match cmd {
            "subscribe" => {
                if !subscribed {
                    subscribed = true;
                    let (w, sh) = (w.clone(), sh.clone());
                    std::thread::spawn(move || loop {
                        let mut held = sh.pad.kbm.held();
                        let mut v: serde_json::Value = serde_json::from_str(&sh.stats.json(
                            sh.enabled.load(Ordering::SeqCst),
                            sh.bond().is_some(),
                            sh.devices_json(),
                        ))
                        .unwrap_or_default();
                        v["kbm"] = sh.kbm_json();
                        let line = v.to_string();
                        if writeln!(w.lock().unwrap(), "{line}").is_err() {
                            return;
                        }
                        // Until the next stats: held keys as soon as they change
                        // (only ever while captured, see Kbm::held).
                        let next = Instant::now() + Duration::from_millis(200);
                        let mut seen = 0;
                        loop {
                            let left = next.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            seen = sh.pad.wait_change(seen, left);
                            let now = sh.pad.kbm.held();
                            if now != held {
                                let line = serde_json::json!({"type": "held", "held": now});
                                if writeln!(w.lock().unwrap(), "{line}").is_err() {
                                    return;
                                }
                                held = now;
                            }
                            // Mouse movement wakes this too, up to 1000 times a second.
                            std::thread::sleep(Duration::from_millis(3));
                        }
                    });
                }
            }
            "enable" => send(Cmd::Enable),
            "disable" => send(Cmd::Disable),
            "pair" => send(Cmd::Pair),
            "forget" => send(Cmd::Forget),
            "wake" => send(Cmd::Wake),
            "recenter" => sh.pad.recenter(),
            "kbm" => {
                let mut c = sh.pad.kbm.cfg.lock().unwrap();
                if let Some(b) = v["enabled"].as_bool() {
                    c.enabled = b;
                }
                if let Some(m) = v["mouse"].as_str() {
                    c.mode = match m {
                        "stick" => kbm::MouseMode::Stick,
                        "gyro" => kbm::MouseMode::Gyro,
                        _ => kbm::MouseMode::Hybrid,
                    };
                }
                if let Some(b) = v["bindings"].as_str() {
                    c.bindings = kbm::bindings(&keymap::decode(b));
                }
                if let Some(b) = v["aim_button"].as_str().and_then(kbm::button) {
                    c.aim_button = b;
                }
                let f = |k: &str, lo: f64, hi: f64| v[k].as_f64().map(|x| x.clamp(lo, hi) as f32);
                if let Some(x) = f("stick_max_owed", 0.05, 3.0) {
                    c.stick_max_owed = x;
                }
                if let Some(x) = f("stick_catchup_ms", 1.0, 100.0) {
                    c.stick_catchup_ms = x;
                }
                if let Some(x) = f("stick_sens", 0.01, 5.0) {
                    c.stick_sens = x;
                }
                if let Some(x) = f("stick_deadzone", 0.0, 0.6) {
                    c.stick_deadzone = x;
                }
                if let Some(x) = f("stick_curve", 0.3, 3.0) {
                    c.stick_curve = x;
                }
                if let Some(t) = v["stick_response"].as_str() {
                    c.response = response::Response::decode(t);
                }
                if let Some(x) = f("gyro_sens", 0.001, 1.0) {
                    c.gyro_sens = x;
                }
                if let Some(b) = v["invert_y"].as_bool() {
                    c.invert_y = b;
                }
            }
            "focus" => sh.pad.kbm.set_focus(v["focused"].as_bool().unwrap_or(false)),
            "release" => {
                sh.pad.kbm.released.store(true, Ordering::SeqCst);
                sh.pad.kbm.update_grab();
            }
            "capture" => {
                sh.pad.kbm.released.store(false, Ordering::SeqCst);
                sh.pad.kbm.update_grab();
            }
            // Hold the right stick for a stick measurement; no x/y lets go.
            "stick" => {
                let ax = |k: &str| v[k].as_f64().filter(|x| x.is_finite()).map(|x| x.clamp(-1.0, 1.0) as f32);
                let d = Duration::from_millis(v["ms"].as_u64().unwrap_or(1000));
                sh.pad.kbm.set_hold(ax("x").zip(ax("y")).map(|s| (s, d)));
                sh.pad.kbm_input(false);
            }
            "identify" => {
                if let Some(d) = sh.pad.dev.lock().unwrap().as_ref() {
                    d.identify();
                }
            }
            "options" => {
                let d = pad::Options::default();
                sh.pad.set_options(pad::Options {
                    motion: v["motion"].as_bool().unwrap_or(d.motion),
                    gyro_gain: v["gyro_gain"].as_f64().map_or(d.gyro_gain, |g| g.clamp(0.1, 10.0) as f32),
                    invert_pitch: v["invert_pitch"].as_bool().unwrap_or(false),
                    invert_yaw: v["invert_yaw"].as_bool().unwrap_or(false),
                    swap_ab: v["swap_ab"].as_bool().unwrap_or(false),
                });
            }
            _ => {
                reply(&w, serde_json::json!({"type":"error","message": format!("unknown cmd {cmd:?}")}));
                continue;
            }
        }
        reply(&w, serde_json::json!({"type":"ok"}));
    }
}
