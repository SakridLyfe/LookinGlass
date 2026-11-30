//! HCI monitor: link events (connection, interval, encryption) and how long
//! each ACL packet waits in the adapter before it goes over the air.

use crate::bt::{self, fmt_addr};
use crate::stats::Stats;
use std::collections::{HashMap, VecDeque};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
pub struct Link {
    pub interval_ms: f32,
    /// Connection handle of the console's LE link.
    pub le_handle: Option<u16>,
    /// Send times of ACL packets not yet reported sent, per connection handle.
    tx: HashMap<u16, VecDeque<Instant>>,
    /// The kernel had no key for the console (bluetoothd restarted and loaded
    /// its own key list over ours): reload it and re-listen.
    pub key_lost: bool,
}

impl Link {
    /// Packets on the console link handed to the adapter but not yet sent.
    pub fn in_flight(&self) -> usize {
        self.le_handle.and_then(|h| self.tx.get(&h)).map_or(0, |q| q.len())
    }
}

fn disc_reason(r: u8) -> &'static str {
    match r {
        0x08 => "supervision timeout",
        0x13 => "remote user terminated",
        0x16 => "local host terminated",
        0x3B => "unacceptable connection parameters",
        0x3D => "MIC failure",
        0x3E => "failed to establish",
        0x22 => "LL response timeout",
        0x28 => "instant passed",
        0x1A => "unsupported remote feature",
        0x06 => "PIN or key missing",
        0x05 => "authentication failure",
        _ => "?",
    }
}

fn u16le(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}

pub fn spawn(dev: u16, link: Arc<Mutex<Link>>, stats: Arc<Stats>) -> std::io::Result<()> {
    let fd = bt::monitor_socket()?;
    std::thread::Builder::new().name("hci-monitor".into()).spawn(move || {
        let mut buf = vec![0u8; 4096];
        loop {
            let n = match bt::recv(fd.as_raw_fd(), &mut buf) {
                Ok(n) => n,
                Err(e) => {
                    log::error!("HCI monitor stopped: {e}");
                    return;
                }
            };
            if n < 6 || u16le(&buf, 2) != dev {
                continue;
            }
            let op = u16le(&buf, 0);
            let p = &buf[6..n];
            match op {
                3 if !p.is_empty() => event(p, &link, &stats),
                // HCI command 0x201B: LE Long Term Key Request Negative Reply.
                2 if p.len() >= 2 && u16le(p, 0) == 0x201B => {
                    log::warn!("link: the kernel had no key for the console's encryption request");
                    link.lock().unwrap().key_lost = true;
                }
                4 if p.len() >= 2 => {
                    let h = u16le(p, 0) & 0x0FFF;
                    link.lock().unwrap().tx.entry(h).or_default().push_back(Instant::now());
                }
                _ => {}
            }
        }
    })?;
    Ok(())
}

fn event(p: &[u8], link: &Mutex<Link>, stats: &Stats) {
    let ev = p[0];
    match ev {
        // Number of Completed Packets: these left the adapter.
        0x13 if p.len() >= 3 => {
            let now = Instant::now();
            let mut l = link.lock().unwrap();
            let le = l.le_handle;
            for i in 0..p[2] as usize {
                let o = 3 + 4 * i;
                if o + 4 > p.len() {
                    break;
                }
                let h = u16le(p, o) & 0x0FFF;
                let cnt = u16le(p, o + 2);
                if let Some(q) = l.tx.get_mut(&h) {
                    for _ in 0..cnt {
                        if let Some(t) = q.pop_front() {
                            if Some(h) == le {
                                stats.adapter_delay(now.duration_since(t).as_secs_f32() * 1000.0);
                            }
                        }
                    }
                }
            }
        }
        0x05 if p.len() >= 6 => {
            let h = u16le(p, 3);
            let reason = p[5];
            let mut l = link.lock().unwrap();
            l.tx.remove(&h);
            if l.le_handle == Some(h) {
                l.le_handle = None;
            }
            log::info!("link: disconnected handle {h:#x}, reason {reason:#04x} ({})", disc_reason(reason));
        }
        0x08 if p.len() >= 6 => {
            log::info!("link: encryption change handle {:#x} status {:#04x} enabled {}", u16le(p, 3), p[2], p[5]);
        }
        0x3E if p.len() >= 3 => {
            let sub = p[2];
            let q = &p[3..];
            match sub {
                0x01 | 0x0A if q.len() >= 17 => {
                    let st = q[0];
                    let h = u16le(q, 1);
                    let mut paddr = [0u8; 6];
                    paddr.copy_from_slice(&q[5..11]);
                    let off = if sub == 0x01 { 11 } else { 23 };
                    if q.len() < off + 6 {
                        return;
                    }
                    let itv = u16le(q, off) as f32 * 1.25;
                    if st == 0 {
                        let mut l = link.lock().unwrap();
                        l.interval_ms = itv;
                        l.le_handle = Some(h);
                        stats.set_link_ms(itv);
                    }
                    log::info!(
                        "link: connection complete status {st:#04x} role {} peer {} interval {itv:.2} ms",
                        if q[3] == 1 { "peripheral" } else { "central" },
                        fmt_addr(&paddr)
                    );
                }
                0x03 if q.len() >= 9 => {
                    let st = q[0];
                    let itv = u16le(q, 3) as f32 * 1.25;
                    if st == 0 {
                        link.lock().unwrap().interval_ms = itv;
                        stats.set_link_ms(itv);
                    }
                    log::info!("link: connection update status {st:#04x} interval {itv:.2} ms");
                }
                0x05 => log::info!("link: LTK request"),
                0x0C if q.len() >= 5 => log::info!("link: PHY update status {:#04x} tx {} rx {}", q[0], q[3], q[4]),
                0x07 if q.len() >= 10 => log::info!("link: data length tx {} rx {}", u16le(q, 2), u16le(q, 6)),
                _ => {}
            }
        }
        _ => {}
    }
}
