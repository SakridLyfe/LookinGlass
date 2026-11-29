//! Media Foundation capture backend (Windows). Stub for now.
//!
//! Plan (mirrors the V4L2 backend):
//! - Enumerate `MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP` devices and pick the
//!   Elgato one by friendly name or symbolic link (`device` argument).
//! - Create an `IMFSourceReader` with `MF_LOW_LATENCY = TRUE` and
//!   `MF_READWRITE_DISABLE_CONVERTERS = TRUE`, and use the native media type
//!   (YUY2 / NV12 / RGB24; no forced conversion, like "no S_FMT" on Linux).
//! - Read on a dedicated thread with synchronous `ReadSample`; the sample time
//!   is QPC-based (100 ns units), matching `clock::now_ns` on Windows.
//! - `MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED` / `CURRENTMEDIATYPECHANGED`
//!   play the role of `V4L2_EVENT_SOURCE_CHANGE`: re-read the type, bump
//!   `generation`, carry on.
//! - Lock the `IMFMediaBuffer` (or `IMF2DBuffer2::Lock2DSize` for the real
//!   pitch) inside a `FrameData` impl so dropping the frame unlocks/releases it.

use super::{CaptureSource, FrameFormat, Mailbox};
use std::sync::Arc;

pub struct MfSource;

impl MfSource {
    pub fn open(_device: &str) -> anyhow::Result<Self> {
        anyhow::bail!("Media Foundation capture backend is not implemented yet")
    }
}

impl CaptureSource for MfSource {
    fn describe(&self) -> String {
        "Media Foundation (stub)".into()
    }
    fn current_format(&self) -> FrameFormat {
        unreachable!()
    }
    fn run(self: Box<Self>, _mailbox: Arc<Mailbox>) -> anyhow::Result<()> {
        unreachable!()
    }
}
