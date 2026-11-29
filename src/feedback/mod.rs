//! Compositor presentation feedback: when did a given present actually reach
//! the screen? Wayland: `wp_presentation`. Windows (todo): DXGI
//! `GetFrameStatistics` / `IPresentationManager`.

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
    Discarded,
}

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use wayland::WaylandFeedback as PresentFeedback;

#[cfg(not(target_os = "linux"))]
pub struct PresentFeedback;

#[cfg(not(target_os = "linux"))]
impl PresentFeedback {
    pub fn new(_w: &winit::window::Window) -> anyhow::Result<Self> {
        anyhow::bail!("presentation feedback not implemented on this platform")
    }
    pub fn request(&mut self, _tag: usize) {}
    pub fn flush(&self) {}
    pub fn poll(&mut self, _out: &mut Vec<(usize, Feedback)>) {}
    pub fn finish(&mut self, _out: &mut Vec<(usize, Feedback)>) {}
    pub fn describe(&self) -> String {
        String::new()
    }
}
