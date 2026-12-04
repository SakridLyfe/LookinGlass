//! Compositor presentation feedback: when did a given present actually reach
//! the screen? Wayland: `wp_presentation`. Windows: DXGI
//! `GetFrameStatistics` on the DX12 swap chain.

#[derive(Clone, Copy, Debug)]
pub enum Feedback {
    Presented {
        /// Scanout time in the [`crate::clock`] timebase (ns).
        t_ns: u64,
        /// Nominal refresh period reported by the compositor (ns, 0 = unknown/VRR).
        refresh_ns: u32,
        /// Bitmask of wp_presentation_feedback.kind (vsync=1, hw_clock=2,
        /// hw_completion=4, zero_copy=8).
        flags: u32,
    },
    /// Never sent on Windows: DXGI can't tell a discarded present from one
    /// that was shown and overtaken before we read the statistics.
    #[cfg_attr(windows, allow(dead_code))]
    Discarded,
}

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use wayland::WaylandFeedback as PresentFeedback;

#[cfg(windows)]
mod dxgi;
#[cfg(windows)]
pub use dxgi::DxgiFeedback as PresentFeedback;

#[cfg(not(any(target_os = "linux", windows)))]
pub struct PresentFeedback;

#[cfg(not(any(target_os = "linux", windows)))]
impl PresentFeedback {
    pub fn new(_w: &winit::window::Window) -> anyhow::Result<Self> {
        anyhow::bail!("presentation feedback not implemented on this platform")
    }
    pub fn attach(&mut self, _r: &crate::render::Renderer) {}
    pub fn request(&mut self, _tag: usize) {}
    pub fn flush(&self) {}
    pub fn poll(&mut self, _out: &mut Vec<(usize, Feedback)>) {}
    pub fn finish(&mut self, _out: &mut Vec<(usize, Feedback)>) {}
    pub fn describe(&self) -> String {
        String::new()
    }
}
