//! One console connection: our own ATT server (the real controller's handle
//! layout), the controller command protocol, pairing, and input streaming.

use crate::bt::{self, fmt_addr, hex};
use crate::pad::press_age_ms;
use crate::proto::*;
use crate::{Bond, Shared};
use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Session {
    fd: OwnedFd,
    peer: ([u8; 6], u8),
    sh: Arc<Shared>,
    db: Vec<Attr>,
    flash: Vec<(u32, Vec<u8>)>,
    mtu: AtomicU16,
    slock: Mutex<()>,
    cccd: Mutex<HashMap<u16, Vec<u8>>>,
    pair: Mutex<Pairing>,
    features: AtomicU8,
    mask: AtomicU8,
    pub alive: AtomicBool,
    streaming: AtomicBool,
}

#[derive(Default)]
struct Pairing {
    stage: u8,
    host: [u8; 6],
    ltk: [u8; 16],
}

impl Session {
    pub fn new(fd: OwnedFd, peer: ([u8; 6], u8), sh: Arc<Shared>) -> Arc<Self> {
        let flash = flash_blocks(&sh.local_le);
        Arc::new(Self {
            fd,
            peer,
            sh,
            db: build_db(),
            flash,
            mtu: AtomicU16::new(23),
            slock: Mutex::new(()),
            cccd: Mutex::new(HashMap::new()),
            pair: Mutex::new(Pairing::default()),
            features: AtomicU8::new(0),
            mask: AtomicU8::new(0),
            alive: AtomicBool::new(true),
            streaming: AtomicBool::new(false),
        })
    }

    /// Close the link from our side (bridge disabled).
    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        unsafe {
            libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR);
        }
    }

    fn send(&self, pdu: &[u8]) -> bool {
        let _g = self.slock.lock().unwrap();
        match bt::send(self.fd.as_raw_fd(), pdu) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted => false,
            Err(e) => {
                if self.alive.swap(false, Ordering::SeqCst) {
                    log::info!("send failed: {e}");
                }
                false
            }
        }
    }

    fn notify(&self, handle: u16, value: &[u8]) -> bool {
        let mut p = vec![0x1B];
        p.extend_from_slice(&handle.to_le_bytes());
        p.extend_from_slice(value);
        self.send(&p)
    }

    fn error(&self, req: u8, handle: u16, code: u8) {
        let mut p = vec![0x01, req];
        p.extend_from_slice(&handle.to_le_bytes());
        p.push(code);
        self.send(&p);
    }

    /// Serve ATT until the link drops. Spawns the input stream.
    pub fn run(self: &Arc<Self>) {
        let me = self.clone();
        let streamer = std::thread::Builder::new().name("stream".into()).spawn(move || me.stream()).ok();
        let mut buf = vec![0u8; 1024];
        while self.alive.load(Ordering::SeqCst) {
            match bt::recv(self.fd.as_raw_fd(), &mut buf) {
                Ok(0) => {
                    log::info!("connection closed");
                    break;
                }
                Ok(n) => self.att(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::info!("connection ended: {e}");
                    break;
                }
            }
        }
        self.alive.store(false, Ordering::SeqCst);
        self.sh.stats.set_streaming(false);
        if let Some(t) = streamer {
            let _ = t.join();
        }
    }

    fn attr(&self, h: u16) -> Option<&Attr> {
        self.db.iter().find(|a| a.h == h)
    }

    fn att(&self, p: &[u8]) {
        let op = p[0];
        if op != 0x52 && op != 0x1E {
            log::debug!("ATT <- {}", hex(&p[..p.len().min(12)]));
        }
        let rd16 = |o: usize| -> u16 { if p.len() >= o + 2 { u16::from_le_bytes([p[o], p[o + 1]]) } else { 0 } };
        let mtu = self.mtu.load(Ordering::Relaxed) as usize;
        match op {
            0x02 => {
                let client = rd16(1);
                self.mtu.store(client.min(512), Ordering::Relaxed);
                self.send(&[0x03, 0x00, 0x02]); // server MTU 512
                log::info!("ATT: MTU {client}");
            }
            0x10 => {
                // Read By Group Type (service discovery)
                let (start, end, typ) = (rd16(1), rd16(3), &p[5..]);
                let ents: Vec<&Attr> = self.db.iter().filter(|a| a.h >= start && a.h <= end && a.typ == typ && a.end.is_some()).collect();
                self.list_rsp(0x11, 0x10, start, &ents, |a| {
                    let mut e = a.h.to_le_bytes().to_vec();
                    e.extend_from_slice(&a.end.unwrap().to_le_bytes());
                    e.extend_from_slice(&a.value);
                    e
                });
            }
            0x08 => {
                // Read By Type
                let (start, end, typ) = (rd16(1), rd16(3), &p[5..]);
                let ents: Vec<&Attr> = self.db.iter().filter(|a| a.h >= start && a.h <= end && a.typ == typ).collect();
                self.list_rsp(0x09, 0x08, start, &ents, |a| {
                    let mut e = read_by_type_handle(a.h).to_le_bytes().to_vec();
                    e.extend_from_slice(&a.value[..a.value.len().min(mtu - 4)]);
                    e
                });
            }
            0x04 => {
                // Find Information
                let (start, end) = (rd16(1), rd16(3));
                let ents: Vec<&Attr> = self.db.iter().filter(|a| a.h >= start && a.h <= end).collect();
                if ents.is_empty() {
                    return self.error(0x04, start, 0x0A);
                }
                let fmt16 = ents[0].typ.len() == 2;
                let mut out = vec![0x05, if fmt16 { 1 } else { 2 }];
                for a in ents {
                    if (a.typ.len() == 2) != fmt16 || out.len() + 2 + a.typ.len() > mtu {
                        break;
                    }
                    out.extend_from_slice(&a.h.to_le_bytes());
                    out.extend_from_slice(&a.typ);
                }
                self.send(&out);
            }
            0x06 => {
                // Find By Type Value
                let (start, end, typ, val) = (rd16(1), rd16(3), rd16(5), &p[7..]);
                let t = u16_uuid(typ);
                let ents: Vec<&Attr> =
                    self.db.iter().filter(|a| a.h >= start && a.h <= end && a.typ == t && a.value == val && a.end.is_some()).collect();
                if ents.is_empty() {
                    return self.error(0x06, start, 0x0A);
                }
                let mut out = vec![0x07];
                for a in ents.iter().take((mtu - 1) / 4) {
                    out.extend_from_slice(&a.h.to_le_bytes());
                    out.extend_from_slice(&a.end.unwrap().to_le_bytes());
                }
                self.send(&out);
            }
            0x0A | 0x0C => {
                // Read / Read Blob
                let h = rd16(1);
                let off = if op == 0x0C { rd16(3) as usize } else { 0 };
                let Some(a) = self.attr(h) else { return self.error(op, h, 0x01) };
                let v: Vec<u8> = if h == INPUT_H {
                    self.sh.pad.report(0, self.features.load(Ordering::Relaxed)).to_vec()
                } else if a.typ == u16_uuid(0x2902) {
                    self.cccd.lock().unwrap().get(&h).cloned().unwrap_or_else(|| a.value.clone())
                } else {
                    a.value.clone()
                };
                let mut out = vec![op + 1];
                if off < v.len() {
                    out.extend_from_slice(&v[off..v.len().min(off + mtu - 1)]);
                }
                self.send(&out);
            }
            0x12 | 0x52 => {
                let h = rd16(1);
                if op == 0x12 {
                    self.send(&[0x13]);
                }
                self.write(h, &p[3.min(p.len())..]);
            }
            0x1E => {}
            _ if op & 0x40 != 0 => log::debug!("ATT: unhandled command {op:#04x}"),
            _ => {
                log::info!("ATT: unsupported request {op:#04x}");
                self.error(op, 0, 0x06);
            }
        }
    }

    fn list_rsp(&self, rsp_op: u8, req_op: u8, start: u16, ents: &[&Attr], enc: impl Fn(&Attr) -> Vec<u8>) {
        if ents.is_empty() {
            return self.error(req_op, start, 0x0A);
        }
        let mtu = self.mtu.load(Ordering::Relaxed) as usize;
        let first = enc(ents[0]);
        let mut out = vec![rsp_op, first.len() as u8];
        for a in ents {
            let e = enc(a);
            if e.len() != first.len() || out.len() + e.len() > mtu {
                break;
            }
            out.extend_from_slice(&e);
        }
        self.send(&out);
    }

    fn write(&self, h: u16, v: &[u8]) {
        if self.attr(h).is_some_and(|a| a.typ == u16_uuid(0x2902)) {
            self.cccd.lock().unwrap().insert(h, v.to_vec());
            let on = v.first().is_some_and(|b| *b != 0);
            if h == INPUT_H + 1 {
                self.streaming.store(on, Ordering::SeqCst);
                self.sh.stats.set_streaming(on);
                self.sh.stats.set_state(if on { "connected" } else { "connecting" });
                log::info!("console subscribed to input reports: streaming {}", if on { "on" } else { "off" });
            }
            return;
        }
        match h {
            CMD_H => self.command(false, v),
            VIBCMD_H => {
                if v.len() >= 33 + 8 {
                    self.command(true, &v[33..]);
                }
            }
            0x0012 => {} // rumble data
            _ => log::debug!("ATT: write {h:#06x} {}", hex(&v[..v.len().min(40)])),
        }
    }

    fn respond(&self, via_vib: bool, cmd: u8, transport: u8, sub: u8, payload: &[u8]) {
        let mut out = Vec::new();
        if via_vib {
            out.extend_from_slice(&[0u8; 14]);
        }
        out.extend_from_slice(&[cmd, 0x01, transport, sub, 0x10, 0x78, 0, 0]);
        out.extend_from_slice(payload);
        self.notify(if via_vib { RSP2_H } else { RSP1_H }, &out);
    }

    fn command(&self, via_vib: bool, d: &[u8]) {
        if d.len() < 8 {
            return;
        }
        let (cmd, transport, sub, pl) = (d[0], d[2], d[3], &d[8..]);
        log::debug!("CMD {cmd:#04x}/{sub:#04x} {}", hex(&pl[..pl.len().min(24)]));
        let r = |payload: &[u8]| self.respond(via_vib, cmd, transport, sub, payload);
        match cmd {
            0x15 => self.pairing(sub, pl, r),
            0x02 if pl.len() >= 8 => {
                // flash read
                let n = pl[0] as usize;
                let addr = u32::from_le_bytes([pl[4], pl[5], pl[6], pl[7]]);
                let mut out = vec![pl[0], 0, 0, 0];
                out.extend_from_slice(&pl[4..8]);
                out.extend(flash_read(&self.flash, addr, n));
                r(&out);
            }
            0x07 => r(&[0]),
            0x16 => r(&[0u8; 24]),
            0x11 => {
                if sub == 0x01 {
                    r(&[1, 0, 0, 0])
                } else {
                    r(&BLOB_11_03)
                }
            }
            0x18 => {
                if sub == 0x01 {
                    r(&unhex("000040f000006000"))
                } else {
                    r(&[])
                }
            }
            0x0C => {
                if let Some(&f) = pl.first() {
                    match sub {
                        0x02 => {
                            self.mask.store(f, Ordering::SeqCst);
                            self.features.store(f, Ordering::SeqCst);
                        }
                        0x04 => {
                            let m = self.mask.load(Ordering::SeqCst);
                            self.features.fetch_or(f & m, Ordering::SeqCst);
                        }
                        0x05 => {
                            self.features.fetch_and(!f, Ordering::SeqCst);
                        }
                        _ => {}
                    }
                }
                r(&[0; 4]);
            }
            0x10 => r(&unhex("020104020c00000000020300")),
            0x01 if sub == 0x0C => r(&unhex("6112500d")),
            0x09 => {
                // Player LEDs: the console tells the controller its player number.
                let pattern = match sub {
                    0x01..=0x04 => 1u8 << (sub - 1),
                    0x07 => pl.first().copied().unwrap_or(0),
                    _ => 0,
                };
                let player = match pattern {
                    0 => None,
                    p if p.count_ones() == 1 => Some(p.trailing_zeros() as u8 + 1),
                    p => Some(p.count_ones() as u8),
                };
                if player.is_some() {
                    log::info!("console set player {player:?}");
                }
                self.sh.set_player(player);
                r(&[]);
            }
            _ => r(&[]),
        }
    }

    fn pairing(&self, sub: u8, pl: &[u8], r: impl Fn(&[u8])) {
        let mut p = self.pair.lock().unwrap();
        match sub {
            0x01 if pl.len() >= 8 => {
                p.host.copy_from_slice(&pl[2..8]);
                p.stage = 1;
                log::info!("pair 1/4: console identity {}", fmt_addr(&p.host));
                let mut out = vec![0x01, 0x04, 0x01];
                out.extend_from_slice(&self.sh.local_le);
                r(&out);
            }
            0x04 if pl.len() >= 17 && p.stage >= 1 => {
                p.ltk = derive_ltk(&pl[1..17]);
                p.stage = 2;
                let mut out = vec![0x01];
                out.extend_from_slice(&B1);
                r(&out);
                match self.sh.mgmt.load_ltk(self.peer.0, self.peer.1, p.ltk) {
                    Ok(0) => log::info!("pair 2/4: key derived and loaded into the kernel"),
                    other => log::warn!("pair 2/4: Load Long Term Keys failed: {other:?}"),
                }
            }
            0x02 if pl.len() >= 17 && p.stage >= 2 => {
                p.stage = 3;
                let mut out = vec![0x01];
                out.extend_from_slice(&confirm(&p.ltk, &pl[1..17]));
                r(&out);
                log::info!("pair 3/4: challenge answered");
            }
            0x03 if p.stage >= 3 => {
                r(&[0x01]);
                log::info!("pair 4/4: paired with console {}", fmt_addr(&self.peer.0));
                self.sh.save_bond(Bond { console: self.peer.0, typ: self.peer.1, host: p.host, ltk: p.ltk });
            }
            _ => {
                log::info!("pair: unexpected sub {sub:#04x} at stage {}", p.stage);
                r(&[]);
            }
        }
    }

    /// Send the newest state, never a backlog: immediately on input change,
    /// otherwise once per connection interval, and only when the adapter holds
    /// no unsent report (it buffers ~8 and sends one per connection event, so
    /// anything queued there is stale by the time it goes out).
    fn stream(&self) {
        let mut counter: u8 = 0;
        let mut seen = 0u64;
        let mut pending = false;
        while self.alive.load(Ordering::SeqCst) {
            let itv = self.sh.link.lock().unwrap().interval_ms.max(5.0);
            if !pending {
                seen = self.sh.pad.wait_change(seen, Duration::from_secs_f32(itv / 1000.0));
            }
            if !self.streaming.load(Ordering::SeqCst) {
                pending = false;
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let (in_flight, handle) = {
                let l = self.sh.link.lock().unwrap();
                (l.in_flight(), l.le_handle)
            };
            if in_flight >= 1 {
                pending = true; // retry as soon as the adapter frees up
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            pending = false;
            let rpt = self.sh.pad.report(counter, self.features.load(Ordering::Relaxed));
            let ok = match (handle, &self.sh.raw) {
                (Some(h), Some(raw)) => raw.notify(h, INPUT_H, &rpt).is_ok(),
                _ => self.notify(INPUT_H, &rpt),
            };
            if ok {
                counter = counter.wrapping_add(1);
                self.sh.stats.report_sent();
                self.sh.pad.commit_motion();
                let press = self.sh.pad.state.lock().unwrap().sent_press;
                if let Some(ms) = press_age_ms(press) {
                    self.sh.stats.press_wait(ms);
                }
            }
        }
    }
}
