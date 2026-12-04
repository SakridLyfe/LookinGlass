//! Platform-neutral capture interface.
//!
//! A backend runs on its own thread and publishes the newest frame into a
//! [`Mailbox`]. The renderer takes it, uploads it and drops it, which hands
//! the buffer back to the backend. Older frames that were never taken are
//! dropped (counted as `superseded`), so the renderer never works through a
//! backlog: presentation always uses the freshest frame.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
pub mod v4l2;
#[cfg(windows)]
pub mod mf;

/// Device opened when neither `--device` nor the Devices menu names one:
/// a V4L2 node on Linux, a friendly-name substring on Windows.
#[cfg(not(windows))]
pub const DEFAULT_DEVICE: &str = "/dev/video0";
#[cfg(windows)]
pub const DEFAULT_DEVICE: &str = "4K60 Pro";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Packed 24-bit B,G,R (V4L2 `BGR3`).
    Bgr24,
    /// Packed 4:2:2 Y0 U Y1 V (V4L2 `YUYV`, Media Foundation `YUY2`).
    Yuyv,
}

impl PixelFormat {
    pub fn name(self) -> &'static str {
        match self {
            PixelFormat::Bgr24 => "BGR3",
            PixelFormat::Yuyv => "YUYV",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YuvMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameFormat {
    pub width: u32,
    pub height: u32,
    /// Bytes per row in the delivered buffer.
    pub stride: u32,
    pub pixel: PixelFormat,
    pub matrix: YuvMatrix,
    pub full_range: bool,
    /// HDR10 signal: PQ transfer, BT.2020 primaries (the driver passes it
    /// through when neither of its tonemappers is on).
    pub hdr: bool,
    /// Nominal source rate in millihertz if the backend knows it (0 = unknown).
    pub rate_mhz: u32,
}

impl std::fmt::Display for FrameFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} {} stride {}",
            self.width,
            self.height,
            self.pixel.name(),
            self.stride
        )?;
        if self.hdr {
            write!(f, " HDR10")?;
        }
        if self.rate_mhz > 0 {
            write!(f, " @ {:.3} Hz", self.rate_mhz as f64 / 1000.0)?;
        }
        if self.pixel == PixelFormat::Yuyv {
            write!(
                f,
                " {:?} {}",
                self.matrix,
                if self.full_range { "full" } else { "limited" }
            )?;
        }
        Ok(())
    }
}

/// Backing storage for one delivered frame. Dropping it returns the buffer
/// to the capture backend.
pub trait FrameData: Send {
    fn bytes(&self) -> &[u8];
}

pub struct Frame {
    pub format: FrameFormat,
    /// Driver/hardware sequence number.
    pub sequence: u32,
    /// Capture timestamp from the driver, in the [`crate::clock`] timebase (ns).
    pub t_capture: u64,
    /// When userspace dequeued the frame (ns, same timebase).
    pub t_dequeue: u64,
    /// Increments every time the backend renegotiates the stream.
    pub generation: u64,
    pub data: Box<dyn FrameData>,
}

#[derive(Default)]
pub struct CaptureCounters {
    pub dequeued: AtomicU64,
    /// Frames replaced in the mailbox before the renderer took them.
    pub superseded: AtomicU64,
    /// Sequence-number gaps (frames the driver never gave this client).
    pub seq_gaps: AtomicU64,
    pub renegotiations: AtomicU64,
    pub source_change_events: AtomicU64,
}

/// Single-slot "latest frame wins" handoff between capture and render.
pub struct Mailbox {
    slot: Mutex<Option<Frame>>,
    notify: Box<dyn Fn() + Send + Sync>,
    pub counters: CaptureCounters,
    pub stop: AtomicBool,
    pub force_renegotiate: AtomicBool,
    /// Pixel format to switch the device to at the next (re)start; None =
    /// keep whatever is negotiated. Only possible while no other client is
    /// streaming a different format (the driver refuses otherwise).
    pub want_pixel: Mutex<Option<PixelFormat>>,
    /// Why the last requested format switch failed, for the UI.
    pub format_note: Mutex<Option<String>>,
}

impl Mailbox {
    pub fn new(notify: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Mailbox {
            slot: Mutex::new(None),
            notify,
            counters: CaptureCounters::default(),
            stop: AtomicBool::new(false),
            force_renegotiate: AtomicBool::new(false),
            want_pixel: Mutex::new(None),
            format_note: Mutex::new(None),
        })
    }

    /// Called by the backend. Replaces (and thereby releases) any frame the
    /// renderer has not taken yet, then wakes the renderer.
    pub fn publish(&self, frame: Frame) {
        let old = self.slot.lock().unwrap().replace(frame);
        if old.is_some() {
            self.counters.superseded.fetch_add(1, Ordering::Relaxed);
        }
        drop(old); // returns the old buffer outside the lock
        (self.notify)();
    }

    pub fn take(&self) -> Option<Frame> {
        self.slot.lock().unwrap().take()
    }

    /// Drop any pending frame (used by backends before tearing down buffers).
    pub fn clear(&self) {
        let old = self.slot.lock().unwrap().take();
        drop(old);
    }

    /// Ask the backend to restart the stream in `pf`.
    pub fn request_pixel_format(&self, pf: PixelFormat) {
        *self.want_pixel.lock().unwrap() = Some(pf);
        *self.format_note.lock().unwrap() = None;
        self.force_renegotiate.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// A capture device. `run` blocks on the calling (capture) thread until
/// `mailbox.stop` is set.
pub trait CaptureSource: Send {
    fn describe(&self) -> String;
    /// Format the device will deliver when streaming starts.
    fn current_format(&self) -> FrameFormat;
    /// Card name as reported by the driver (used to find its audio input).
    fn card_name(&self) -> String {
        String::new()
    }
    fn run(self: Box<Self>, mailbox: Arc<Mailbox>) -> anyhow::Result<()>;
}

/// Capture devices on this machine: (device id/path, display name).
pub fn list_devices() -> Vec<(String, String)> {
    #[cfg(target_os = "linux")]
    {
        v4l2::list_devices()
    }
    #[cfg(windows)]
    {
        mf::list_devices()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Vec::new()
    }
}

/// Open the platform's default capture backend.
pub fn open(device: &str) -> anyhow::Result<Box<dyn CaptureSource>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(v4l2::V4l2Source::open(device)?))
    }
    #[cfg(windows)]
    {
        Ok(Box::new(mf::MfSource::open(device)?))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = device;
        anyhow::bail!("no capture backend for this platform")
    }
}
