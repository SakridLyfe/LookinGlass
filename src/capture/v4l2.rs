//! Passive V4L2 mmap streaming client.
//!
//! - Never calls S_FMT: it streams whatever format the device is already
//!   negotiated to (G_FMT), so it can run alongside OBS.
//! - Subscribes to `V4L2_EVENT_SOURCE_CHANGE` and renegotiates (STREAMOFF,
//!   unmap, REQBUFS 0, G_FMT, REQBUFS, mmap, STREAMON). The sc0710 driver locks
//!   each client to the frame size it had at STREAMON, so without this the
//!   stream would stay on the 1920x1080 "No Signal" splash forever.
//! - A watchdog compares QUERY_DV_TIMINGS against the streaming size, in case
//!   an event is missed.
//!
//! Struct layouts and ioctl numbers are for 64-bit Linux and were checked
//! against <linux/videodev2.h> (see README).

use super::{CaptureSource, Frame, FrameData, FrameFormat, Mailbox, PixelFormat, YuvMatrix};
use crate::clock::now_ns;
use anyhow::{Context, Result, bail};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const VIDIOC_QUERYCAP: u64 = 0x8068_5600;
const VIDIOC_G_FMT: u64 = 0xc0d0_5604;
const VIDIOC_S_FMT: u64 = 0xc0d0_5605;
const VIDIOC_REQBUFS: u64 = 0xc014_5608;
const VIDIOC_QUERYBUF: u64 = 0xc058_5609;
const VIDIOC_QBUF: u64 = 0xc058_560f;
const VIDIOC_DQBUF: u64 = 0xc058_5611;
const VIDIOC_STREAMON: u64 = 0x4004_5612;
const VIDIOC_STREAMOFF: u64 = 0x4004_5613;
const VIDIOC_DQEVENT: u64 = 0x8088_5659;
const VIDIOC_SUBSCRIBE_EVENT: u64 = 0x4020_565a;
const VIDIOC_QUERY_DV_TIMINGS: u64 = 0x8084_5663;

const BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const MEMORY_MMAP: u32 = 1;
const CAP_STREAMING: u32 = 0x0400_0000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const BUF_FLAG_ERROR: u32 = 0x40;
const EVENT_SOURCE_CHANGE: u32 = 5;

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
const PIX_BGR24: u32 = fourcc(b"BGR3");
const PIX_YUYV: u32 = fourcc(b"YUYV");

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct Format {
    type_: u32,
    _pad: u32,
    pix: PixFormat,
    _rest: [u8; 152],
}

#[repr(C)]
#[derive(Default)]
struct RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    _pad: u32,
    ts_sec: i64,
    ts_usec: i64,
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    m_offset: u32,
    _m_pad: u32,
    length: u32,
    reserved2: u32,
    request_fd: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Default)]
struct EventSubscription {
    type_: u32,
    id: u32,
    flags: u32,
    reserved: [u32; 5],
}

#[repr(C)]
struct Event {
    type_: u32,
    _pad: u32,
    u: [u8; 64],
    pending: u32,
    sequence: u32,
    ts_sec: i64,
    ts_nsec: i64,
    id: u32,
    reserved: [u32; 8],
    _pad2: u32,
}

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<Format>() == 208);
const _: () = assert!(std::mem::size_of::<Buffer>() == 88);
const _: () = assert!(std::mem::size_of::<Event>() == 136);
const _: () = assert!(std::mem::size_of::<RequestBuffers>() == 20);
const _: () = assert!(std::mem::size_of::<EventSubscription>() == 32);
const _: () = assert!(std::mem::size_of::<Capability>() == 104);

fn zeroed<T>() -> T {
    unsafe { std::mem::zeroed() }
}

fn xioctl<T>(fd: RawFd, req: u64, arg: &mut T) -> io::Result<()> {
    loop {
        let r = unsafe { libc::ioctl(fd, req as _, arg as *mut T) };
        if r != -1 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DvTimings {
    pub width: u32,
    pub height: u32,
    pub interlaced: bool,
    pub rate_mhz: u32,
}

/// QUERY_DV_TIMINGS: what the receiver currently detects on the wire.
/// Errors (ENOLINK/ENOLCK) mean no signal / not locked.
pub fn query_dv_timings(fd: RawFd) -> io::Result<DvTimings> {
    let mut raw = [0u8; 132];
    xioctl(fd, VIDIOC_QUERY_DV_TIMINGS, &mut raw)?;
    let u32_at = |o: usize| u32::from_ne_bytes(raw[o..o + 4].try_into().unwrap());
    let width = u32_at(4);
    let height = u32_at(8);
    let interlaced = u32_at(12) != 0;
    let pclk = u64::from_ne_bytes(raw[20..28].try_into().unwrap());
    let htot = width + u32_at(28) + u32_at(32) + u32_at(36);
    let vtot = height + u32_at(40) + u32_at(44) + u32_at(48);
    let rate_mhz = if htot > 0 && vtot > 0 {
        (pclk as f64 * 1000.0 / (htot as f64 * vtot as f64)).round() as u32
    } else {
        0
    };
    Ok(DvTimings { width, height, interlaced, rate_mhz })
}

struct Mappings {
    maps: Vec<(*mut libc::c_void, usize)>,
}
unsafe impl Send for Mappings {}
unsafe impl Sync for Mappings {}
impl Drop for Mappings {
    fn drop(&mut self) {
        for &(p, l) in &self.maps {
            unsafe { libc::munmap(p, l) };
        }
    }
}

/// Buffers handed back by the renderer, plus an eventfd to wake the capture
/// thread's poll().
struct Returns {
    list: Mutex<Vec<(u64, u32)>>,
    efd: OwnedFd,
}

impl Returns {
    fn give_back(&self, generation: u64, index: u32) {
        self.list.lock().unwrap().push((generation, index));
        let one: u64 = 1;
        unsafe { libc::write(self.efd.as_raw_fd(), &one as *const u64 as *const _, 8) };
    }
}

struct V4l2FrameData {
    maps: Arc<Mappings>,
    index: u32,
    len: usize,
    generation: u64,
    returns: Arc<Returns>,
}

impl FrameData for V4l2FrameData {
    fn bytes(&self) -> &[u8] {
        let (p, l) = self.maps.maps[self.index as usize];
        unsafe { std::slice::from_raw_parts(p as *const u8, self.len.min(l)) }
    }
}

impl Drop for V4l2FrameData {
    fn drop(&mut self) {
        self.returns.give_back(self.generation, self.index);
    }
}

/// Video capture devices: (path, card name), sorted by path.
pub fn list_devices() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/dev") else { return out };
    let mut paths: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path().to_string_lossy().into_owned())
        .filter(|p| p.strip_prefix("/dev/video").is_some_and(|n| n.parse::<u32>().is_ok()))
        .collect();
    paths.sort_by_key(|p| p.trim_start_matches("/dev/video").parse::<u32>().unwrap_or(0));
    for path in paths {
        let Ok(c) = std::ffi::CString::new(path.clone()) else { continue };
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut cap: Capability = zeroed();
        if xioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap).is_ok() {
            let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 { cap.device_caps } else { cap.capabilities };
            // single-planar video capture + streaming
            if caps & 0x1 != 0 && caps & CAP_STREAMING != 0 {
                out.push((path, cstr(&cap.card)));
            }
        }
    }
    out
}

pub struct V4l2Source {
    path: String,
    fd: OwnedFd,
    card: String,
    driver: String,
    format: FrameFormat,
    nbuf: u32,
}

struct Stream {
    maps: Arc<Mappings>,
    format: FrameFormat,
    generation: u64,
    started_ns: u64,
}

impl V4l2Source {
    pub fn open(path: &str) -> Result<Self> {
        let cpath = std::ffi::CString::new(path)?;
        let raw = unsafe {
            libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC)
        };
        if raw < 0 {
            return Err(io::Error::last_os_error()).with_context(|| format!("open {path}"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut cap: Capability = zeroed();
        xioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap).context("VIDIOC_QUERYCAP")?;
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if caps & CAP_STREAMING == 0 {
            bail!("{path} does not support streaming I/O");
        }
        let nbuf = std::env::var("LOOKINGLASS_BUFFERS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4u32)
            .clamp(3, 16);
        let mut s = V4l2Source {
            path: path.to_string(),
            card: cstr(&cap.card),
            driver: cstr(&cap.driver),
            format: FrameFormat {
                width: 0,
                height: 0,
                stride: 0,
                pixel: PixelFormat::Bgr24,
                matrix: YuvMatrix::Bt709,
                full_range: true,
                hdr: false,
                rate_mhz: 0,
            },
            fd,
            nbuf,
        };
        s.format = s.read_format()?;
        Ok(s)
    }

    fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// G_FMT (never S_FMT) + DV timings for the nominal rate.
    fn read_format(&self) -> Result<FrameFormat> {
        let mut f: Format = zeroed();
        f.type_ = BUF_TYPE_VIDEO_CAPTURE;
        xioctl(self.raw(), VIDIOC_G_FMT, &mut f).context("VIDIOC_G_FMT")?;
        let p = f.pix;
        let pixel = match p.pixelformat {
            PIX_BGR24 => PixelFormat::Bgr24,
            PIX_YUYV => PixelFormat::Yuyv,
            other => bail!(
                "unsupported pixel format {:?} (need BGR3 or YUYV)",
                String::from_utf8_lossy(&other.to_le_bytes())
            ),
        };
        // ycbcr_enc: 1 = 601, 2 = 709; default follows the colorspace
        // (3 = REC709, everything else we see here = 601 per V4L2 rules).
        let matrix = match (p.ycbcr_enc, p.colorspace) {
            (6, _) | (_, 10) => YuvMatrix::Bt2020,
            (2, _) => YuvMatrix::Bt709,
            (1, _) => YuvMatrix::Bt601,
            (_, 3) => YuvMatrix::Bt709,
            _ => YuvMatrix::Bt601,
        };
        // quantization: 1 = full, 2 = limited, 0 = default (limited for YUV).
        let full_range = match p.quantization {
            1 => true,
            2 => false,
            _ => pixel == PixelFormat::Bgr24,
        };
        let bpp = if pixel == PixelFormat::Bgr24 { 3 } else { 2 };
        let stride = if p.bytesperline >= p.width * bpp { p.bytesperline } else { p.width * bpp };
        let rate_mhz = match query_dv_timings(self.raw()) {
            Ok(t) if t.width == p.width && t.height == p.height => t.rate_mhz,
            _ => 0,
        };
        Ok(FrameFormat {
            width: p.width,
            height: p.height,
            stride,
            pixel,
            matrix,
            full_range,
            // V4L2_COLORSPACE_BT2020 = 10, V4L2_XFER_FUNC_SMPTE2084 = 7 (PQ)
            hdr: p.colorspace == 10 && p.xfer_func == 7,
            rate_mhz,
        })
    }

    /// S_FMT to `pf` (same size), only when explicitly requested. The sc0710
    /// driver returns EBUSY if another client streams a different format.
    fn switch_pixel_format(&self, pf: PixelFormat, mailbox: &Mailbox) {
        let mut f: Format = zeroed();
        f.type_ = BUF_TYPE_VIDEO_CAPTURE;
        if xioctl(self.raw(), VIDIOC_G_FMT, &mut f).is_err() {
            return;
        }
        let want = match pf {
            PixelFormat::Bgr24 => PIX_BGR24,
            PixelFormat::Yuyv => PIX_YUYV,
        };
        if f.pix.pixelformat == want {
            return;
        }
        f.pix.pixelformat = want;
        f.pix.bytesperline = 0;
        f.pix.sizeimage = 0;
        match xioctl(self.raw(), VIDIOC_S_FMT, &mut f) {
            Ok(()) if f.pix.pixelformat == want => log::info!("card format switched to {}", pf.name()),
            Ok(()) => {
                let note = format!("driver kept {:?} instead of {}", String::from_utf8_lossy(&f.pix.pixelformat.to_le_bytes()), pf.name());
                log::warn!("{note}");
                *mailbox.format_note.lock().unwrap() = Some(note);
            }
            Err(e) => {
                let note = if e.raw_os_error() == Some(libc::EBUSY) {
                    format!("can't switch to {}: another app (OBS?) is streaming the card in a different format", pf.name())
                } else {
                    format!("can't switch to {}: {e}", pf.name())
                };
                log::warn!("{note}");
                *mailbox.format_note.lock().unwrap() = Some(note);
            }
        }
    }

    fn start_stream(&self, generation: u64, mailbox: &Mailbox) -> Result<Stream> {
        if let Some(pf) = *mailbox.want_pixel.lock().unwrap() {
            self.switch_pixel_format(pf, mailbox);
        }
        let format = self.read_format()?;
        let mut rb = RequestBuffers {
            count: self.nbuf,
            type_: BUF_TYPE_VIDEO_CAPTURE,
            memory: MEMORY_MMAP,
            ..Default::default()
        };
        xioctl(self.raw(), VIDIOC_REQBUFS, &mut rb).context("VIDIOC_REQBUFS")?;
        if rb.count < 2 {
            bail!("driver granted only {} buffers", rb.count);
        }
        let mut maps = Vec::new();
        for i in 0..rb.count {
            let mut b = Buffer {
                index: i,
                type_: BUF_TYPE_VIDEO_CAPTURE,
                memory: MEMORY_MMAP,
                ..Default::default()
            };
            xioctl(self.raw(), VIDIOC_QUERYBUF, &mut b).context("VIDIOC_QUERYBUF")?;
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    b.length as usize,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    self.raw(),
                    b.m_offset as libc::off_t,
                )
            };
            if p == libc::MAP_FAILED {
                return Err(io::Error::last_os_error()).context("mmap");
            }
            maps.push((p, b.length as usize));
        }
        let maps = Arc::new(Mappings { maps });
        for i in 0..rb.count {
            self.qbuf(i)?;
        }
        let mut t = BUF_TYPE_VIDEO_CAPTURE;
        xioctl(self.raw(), VIDIOC_STREAMON, &mut t).context("VIDIOC_STREAMON")?;
        log::info!(
            "streaming {} ({} buffers of {} bytes, generation {})",
            format,
            rb.count,
            maps.maps[0].1,
            generation
        );
        Ok(Stream { maps, format, generation, started_ns: now_ns() })
    }

    fn qbuf(&self, index: u32) -> Result<()> {
        let mut b = Buffer {
            index,
            type_: BUF_TYPE_VIDEO_CAPTURE,
            memory: MEMORY_MMAP,
            ..Default::default()
        };
        xioctl(self.raw(), VIDIOC_QBUF, &mut b).with_context(|| format!("VIDIOC_QBUF {index}"))
    }

    /// STREAMOFF, wait for the renderer to drop every frame it holds (the
    /// mappings must go before REQBUFS 0), then free the buffers.
    fn stop_stream(&self, st: Stream, mailbox: &Mailbox, returns: &Returns) {
        let mut t = BUF_TYPE_VIDEO_CAPTURE;
        if let Err(e) = xioctl(self.raw(), VIDIOC_STREAMOFF, &mut t) {
            log::warn!("VIDIOC_STREAMOFF: {e}");
        }
        mailbox.clear();
        let deadline = now_ns() + 2_000_000_000;
        while Arc::strong_count(&st.maps) > 1 && now_ns() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        returns.list.lock().unwrap().clear();
        if Arc::strong_count(&st.maps) > 1 {
            log::error!("renderer still holds frames after 2 s; leaking old mappings");
            std::mem::forget(st.maps);
        } else {
            drop(st.maps);
        }
        let mut rb = RequestBuffers {
            count: 0,
            type_: BUF_TYPE_VIDEO_CAPTURE,
            memory: MEMORY_MMAP,
            ..Default::default()
        };
        if let Err(e) = xioctl(self.raw(), VIDIOC_REQBUFS, &mut rb) {
            log::warn!("VIDIOC_REQBUFS(0): {e}");
        }
    }

    fn subscribe_source_change(&self) -> Result<()> {
        let mut sub = EventSubscription { type_: EVENT_SOURCE_CHANGE, ..Default::default() };
        xioctl(self.raw(), VIDIOC_SUBSCRIBE_EVENT, &mut sub)
            .context("VIDIOC_SUBSCRIBE_EVENT(SOURCE_CHANGE)")
    }

    /// Drain pending V4L2 events; returns true if a source change was seen.
    fn drain_events(&self, mailbox: &Mailbox) -> bool {
        let mut changed = false;
        loop {
            let mut ev: Event = zeroed();
            if xioctl(self.raw(), VIDIOC_DQEVENT, &mut ev).is_err() {
                break;
            }
            if ev.type_ == EVENT_SOURCE_CHANGE {
                let changes = u32::from_ne_bytes(ev.u[0..4].try_into().unwrap());
                log::info!("V4L2_EVENT_SOURCE_CHANGE (changes=0x{changes:x})");
                mailbox.counters.source_change_events.fetch_add(1, Ordering::Relaxed);
                changed = true;
            }
            if ev.pending == 0 {
                break;
            }
        }
        changed
    }
}

impl CaptureSource for V4l2Source {
    fn describe(&self) -> String {
        format!("{} ({}, driver {})", self.path, self.card, self.driver)
    }

    fn current_format(&self) -> FrameFormat {
        self.format
    }

    fn card_name(&self) -> String {
        self.card.clone()
    }

    fn run(self: Box<Self>, mailbox: Arc<Mailbox>) -> Result<()> {
        let efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if efd < 0 {
            return Err(io::Error::last_os_error()).context("eventfd");
        }
        let returns = Arc::new(Returns {
            list: Mutex::new(Vec::new()),
            efd: unsafe { OwnedFd::from_raw_fd(efd) },
        });
        self.subscribe_source_change()?;

        let mut generation = 1u64;
        let mut stream = Some(self.start_stream(generation, &mailbox)?);
        let mut last_seq: Option<u32> = None;
        let mut last_frame_ns = now_ns();
        // Renegotiate at this time (debounces bursts of SOURCE_CHANGE events).
        let mut reneg_at: Option<u64> = None;
        let mut last_reneg_ns = now_ns();
        let mut last_dv_check = now_ns();
        let mut dv_mismatch = 0u32;

        while !mailbox.stopping() {
            let mut fds = [
                libc::pollfd { fd: self.raw(), events: libc::POLLIN | libc::POLLPRI, revents: 0 },
                libc::pollfd { fd: efd, events: libc::POLLIN, revents: 0 },
            ];
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 50) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(e).context("poll");
            }
            let now = now_ns();

            // 1. Buffers the renderer is done with go straight back to the driver.
            if fds[1].revents & libc::POLLIN != 0 {
                let mut v = 0u64;
                unsafe { libc::read(efd, &mut v as *mut u64 as *mut _, 8) };
            }
            let back: Vec<_> = std::mem::take(&mut *returns.list.lock().unwrap());
            if let Some(st) = &stream {
                for (g, idx) in back {
                    if g == st.generation {
                        if let Err(e) = self.qbuf(idx) {
                            log::warn!("{e:#}");
                        }
                    }
                }
            }

            // 2. Events.
            if fds[0].revents & libc::POLLPRI != 0 && self.drain_events(&mailbox) {
                reneg_at = Some(now + 30_000_000);
            }

            // 3. Frames: dequeue everything ready, keep only the newest.
            if fds[0].revents & libc::POLLIN != 0 {
                if let Some(st) = &stream {
                    let mut newest: Option<(Buffer, u64)> = None;
                    loop {
                        let mut b = Buffer {
                            type_: BUF_TYPE_VIDEO_CAPTURE,
                            memory: MEMORY_MMAP,
                            ..Default::default()
                        };
                        match xioctl(self.raw(), VIDIOC_DQBUF, &mut b) {
                            Ok(()) => {
                                let t = now_ns();
                                mailbox.counters.dequeued.fetch_add(1, Ordering::Relaxed);
                                if let Some((old, _)) = newest.replace((b, t)) {
                                    mailbox.counters.superseded.fetch_add(1, Ordering::Relaxed);
                                    let _ = self.qbuf(old.index);
                                }
                            }
                            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => break,
                            Err(e) => {
                                log::warn!("VIDIOC_DQBUF: {e}");
                                break;
                            }
                        }
                    }
                    if let Some((b, t_dq)) = newest {
                        if b.flags & BUF_FLAG_ERROR != 0 {
                            let _ = self.qbuf(b.index);
                        } else {
                            if let Some(prev) = last_seq {
                                if b.sequence > prev.wrapping_add(1) {
                                    mailbox.counters.seq_gaps.fetch_add(
                                        (b.sequence - prev - 1) as u64,
                                        Ordering::Relaxed,
                                    );
                                }
                            }
                            last_seq = Some(b.sequence);
                            last_frame_ns = t_dq;
                            let len = if b.bytesused > 0 {
                                b.bytesused as usize
                            } else {
                                (st.format.stride * st.format.height) as usize
                            };
                            mailbox.publish(Frame {
                                format: st.format,
                                sequence: b.sequence,
                                t_capture: b.ts_sec as u64 * 1_000_000_000
                                    + b.ts_usec as u64 * 1000,
                                t_dequeue: t_dq,
                                generation: st.generation,
                                data: Box::new(V4l2FrameData {
                                    maps: st.maps.clone(),
                                    index: b.index,
                                    len,
                                    generation: st.generation,
                                    returns: returns.clone(),
                                }),
                            });
                        }
                    }
                }
            }
            if fds[0].revents & libc::POLLERR != 0 {
                // vb2 reports POLLERR while no buffer is queued; don't spin.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }

            // 4. Watchdog: the wire says one size, we stream another.
            let now = now_ns();
            if now - last_dv_check > 500_000_000 {
                last_dv_check = now;
                if let (Some(st), Ok(dv)) = (&stream, query_dv_timings(self.raw())) {
                    if (dv.width, dv.height) != (st.format.width, st.format.height) {
                        dv_mismatch += 1;
                        if dv_mismatch >= 2 && reneg_at.is_none() {
                            log::info!(
                                "watchdog: signal is {}x{} but stream is {}x{}",
                                dv.width,
                                dv.height,
                                st.format.width,
                                st.format.height
                            );
                            reneg_at = Some(now);
                        }
                    } else {
                        dv_mismatch = 0;
                    }
                }
                // Frames stopped entirely for 3 s: restart (rate-limited).
                if now - last_frame_ns > 3_000_000_000
                    && now - last_reneg_ns > 3_000_000_000
                    && reneg_at.is_none()
                {
                    log::info!("watchdog: no frames for 3 s, restarting stream");
                    reneg_at = Some(now);
                }
            }
            if mailbox.force_renegotiate.swap(false, Ordering::Relaxed) {
                reneg_at = Some(now);
            }

            // 5. Renegotiate.
            if reneg_at.is_some_and(|t| now >= t) {
                reneg_at = None;
                dv_mismatch = 0;
                if let Some(st) = stream.take() {
                    let ran = (now - st.started_ns) as f64 / 1e9;
                    log::info!("renegotiating after {ran:.1} s of {}", st.format);
                    self.stop_stream(st, &mailbox, &returns);
                }
                generation += 1;
                last_seq = None;
                last_reneg_ns = now_ns();
                last_frame_ns = last_reneg_ns;
                mailbox.counters.renegotiations.fetch_add(1, Ordering::Relaxed);
                match self.start_stream(generation, &mailbox) {
                    Ok(st) => stream = Some(st),
                    Err(e) => {
                        log::warn!("restart failed: {e:#}; retrying in 1 s");
                        reneg_at = Some(now_ns() + 1_000_000_000);
                    }
                }
            }
        }

        if let Some(st) = stream.take() {
            self.stop_stream(st, &mailbox, &returns);
        }
        Ok(())
    }
}
