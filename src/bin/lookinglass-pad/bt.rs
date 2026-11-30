//! Linux Bluetooth sockets: the kernel management interface (advertising,
//! long-term keys), a raw HCI socket (whole ACL packets), the HCI monitor
//! channel, and an LE L2CAP socket on the ATT channel.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const AF_BLUETOOTH: i32 = 31;
const BTPROTO_L2CAP: i32 = 0;
const BTPROTO_HCI: i32 = 1;
const HCI_CHANNEL_RAW: u16 = 0;
const HCI_CHANNEL_MONITOR: u16 = 2;
const HCI_CHANNEL_CONTROL: u16 = 3;
const HCI_DEV_NONE: u16 = 0xFFFF;
pub const BDADDR_LE_PUBLIC: u8 = 1;

pub const ADV_INSTANCE: u8 = 3;

#[repr(C)]
struct SockaddrHci {
    family: u16,
    dev: u16,
    channel: u16,
}

#[repr(C)]
#[derive(Default)]
struct SockaddrL2 {
    family: u16,
    psm: u16,
    bdaddr: [u8; 6],
    cid: u16,
    bdaddr_type: u8,
}

fn cvt(r: i32) -> io::Result<i32> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn hci_socket(dev: u16, channel: u16) -> io::Result<OwnedFd> {
    unsafe {
        let fd = cvt(libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI))?;
        let fd = OwnedFd::from_raw_fd(fd);
        let a = SockaddrHci { family: AF_BLUETOOTH as u16, dev, channel };
        cvt(libc::bind(
            fd.as_raw_fd(),
            &a as *const _ as *const libc::sockaddr,
            std::mem::size_of::<SockaddrHci>() as u32,
        ))?;
        Ok(fd)
    }
}

pub fn send(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
    let r = unsafe { libc::send(fd, buf.as_ptr() as *const _, buf.len(), libc::MSG_NOSIGNAL) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
}

pub fn recv(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    let r = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut _, buf.len(), 0) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
}

fn set_timeout(fd: RawFd, d: Duration) {
    let tv = libc::timeval { tv_sec: d.as_secs() as _, tv_usec: d.subsec_micros() as _ };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &tv as *const _ as *const _,
            std::mem::size_of::<libc::timeval>() as u32,
        );
    }
}

/// Kernel Bluetooth management interface (HCI_CHANNEL_CONTROL).
pub struct Mgmt {
    fd: OwnedFd,
    dev: u16,
    lock: Mutex<()>,
}

pub struct Info {
    /// Adapter address, little-endian.
    pub addr: [u8; 6],
    pub settings: u32,
}

impl Mgmt {
    pub fn open(dev: u16) -> io::Result<Self> {
        Ok(Self { fd: hci_socket(HCI_DEV_NONE, HCI_CHANNEL_CONTROL)?, dev, lock: Mutex::new(()) })
    }

    /// Send a command and wait for its Command Complete / Status.
    /// Returns (status, return parameters).
    pub fn cmd(&self, opcode: u16, params: &[u8]) -> io::Result<(u8, Vec<u8>)> {
        let _g = self.lock.lock().unwrap();
        let mut p = Vec::with_capacity(6 + params.len());
        p.extend_from_slice(&opcode.to_le_bytes());
        p.extend_from_slice(&self.dev.to_le_bytes());
        p.extend_from_slice(&(params.len() as u16).to_le_bytes());
        p.extend_from_slice(params);
        send(self.fd.as_raw_fd(), &p)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut buf = [0u8; 1024];
        while Instant::now() < deadline {
            set_timeout(self.fd.as_raw_fd(), deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(10)));
            let n = match recv(self.fd.as_raw_fd(), &mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => return Err(e),
            };
            if n < 9 {
                continue;
            }
            let ev = u16::from_le_bytes([buf[0], buf[1]]);
            let op = u16::from_le_bytes([buf[6], buf[7]]);
            if (ev == 1 || ev == 2) && op == opcode {
                return Ok((buf[8], buf[9..n].to_vec()));
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("mgmt command {opcode:#06x} timed out")))
    }

    pub fn read_info(&self) -> io::Result<Info> {
        let (st, r) = self.cmd(0x0004, &[])?;
        if st != 0 || r.len() < 17 {
            return Err(io::Error::other(format!("Read Controller Info failed: status {st}")));
        }
        let mut addr = [0u8; 6];
        addr.copy_from_slice(&r[0..6]);
        Ok(Info { addr, settings: u32::from_le_bytes([r[13], r[14], r[15], r[16]]) })
    }

    pub fn add_advertising(&self, adv: &[u8], scan_rsp: &[u8]) -> io::Result<u8> {
        let mut p = vec![ADV_INSTANCE];
        p.extend_from_slice(&1u32.to_le_bytes()); // connectable
        p.extend_from_slice(&0u16.to_le_bytes()); // duration
        p.extend_from_slice(&0u16.to_le_bytes()); // timeout
        p.push(adv.len() as u8);
        p.push(scan_rsp.len() as u8);
        p.extend_from_slice(adv);
        p.extend_from_slice(scan_rsp);
        Ok(self.cmd(0x003E, &p)?.0)
    }

    pub fn remove_advertising(&self) -> io::Result<u8> {
        Ok(self.cmd(0x003F, &[ADV_INSTANCE])?.0)
    }

    /// Load Long Term Keys: replaces the kernel's LE key list with this one key
    /// (used when we are the peripheral). bluetooth.service is restarted when
    /// the bridge stops, which reloads every other device's keys.
    pub fn load_ltk(&self, peer_le: [u8; 6], peer_type: u8, ltk: [u8; 16]) -> io::Result<u8> {
        let mut p = 1u16.to_le_bytes().to_vec();
        p.extend_from_slice(&peer_le);
        p.extend_from_slice(&[peer_type, 0x01, 0x00, 16]);
        p.extend_from_slice(&0u16.to_le_bytes()); // ediv
        p.extend_from_slice(&0u64.to_le_bytes()); // rand
        p.extend_from_slice(&ltk);
        Ok(self.cmd(0x0013, &p)?.0)
    }
}

/// HCI monitor channel (every command, event and ACL packet of every adapter).
pub fn monitor_socket() -> io::Result<OwnedFd> {
    hci_socket(HCI_DEV_NONE, HCI_CHANNEL_MONITOR)
}

/// Raw HCI socket: hands whole ACL packets to the adapter. The kernel would
/// split a 70-byte ATT notification into the 27-byte LE buffers the adapter
/// advertises, and the console takes one packet per connection event.
pub struct RawAcl {
    fd: OwnedFd,
}

impl RawAcl {
    pub fn open(dev: u16) -> io::Result<Self> {
        Ok(Self { fd: hci_socket(dev, HCI_CHANNEL_RAW)? })
    }

    pub fn notify(&self, conn: u16, att_handle: u16, value: &[u8]) -> io::Result<()> {
        let att_len = 3 + value.len();
        let l2_len = 4 + att_len;
        let mut p = Vec::with_capacity(5 + l2_len);
        p.push(0x02);
        p.extend_from_slice(&(conn & 0x0FFF).to_le_bytes());
        p.extend_from_slice(&(l2_len as u16).to_le_bytes());
        p.extend_from_slice(&(att_len as u16).to_le_bytes());
        p.extend_from_slice(&4u16.to_le_bytes());
        p.push(0x1B);
        p.extend_from_slice(&att_handle.to_le_bytes());
        p.extend_from_slice(value);
        send(self.fd.as_raw_fd(), &p).map(|_| ())
    }
}

/// A listening LE L2CAP socket on the ATT channel (CID 4). The newest ATT
/// listener wins incoming connections, so this must be (re)created after
/// bluetoothd starts.
pub struct AttListener {
    fd: OwnedFd,
}

impl AttListener {
    pub fn bind(local_le: [u8; 6]) -> io::Result<Self> {
        unsafe {
            let fd = cvt(libc::socket(AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_L2CAP))?;
            let fd = OwnedFd::from_raw_fd(fd);
            let a = SockaddrL2 {
                family: AF_BLUETOOTH as u16,
                psm: 0,
                bdaddr: local_le,
                cid: 4u16.to_le(),
                bdaddr_type: BDADDR_LE_PUBLIC,
            };
            cvt(libc::bind(
                fd.as_raw_fd(),
                &a as *const _ as *const libc::sockaddr,
                std::mem::size_of::<SockaddrL2>() as u32,
            ))?;
            cvt(libc::listen(fd.as_raw_fd(), 1))?;
            Ok(Self { fd })
        }
    }

    /// Wait up to `timeout` for a connection: (socket, peer address LE, peer type).
    pub fn accept(&self, timeout: Duration) -> io::Result<Option<(OwnedFd, [u8; 6], u8)>> {
        let mut pfd = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis() as i32) };
        if r < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(None) } else { Err(e) };
        }
        if r == 0 {
            return Ok(None);
        }
        let mut a = SockaddrL2::default();
        let mut len = std::mem::size_of::<SockaddrL2>() as u32;
        let fd = unsafe {
            cvt(libc::accept4(
                self.fd.as_raw_fd(),
                &mut a as *mut _ as *mut libc::sockaddr,
                &mut len,
                libc::SOCK_CLOEXEC,
            ))?
        };
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // Small send buffer: a full one means stale reports waiting in line.
        let sz: i32 = 4096;
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &sz as *const _ as *const _,
                4,
            );
        }
        let t = if a.bdaddr_type == 0 { BDADDR_LE_PUBLIC } else { a.bdaddr_type };
        Ok(Some((fd, a.bdaddr, t)))
    }
}

/// "AA:BB:..." from a little-endian address.
pub fn fmt_addr(le: &[u8; 6]) -> String {
    le.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

pub fn parse_addr(s: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = s.split(':').filter_map(|p| u8::from_str_radix(p, 16).ok()).collect();
    if v.len() != 6 {
        return None;
    }
    let mut a = [0u8; 6];
    for (i, b) in v.iter().rev().enumerate() {
        a[i] = *b;
    }
    Some(a)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}
