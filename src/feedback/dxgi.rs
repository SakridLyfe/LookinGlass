//! Presentation feedback from the DX12 swap chain's DXGI frame statistics.
//!
//! Right before each present we note the present number it will get
//! (`GetLastPresentCount() + 1`). `GetFrameStatistics` reports the last
//! present that reached the screen and the QPC time of the vblank it was
//! shown at; matching the numbers gives the same per-frame `Presented`
//! events as `wp_presentation` on Linux, in the same clock (QPC).
//!
//! The QPC time is when the vblank the present was shown at *started*. At a
//! fixed refresh the flip happens there, so it is the scanout time. Under
//! VRR (G-Sync/FreeSync) the panel sits in that vblank until a flip arrives,
//! so it can start before the present returned: then the frame went out as
//! soon as it arrived, and the time the present returned is reported instead
//! (a lower bound, flagged vsync-only, without hw_clock).
//!
//! Statistics only cover the newest displayed present, and are read once
//! per rendered frame. A present that was overtaken before we looked is
//! left without feedback rather than called discarded, since the two can't
//! be told apart here.

use super::Feedback;
use crate::clock::{now_ns, qpc_to_ns};
use anyhow::Result;
use std::collections::VecDeque;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_FRAME_STATISTICS_DISJOINT, DXGI_FRAME_STATISTICS, IDXGISwapChain3,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::core::{Interface, PCWSTR};

/// wp_presentation_feedback kind bits: shown at a vblank (1), timed by the
/// hardware/kernel clock (2). A VRR wait is timed by us, so it gets only 1.
const FLAGS: u32 = 1 | 2;
const FLAGS_VRR_WAIT: u32 = 1;

#[derive(Default)]
pub struct DxgiFeedback {
    sc: Option<IDXGISwapChain3>,
    /// (present number, frame tag, first poll after the present), oldest
    /// first. main polls right after each present, so the last field is
    /// within a few µs of "present done".
    pending: VecDeque<(u32, usize, Option<u64>)>,
    last_count: u32,
    refresh_ns: u32,
    refresh_from: &'static str,
    /// For measuring the refresh period: first (vblank count, QPC) seen.
    sync_anchor: Option<(u32, i64)>,
    shown: u64,
    overtaken: u64,
    disjoint: u64,
    /// Shown frames whose vblank began before the present (VRR waiting).
    vrr_waits: u64,
    warned: bool,
    /// Vblank count of the last shown present, and the sum of steps between
    /// shown presents: refreshes per frame, independent of our timestamps
    /// (4 at a fixed 240 Hz for a 60 Hz source, ~1-2 under VRR).
    last_vblank: Option<u32>,
    vblank_steps: (u64, u64),
}

impl DxgiFeedback {
    pub fn new(_window: &winit::window::Window) -> Result<Self> {
        Ok(Self::default())
    }

    pub fn describe(&self) -> String {
        "DXGI frame statistics (DX12 swap chain; under VRR, on screen = present returned, a lower bound)".into()
    }

    /// Follow the renderer's swap chain (None on a non-DX12 backend).
    pub fn attach(&mut self, r: &crate::render::Renderer) {
        let sc = r.dxgi_swap_chain();
        if self.sc.is_none() && sc.is_none() {
            if !self.warned {
                self.warned = true;
                log::warn!("presentation feedback needs the DX12 backend (WGPU_BACKEND=dx12)");
            }
            return;
        }
        if sc.as_ref().map(|s| s.as_raw()) == self.sc.as_ref().map(|s| s.as_raw()) {
            return;
        }
        self.pending.clear();
        self.last_count = 0;
        self.sync_anchor = None;
        self.last_vblank = None;
        if let Some(s) = &sc {
            self.refresh_ns = nominal_refresh_ns(s).unwrap_or(0);
            self.refresh_from = "display mode";
            log::info!("presentation feedback: DXGI frame statistics, output refresh {:.3} ms", self.refresh_ns as f64 / 1e6);
        } else {
            log::warn!("presentation feedback needs the DX12 backend (WGPU_BACKEND=dx12)");
        }
        self.sc = sc;
    }

    /// Note the frame `tag` for the present that follows.
    pub fn request(&mut self, tag: usize) {
        let Some(sc) = &self.sc else { return };
        if let Ok(n) = unsafe { sc.GetLastPresentCount() } {
            self.pending.push_back((n.wrapping_add(1), tag, None));
            while self.pending.len() > 64 {
                self.pending.pop_front();
            }
        }
    }

    pub fn flush(&self) {}

    pub fn poll(&mut self, out: &mut Vec<(usize, Feedback)>) {
        let Some(sc) = &self.sc else { return };
        let now = now_ns();
        for p in self.pending.iter_mut().filter(|p| p.2.is_none()) {
            p.2 = Some(now);
        }
        let mut st = DXGI_FRAME_STATISTICS::default();
        if let Err(e) = unsafe { sc.GetFrameStatistics(&mut st) } {
            // Disjoint: a mode change or the window moved between composed
            // and independent flip; the counters restart.
            if e.code() == DXGI_ERROR_FRAME_STATISTICS_DISJOINT {
                self.disjoint += 1;
                self.sync_anchor = None;
                self.last_vblank = None;
            }
            return;
        }
        if st.PresentCount == 0 || st.PresentCount == self.last_count || st.SyncQPCTime <= 0 {
            return;
        }
        self.last_count = st.PresentCount;
        self.measure_refresh(&st);
        if let Some(v) = self.last_vblank {
            let step = st.PresentRefreshCount.wrapping_sub(v) as u64;
            if (1..64).contains(&step) {
                self.vblank_steps.0 += step;
                self.vblank_steps.1 += 1;
            }
        }
        self.last_vblank = Some(st.PresentRefreshCount);

        // The sync sample may be a few vblanks after the one the present
        // was shown at.
        let behind = st.SyncRefreshCount.wrapping_sub(st.PresentRefreshCount) as u64;
        let t_vblank = qpc_to_ns(st.SyncQPCTime).saturating_sub(if behind < 8 { behind * self.refresh_ns as u64 } else { 0 });
        if t_vblank > now_ns() + 100_000_000 {
            return; // not on our clock: ignore rather than poison the stats
        }
        while let Some(&(n, tag, t_after)) = self.pending.front() {
            let t_after = t_after.unwrap_or(now);
            let d = n.wrapping_sub(st.PresentCount) as i32;
            if d < 0 {
                self.pending.pop_front();
                self.overtaken += 1;
            } else if d == 0 {
                self.pending.pop_front();
                self.shown += 1;
                let (t_ns, flags) = if t_vblank < t_after {
                    self.vrr_waits += 1;
                    (t_after, FLAGS_VRR_WAIT)
                } else {
                    (t_vblank, FLAGS | crate::pacing::FLAG_ON_GRID)
                };
                out.push((tag, Feedback::Presented { t_ns, refresh_ns: self.refresh_ns, flags }));
            } else {
                break;
            }
        }
    }

    /// Wait for the last presents to reach the screen at shutdown.
    pub fn finish(&mut self, out: &mut Vec<(usize, Feedback)>) {
        std::thread::sleep(std::time::Duration::from_millis(60));
        self.poll(out);
        if self.sc.is_some() {
            log::info!(
                "DXGI feedback: {} shown ({} during a VRR wait: time = present, a lower bound), {} overtaken before read, {} disjoint, refresh {:.4} ms ({}), {:.2} refreshes per shown frame",
                self.shown,
                self.vrr_waits,
                self.overtaken,
                self.disjoint,
                self.refresh_ns as f64 / 1e6,
                self.refresh_from,
                self.vblank_steps.0 as f64 / self.vblank_steps.1.max(1) as f64
            );
        }
    }

    /// Fixed refresh: vblank count and QPC over ≥2 s give the exact period.
    /// Only trusted within 2 % of the mode's rate (VRR stretches the count).
    fn measure_refresh(&mut self, st: &DXGI_FRAME_STATISTICS) {
        let Some((c0, q0)) = self.sync_anchor else {
            self.sync_anchor = Some((st.SyncRefreshCount, st.SyncQPCTime));
            return;
        };
        let dc = st.SyncRefreshCount.wrapping_sub(c0) as u64;
        let dt = qpc_to_ns(st.SyncQPCTime).saturating_sub(qpc_to_ns(q0));
        if dc == 0 || dt < 2_000_000_000 {
            return;
        }
        self.sync_anchor = Some((st.SyncRefreshCount, st.SyncQPCTime));
        let period = (dt / dc) as u32;
        if self.refresh_ns == 0 || (period as f64 / self.refresh_ns as f64 - 1.0).abs() < 0.02 {
            if self.refresh_ns != period {
                log::debug!("DXGI feedback: measured refresh {:.4} ms", period as f64 / 1e6);
            }
            self.refresh_ns = period;
            self.refresh_from = "measured";
        }
    }
}

/// Refresh period of the output the swap chain is on, from its display mode.
fn nominal_refresh_ns(sc: &IDXGISwapChain3) -> Option<u32> {
    unsafe {
        let desc = sc.GetContainingOutput().ok()?.GetDesc().ok()?;
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !EnumDisplaySettingsW(PCWSTR(desc.DeviceName.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return None;
        }
        let hz = dm.dmDisplayFrequency;
        if hz < 2 {
            return None;
        }
        // Windows rounds NTSC rates down (59 for 59.94 Hz).
        let hz = if (hz + 1) % 6 == 0 { (hz + 1) as f64 / 1.001 } else { hz as f64 };
        Some((1e9 / hz) as u32)
    }
}
