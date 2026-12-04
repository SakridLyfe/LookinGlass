//! `wp_presentation` feedback on the same `wl_display`/`wl_surface` that winit
//! and the Vulkan WSI use. We attach to winit's display as a foreign
//! connection with our own event queue, wrap the window's `wl_surface`, and
//! call `feedback()` right before each `vkQueuePresentKHR`, so the request
//! applies to the commit the WSI makes for that present.

use super::Feedback;
use anyhow::{Context, Result, bail};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};

#[derive(Default)]
struct State {
    clock_id: Option<u32>,
    results: Vec<(usize, Feedback)>,
}

pub struct WaylandFeedback {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    presentation: WpPresentation,
    surface: WlSurface,
    state: State,
}

impl WaylandFeedback {
    pub fn new(window: &winit::window::Window) -> Result<Self> {
        let RawDisplayHandle::Wayland(d) = window.display_handle()?.as_raw() else {
            bail!("not a Wayland window");
        };
        let RawWindowHandle::Wayland(w) = window.window_handle()?.as_raw() else {
            bail!("not a Wayland window");
        };
        let backend = unsafe {
            wayland_backend::client::Backend::from_foreign_display(d.display.as_ptr() as _)
        };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<State>(&conn).context("registry")?;
        let qh = queue.handle();
        let presentation: WpPresentation =
            globals.bind(&qh, 1..=2, ()).context("compositor lacks wp_presentation")?;
        let id = unsafe {
            wayland_backend::client::ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr() as _)
        }
        .context("wrap wl_surface")?;
        let surface = WlSurface::from_id(&conn, id).context("wl_surface proxy")?;
        let mut state = State::default();
        queue.roundtrip(&mut state).context("roundtrip")?;
        if state.clock_id != Some(libc::CLOCK_MONOTONIC as u32) {
            log::warn!(
                "compositor presentation clock is {:?}, not CLOCK_MONOTONIC; on-screen times will be off",
                state.clock_id
            );
        }
        Ok(WaylandFeedback { conn, queue, qh, presentation, surface, state })
    }

    pub fn describe(&self) -> String {
        format!("wp_presentation v{} (clock {:?})", self.presentation.version(), self.state.clock_id)
    }

    /// Nothing to follow: feedback is per wl_surface, not per swapchain.
    pub fn attach(&mut self, _r: &crate::render::Renderer) {}

    /// Ask for feedback on the next commit of the window surface.
    pub fn request(&mut self, tag: usize) {
        self.presentation.feedback(&self.surface, &self.qh, tag);
    }

    pub fn flush(&self) {
        let _ = self.conn.flush();
    }

    /// Collect feedback events that winit's socket reads have already queued
    /// for us (winit wakes on any Wayland traffic, so they arrive promptly).
    pub fn poll(&mut self, out: &mut Vec<(usize, Feedback)>) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        out.append(&mut self.state.results);
    }

    /// Wait for outstanding feedback at shutdown.
    pub fn finish(&mut self, out: &mut Vec<(usize, Feedback)>) {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = self.queue.roundtrip(&mut self.state);
        out.append(&mut self.state.results);
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, usize> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        tag: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                flags,
                ..
            } => {
                let secs = ((tv_sec_hi as u64) << 32) | tv_sec_lo as u64;
                let flags = match flags {
                    WEnum::Value(k) => k.bits(),
                    WEnum::Unknown(u) => u,
                };
                state.results.push((
                    *tag,
                    Feedback::Presented { t_ns: secs * 1_000_000_000 + tv_nsec as u64, refresh_ns: refresh, flags },
                ));
            }
            wp_presentation_feedback::Event::Discarded => {
                state.results.push((*tag, Feedback::Discarded));
            }
            _ => {}
        }
    }
}
