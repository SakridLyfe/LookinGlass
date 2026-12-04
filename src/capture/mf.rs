//! Media Foundation capture backend (Windows). Mirrors the V4L2 backend:
//!
//! - Video capture devices come from `MFEnumDeviceSources`. `--device`
//!   matches a symbolic link exactly or part of the friendly name
//!   (case-insensitive); the list is logged when nothing matches.
//! - An `IMFSourceReader` with `MF_LOW_LATENCY` and
//!   `MF_READWRITE_DISABLE_CONVERTERS` delivers the device's current native
//!   type unchanged, the Windows equivalent of "no S_FMT". Every native type
//!   the driver offers is logged once.
//! - A dedicated thread reads with synchronous `ReadSample`. Sample times are
//!   QPC-based 100 ns units, so they line up with `clock::now_ns`.
//! - `MF_SOURCE_READERF_*MEDIATYPECHANGED` play the role of
//!   `V4L2_EVENT_SOURCE_CHANGE`: re-read the type, bump `generation`.
//! - A blocked `ReadSample` can't watch flags, so a small watcher thread
//!   shuts the media source down to wake it: on stop, on a requested
//!   renegotiation, and after 3 s without samples (the Linux watchdog).
//! - Each frame keeps its `IMFMediaBuffer` locked (`IMF2DBuffer2::Lock2DSize`
//!   for the real pitch) until the renderer drops it.
//!
//! All MF objects live in the process MTA (kept alive by
//! `CoIncrementMTAUsage`), and are created on threads of our own, never on
//! the UI thread, which winit makes single-threaded (OLE).

use super::{CaptureSource, Frame, FrameData, FrameFormat, Mailbox, PixelFormat, YuvMatrix};
use crate::clock::now_ns;
use anyhow::{Context, Result, anyhow, bail};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoIncrementMTAUsage, CoTaskMemFree};
use windows::core::{GUID, Interface, PWSTR};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

/// Process-wide MTA and MF start, once, never undone.
fn init() -> Result<()> {
    static INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| unsafe {
        CoIncrementMTAUsage().map_err(|e| format!("CoIncrementMTAUsage: {e}"))?;
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| format!("MFStartup: {e}"))
    })
    .clone()
    .map_err(|e| anyhow!(e))
}

/// Run `f` on a fresh (MTA) thread, so MF objects are never created in the
/// caller's apartment.
fn on_mta_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::Builder::new()
        .name("mf-open".into())
        .spawn(move || {
            init()?;
            f()
        })?
        .join()
        .map_err(|_| anyhow!("Media Foundation thread panicked"))?
}

/// MF/COM objects are free-threaded, and we only touch them from MTA threads
/// (plus the final unlock/release when the renderer drops a frame).
struct Mta<T>(T);
unsafe impl<T> Send for Mta<T> {}

unsafe fn attr_string(a: &IMFAttributes, key: &GUID) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    if unsafe { a.GetAllocatedString(key, &mut p, &mut len) }.is_err() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

struct Device {
    name: String,
    link: String,
    activate: IMFActivate,
}

fn enum_devices() -> Result<Vec<Device>> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.context("MFCreateAttributes")?;
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFEnumDeviceSources(&attrs, &mut pp, &mut n).context("MFEnumDeviceSources")?;
        let mut out = Vec::new();
        if !pp.is_null() {
            for slot in std::slice::from_raw_parts_mut(pp, n as usize) {
                if let Some(activate) = slot.take() {
                    out.push(Device {
                        name: attr_string(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
                        link: attr_string(&activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK),
                        activate,
                    });
                }
            }
            CoTaskMemFree(Some(pp as *const _));
        }
        Ok(out)
    }
}

/// Capture devices: (symbolic link, friendly name).
pub fn list_devices() -> Vec<(String, String)> {
    on_mta_thread(|| Ok(enum_devices()?.into_iter().map(|d| (d.link, d.name)).collect())).unwrap_or_else(|e| {
        log::warn!("listing capture devices: {e:#}");
        Vec::new()
    })
}

fn find_device(want: &str) -> Result<Device> {
    let devs = enum_devices()?;
    let lw = want.to_lowercase();
    let pos = devs
        .iter()
        .position(|d| d.link.eq_ignore_ascii_case(want))
        .or_else(|| devs.iter().position(|d| d.name.to_lowercase().contains(&lw)));
    match pos {
        Some(i) => Ok(devs.into_iter().nth(i).unwrap()),
        None => {
            let names: Vec<_> = devs.iter().map(|d| format!("{:?}", d.name)).collect();
            bail!(
                "no capture device matching {want:?} (have: {})",
                if names.is_empty() { "none".into() } else { names.join(", ") }
            )
        }
    }
}

/// Readable name of a video subtype GUID.
fn subtype_name(g: &GUID) -> String {
    for (k, n) in [
        (MFVideoFormat_YUY2, "YUY2"),
        (MFVideoFormat_NV12, "NV12"),
        (MFVideoFormat_RGB24, "RGB24"),
        (MFVideoFormat_RGB32, "RGB32"),
        (MFVideoFormat_ARGB32, "ARGB32"),
        (MFVideoFormat_P010, "P010"),
    ] {
        if *g == k {
            return n.into();
        }
    }
    let b = g.data1.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        String::from_utf8_lossy(&b).trim().to_string()
    } else {
        format!("{g:?}")
    }
}

/// One media type, for logs: "1920x1080 YUY2 @ 59.940".
fn type_summary(mt: &IMFMediaType) -> String {
    unsafe {
        let sub = mt.GetGUID(&MF_MT_SUBTYPE).map(|g| subtype_name(&g)).unwrap_or_else(|_| "?".into());
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let (num, den) = (rate >> 32, rate & 0xffff_ffff);
        let hz = if den > 0 { format!(" @ {:.3}", num as f64 / den as f64) } else { String::new() };
        format!("{}x{} {sub}{hz}", size >> 32, size & 0xffff_ffff)
    }
}

fn pixel_of(sub: &GUID) -> Option<PixelFormat> {
    match *sub {
        s if s == MFVideoFormat_YUY2 => Some(PixelFormat::Yuyv),
        s if s == MFVideoFormat_RGB24 => Some(PixelFormat::Bgr24),
        _ => None,
    }
}

fn subtype_of(pf: PixelFormat) -> GUID {
    match pf {
        PixelFormat::Yuyv => MFVideoFormat_YUY2,
        PixelFormat::Bgr24 => MFVideoFormat_RGB24,
    }
}

fn read_format(mt: &IMFMediaType) -> Result<FrameFormat> {
    unsafe {
        let sub = mt.GetGUID(&MF_MT_SUBTYPE).context("MF_MT_SUBTYPE")?;
        let pixel = pixel_of(&sub)
            .ok_or_else(|| anyhow!("unsupported pixel format {} (need YUY2 or RGB24)", subtype_name(&sub)))?;
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).context("MF_MT_FRAME_SIZE")?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let (num, den) = (rate >> 32, rate & 0xffff_ffff);
        let rate_mhz = if den > 0 { (num * 1000 / den) as u32 } else { 0 };
        let bpp = if pixel == PixelFormat::Bgr24 { 3 } else { 2 };
        // Negative default stride = bottom-up rows; frames are flipped on
        // delivery, so the format always describes top-down rows.
        let stride = mt
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| (s as i32).unsigned_abs())
            .ok()
            .filter(|s| *s >= width * bpp)
            .unwrap_or(width * bpp);
        // MFVideoTransferMatrix: 1 = BT.709, 2 = BT.601, 4/5 = BT.2020.
        // Unknown: MF's own rule, SD is 601 and HD is 709.
        let matrix = match mt.GetUINT32(&MF_MT_YUV_MATRIX) {
            Ok(1) => YuvMatrix::Bt709,
            Ok(2) => YuvMatrix::Bt601,
            Ok(4) | Ok(5) => YuvMatrix::Bt2020,
            _ if height >= 720 => YuvMatrix::Bt709,
            _ => YuvMatrix::Bt601,
        };
        // MFNominalRange: 1 = 0..255, 2 = 16..235.
        let full_range = match mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) {
            Ok(1) => true,
            Ok(2) => false,
            _ => pixel == PixelFormat::Bgr24,
        };
        // MFVideoTransFunc_2084 = 15 (PQ).
        let hdr = matches!(mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION), Ok(15));
        Ok(FrameFormat { width, height, stride, pixel, matrix, full_range, hdr, rate_mhz })
    }
}

/// An open device: media source plus a reader on it.
struct Reader {
    source: IMFMediaSource,
    reader: IMFSourceReader,
    format: FrameFormat,
}

impl Reader {
    fn open(dev: &Device, want: Option<PixelFormat>, note: &Mutex<Option<String>>, log_types: bool) -> Result<Self> {
        unsafe {
            let source: IMFMediaSource = dev.activate.ActivateObject().context("activating the capture device")?;
            let r = (|| -> Result<Self> {
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 2)?;
                let attrs = attrs.context("MFCreateAttributes")?;
                attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
                attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
                let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs).context("source reader")?;
                let _ = reader.SetStreamSelection(ALL_STREAMS, false);
                reader.SetStreamSelection(STREAM, true)?;

                let mut natives = Vec::new();
                for i in 0.. {
                    match reader.GetNativeMediaType(STREAM, i) {
                        Ok(t) => natives.push(t),
                        Err(_) => break,
                    }
                }
                let current = reader.GetCurrentMediaType(STREAM).context("current media type")?;
                if log_types {
                    log::info!("{}: {} native type(s), current {}", dev.name, natives.len(), type_summary(&current));
                    // Drivers list each size/format at dozens of rates: one line per
                    // size and format, with its distinct rates, fastest first.
                    let mut groups: Vec<(String, Vec<u64>)> = Vec::new();
                    for t in &natives {
                        let sub = t.GetGUID(&MF_MT_SUBTYPE).map(|g| subtype_name(&g)).unwrap_or_else(|_| "?".into());
                        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                        let key = format!("{}x{} {sub}", size >> 32, size & 0xffff_ffff);
                        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                        let (num, den) = (rate >> 32, (rate & 0xffff_ffff).max(1));
                        let mhz = num * 1000 / den;
                        match groups.iter_mut().find(|(k, _)| *k == key) {
                            Some((_, r)) => r.push(mhz),
                            None => groups.push((key, vec![mhz])),
                        }
                    }
                    for (key, mut rates) in groups {
                        rates.sort_unstable_by(|a, b| b.cmp(a));
                        rates.dedup();
                        let shown: Vec<_> = rates.iter().take(4).map(|r| format!("{:.3}", *r as f64 / 1000.0)).collect();
                        let more = if rates.len() > 4 { format!(" (+{} slower)", rates.len() - 4) } else { String::new() };
                        log::info!("  native {key} @ {}{more}", shown.join(", "));
                    }
                }

                // Only on request (Video menu / --pixel-format), like S_FMT on Linux:
                // pick a native type with that subtype at the current size.
                let mut current = current;
                if let Some(pf) = want {
                    let want_sub = subtype_of(pf);
                    if current.GetGUID(&MF_MT_SUBTYPE).ok() != Some(want_sub) {
                        let size = current.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                        let rate = current.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                        let pick = natives
                            .iter()
                            .filter(|t| {
                                t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(want_sub)
                                    && t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0) == size
                            })
                            .max_by_key(|t| t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0) == rate);
                        let result = match pick {
                            Some(t) => reader.SetCurrentMediaType(STREAM, None, t).map_err(|e| e.to_string()),
                            None => Err(format!("the driver offers no {} type at this size", pf.name())),
                        };
                        match result {
                            Ok(()) => {
                                current = reader.GetCurrentMediaType(STREAM)?;
                                log::info!("card format switched to {}", type_summary(&current));
                            }
                            Err(e) => {
                                let n = format!("can't switch to {}: {e}", pf.name());
                                log::warn!("{n}");
                                *note.lock().unwrap() = Some(n);
                            }
                        }
                    }
                }
                let format = read_format(&current)?;
                Ok(Reader { source: source.clone(), reader, format })
            })();
            if r.is_err() {
                let _ = source.Shutdown();
            }
            r
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // Releases the device for other apps (capture is exclusive on Windows).
        let _ = unsafe { self.source.Shutdown() };
    }
}

pub struct MfSource {
    name: String,
    link: String,
    format: FrameFormat,
    reader: Option<Mta<Reader>>,
}

impl MfSource {
    pub fn open(device: &str) -> Result<Self> {
        let want = device.to_string();
        on_mta_thread(move || {
            let dev = find_device(&want)?;
            let reader = Reader::open(&dev, None, &Mutex::new(None), true)
                .with_context(|| format!("opening {:?}", dev.name))?;
            Ok(MfSource { name: dev.name, link: dev.link, format: reader.format, reader: Some(Mta(reader)) })
        })
    }
}

/// Locked sample buffer, or a copy when rows had to be flipped.
enum Data {
    Locked2D { buf: IMF2DBuffer2, ptr: *const u8, len: usize, _sample: IMFSample },
    Locked { buf: IMFMediaBuffer, ptr: *const u8, len: usize, _sample: IMFSample },
    Owned(Vec<u8>),
}

struct MfFrameData(Data);
unsafe impl Send for MfFrameData {}

impl FrameData for MfFrameData {
    fn bytes(&self) -> &[u8] {
        match &self.0 {
            Data::Locked2D { ptr, len, .. } | Data::Locked { ptr, len, .. } => unsafe {
                std::slice::from_raw_parts(*ptr, *len)
            },
            Data::Owned(v) => v,
        }
    }
}

impl Drop for MfFrameData {
    fn drop(&mut self) {
        unsafe {
            match &self.0 {
                Data::Locked2D { buf, .. } => {
                    let _ = buf.Unlock2D();
                }
                Data::Locked { buf, .. } => {
                    let _ = buf.Unlock();
                }
                Data::Owned(_) => {}
            }
        }
    }
}

/// Copy `height` rows of `row` bytes, where row 0 (top) starts at `top` and
/// the next row is `pitch` bytes away (negative for bottom-up buffers).
unsafe fn copy_rows(top: *const u8, pitch: isize, row: usize, height: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(row * height);
    for y in 0..height {
        let p = unsafe { top.offset(y as isize * pitch) };
        v.extend_from_slice(unsafe { std::slice::from_raw_parts(p, row) });
    }
    v
}

/// Lock the sample's buffer so the frame can be read in place; returns the
/// frame format with the real stride.
unsafe fn frame_data(sample: &IMFSample, fmt: FrameFormat) -> Result<(MfFrameData, FrameFormat)> {
    unsafe {
        let buf = if sample.GetBufferCount()? == 1 {
            sample.GetBufferByIndex(0)?
        } else {
            sample.ConvertToContiguousBuffer()?
        };
        let bpp = if fmt.pixel == PixelFormat::Bgr24 { 3 } else { 2 };
        let row = (fmt.width * bpp) as usize;
        let h = fmt.height as usize;

        if let Ok(b2) = buf.cast::<IMF2DBuffer2>() {
            let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len)?;
            let stride = pitch.unsigned_abs() as usize;
            if pitch < 0 || stride < row {
                let v = copy_rows(scan0, pitch as isize, row, h);
                let _ = b2.Unlock2D();
                return Ok((MfFrameData(Data::Owned(v)), FrameFormat { stride: row as u32, ..fmt }));
            }
            let avail = len as usize - (scan0 as usize - start as usize);
            let need = (stride * h).min(avail);
            let fmt = FrameFormat { stride: stride as u32, ..fmt };
            return Ok((
                MfFrameData(Data::Locked2D { buf: b2, ptr: scan0, len: need, _sample: sample.clone() }),
                fmt,
            ));
        }

        // Plain buffer: rows at the type's default stride; RGB is bottom-up
        // unless the stride says otherwise.
        let mut p = std::ptr::null_mut();
        let mut cur = 0u32;
        buf.Lock(&mut p, None, Some(&mut cur))?;
        let stride = fmt.stride as usize;
        if fmt.pixel == PixelFormat::Bgr24 && BOTTOM_UP_RGB.load(Ordering::Relaxed) {
            let top = p.add(stride * (h - 1));
            let v = copy_rows(top, -(stride as isize), row, h);
            let _ = buf.Unlock();
            return Ok((MfFrameData(Data::Owned(v)), FrameFormat { stride: row as u32, ..fmt }));
        }
        let need = (stride * h).min(cur as usize);
        Ok((MfFrameData(Data::Locked { buf, ptr: p, len: need, _sample: sample.clone() }), fmt))
    }
}

/// Whether plain (non-2D) RGB24 buffers are bottom-up: set from the type's
/// default stride when a stream starts.
static BOTTOM_UP_RGB: AtomicBool = AtomicBool::new(true);

fn note_stride_direction(reader: &IMFSourceReader) {
    let neg = unsafe { reader.GetCurrentMediaType(STREAM).and_then(|t| t.GetUINT32(&MF_MT_DEFAULT_STRIDE)) }
        .map(|s| (s as i32) < 0)
        .unwrap_or(true);
    BOTTOM_UP_RGB.store(neg, Ordering::Relaxed);
}

impl CaptureSource for MfSource {
    fn describe(&self) -> String {
        format!("{} (Media Foundation)", self.name)
    }

    fn current_format(&self) -> FrameFormat {
        self.format
    }

    fn card_name(&self) -> String {
        self.name.clone()
    }

    fn run(mut self: Box<Self>, mailbox: Arc<Mailbox>) -> Result<()> {
        init()?;
        let mut reader = self.reader.take().map(|r| r.0);
        // A format requested before the start (--pixel-format, saved choice)
        // is applied by reopening, as start_stream does on Linux.
        let want = *mailbox.want_pixel.lock().unwrap();
        if want.is_some_and(|pf| reader.as_ref().is_some_and(|r| r.format.pixel != pf)) {
            reader = None;
        }

        // Shared with the watcher: the source to shut down to wake ReadSample.
        let current: Arc<Mutex<Option<Mta<IMFMediaSource>>>> = Arc::new(Mutex::new(None));
        // Restart requested (renegotiate, watchdog); the loop handles it after
        // its next ReadSample returns.
        let restart = Arc::new(AtomicBool::new(false));
        // ReadSample returns so far: tells the watcher the loop is not blocked.
        let reads = Arc::new(AtomicU64::new(0));
        let last_frame = Arc::new(AtomicU64::new(now_ns()));
        let done = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (current, restart, reads, last_frame, done, mailbox) =
                (current.clone(), restart.clone(), reads.clone(), last_frame.clone(), done.clone(), mailbox.clone());
            std::thread::Builder::new().name("mf-watch".into()).spawn(move || {
                let mut last_kick = now_ns();
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    let now = now_ns();
                    let why = if mailbox.stopping() {
                        Some("stop")
                    } else if mailbox.force_renegotiate.swap(false, Ordering::Relaxed) {
                        Some("renegotiate")
                    } else if now.saturating_sub(last_frame.load(Ordering::Relaxed)) > 3_000_000_000
                        && now - last_kick > 3_000_000_000
                    {
                        Some("watchdog")
                    } else {
                        None
                    };
                    let Some(why) = why else { continue };
                    if why == "watchdog" {
                        log::info!("watchdog: no frames for 3 s, restarting stream");
                    }
                    last_kick = now;
                    restart.store(true, Ordering::Relaxed);
                    // While frames flow the loop sees the flag within a frame.
                    // Shutting the source down under a running ReadSample is
                    // the last resort, for when it is blocked (no signal).
                    if why != "watchdog" {
                        let seen = reads.load(Ordering::Relaxed);
                        let mut moved = false;
                        for _ in 0..25 {
                            std::thread::sleep(Duration::from_millis(10));
                            if done.load(Ordering::Relaxed) || reads.load(Ordering::Relaxed) != seen {
                                moved = true;
                                break;
                            }
                        }
                        if moved {
                            if why == "stop" {
                                break;
                            }
                            continue;
                        }
                    }
                    log::debug!("watcher: {why}, ReadSample blocked: shutting the source down");
                    if let Some(s) = current.lock().unwrap().as_ref() {
                        let r = unsafe { s.0.Shutdown() };
                        log::debug!("watcher: Shutdown -> {r:?}");
                    }
                    if why == "stop" {
                        break;
                    }
                }
            })?
        };

        let mut generation = 1u64;
        let mut started_ns = now_ns();
        let mut seq = 0u32;
        let mut last_ts: Option<u64> = None;
        let mut warned_clock = false;
        if let Some(r) = &reader {
            log::info!("streaming {} (generation {generation})", r.format);
        }
        let result = (|| -> Result<()> {
            while !mailbox.stopping() {
                // (Re)open when needed.
                let r = match &reader {
                    Some(r) => r,
                    None => {
                        mailbox.clear();
                        let want = *mailbox.want_pixel.lock().unwrap();
                        match find_device(&self.link).and_then(|d| Reader::open(&d, want, &mailbox.format_note, false)) {
                            Ok(r) => {
                                log::info!("streaming {} (generation {generation})", r.format);
                                self.format = r.format;
                                started_ns = now_ns();
                                last_frame.store(started_ns, Ordering::Relaxed);
                                reader.insert(r)
                            }
                            Err(e) => {
                                log::warn!("restart failed: {e:#}; retrying in 1 s");
                                for _ in 0..20 {
                                    if mailbox.stopping() {
                                        return Ok(());
                                    }
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                                continue;
                            }
                        }
                    }
                };
                *current.lock().unwrap() = Some(Mta(r.source.clone()));
                note_stride_direction(&r.reader);

                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                let read = unsafe { r.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) };
                let t_dq = now_ns();
                let flags = flags as i32;
                reads.fetch_add(1, Ordering::Relaxed);
                if read.is_err() {
                    log::debug!("ReadSample -> {read:?}, flags {flags:#x}");
                }
                if mailbox.stopping() {
                    break;
                }

                let reneg = |why: &str, reader: &mut Option<Reader>, generation: &mut u64| {
                    if let Some(r) = reader.take() {
                        let ran = (now_ns() - started_ns) as f64 / 1e9;
                        log::info!("renegotiating ({why}) after {ran:.1} s of {}", r.format);
                    }
                    *current.lock().unwrap() = None;
                    *generation += 1;
                    mailbox.counters.renegotiations.fetch_add(1, Ordering::Relaxed);
                };

                if read.is_ok() && restart.swap(false, Ordering::Relaxed) {
                    reneg("requested", &mut reader, &mut generation);
                    seq = 0;
                    last_ts = None;
                    continue;
                }

                if read.is_err() || flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) != 0 {
                    let why = if restart.swap(false, Ordering::Relaxed) {
                        "restart".to_string()
                    } else {
                        match &read {
                            Err(e) => format!("ReadSample: {e}"),
                            Ok(()) => "end of stream".into(),
                        }
                    };
                    reneg(&why, &mut reader, &mut generation);
                    seq = 0;
                    last_ts = None;
                    continue;
                }

                if flags & (MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) != 0 {
                    mailbox.counters.source_change_events.fetch_add(1, Ordering::Relaxed);
                    match unsafe { r.reader.GetCurrentMediaType(STREAM) }.map_err(anyhow::Error::from).and_then(|t| read_format(&t)) {
                        Ok(f) => {
                            let ran = (t_dq - started_ns) as f64 / 1e9;
                            log::info!("source change after {ran:.1} s: {} -> {f}", self.format);
                            self.format = f;
                            started_ns = t_dq;
                            generation += 1;
                            mailbox.counters.renegotiations.fetch_add(1, Ordering::Relaxed);
                            reader.as_mut().unwrap().format = f;
                            note_stride_direction(&reader.as_ref().unwrap().reader);
                            mailbox.clear();
                            last_ts = None;
                        }
                        Err(e) => {
                            reneg(&format!("source change, {e:#}"), &mut reader, &mut generation);
                            continue;
                        }
                    }
                }

                let Some(sample) = sample else { continue }; // stream tick or type change only
                mailbox.counters.dequeued.fetch_add(1, Ordering::Relaxed);
                last_frame.store(t_dq, Ordering::Relaxed);
                seq = seq.wrapping_add(1);

                // Sample times are QPC in 100 ns units; if a driver rebases them,
                // fall back to the dequeue time.
                let t_cap = (ts.max(0) as u64).saturating_mul(100);
                let t_capture = if t_cap > 0 && t_cap <= t_dq + 1_000_000 && t_dq - t_cap.min(t_dq) < 1_000_000_000 {
                    t_cap
                } else {
                    if !warned_clock {
                        warned_clock = true;
                        log::warn!(
                            "sample times are not on the QPC clock (sample {:.3} s, now {:.3} s); using dequeue time",
                            t_cap as f64 / 1e9,
                            t_dq as f64 / 1e9
                        );
                    }
                    t_dq
                };

                // Missed frames, from timestamp gaps (MF has no sequence numbers).
                let fmt = reader.as_ref().unwrap().format;
                if let (Some(prev), true) = (last_ts, fmt.rate_mhz > 0) {
                    let period = 1e12 / fmt.rate_mhz as f64;
                    let gap = ((t_capture.saturating_sub(prev)) as f64 / period).round() as u64;
                    if gap > 1 {
                        mailbox.counters.seq_gaps.fetch_add(gap - 1, Ordering::Relaxed);
                        seq = seq.wrapping_add((gap - 1) as u32);
                    }
                }
                last_ts = Some(t_capture);

                match unsafe { frame_data(&sample, fmt) } {
                    Ok((data, format)) => mailbox.publish(Frame {
                        format,
                        sequence: seq,
                        t_capture,
                        t_dequeue: t_dq,
                        generation,
                        data: Box::new(data),
                    }),
                    Err(e) => log::warn!("locking sample: {e:#}"),
                }
            }
            Ok(())
        })();

        log::debug!("capture loop ended: {result:?}");
        done.store(true, Ordering::Relaxed);
        mailbox.clear();
        *current.lock().unwrap() = None;
        drop(reader);
        let _ = watcher.join();
        log::debug!("capture thread done");
        result
    }
}
