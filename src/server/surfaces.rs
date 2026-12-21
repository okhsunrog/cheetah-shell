//! Apply committed state to renderer buffers before mapping a surface.
#[cfg(any(feature = "phone", test))]
use super::clients::Role;
use super::{Server, clients::ClientState};
#[cfg(any(feature = "phone", test))]
use smithay::reexports::wayland_server::Resource;
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Client, protocol::wl_surface::WlSurface},
    },
    utils::Transform,
    wayland::{
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, SurfaceData,
            send_surface_state, with_states,
        },
        fractional_scale::{FractionalScaleHandler, with_fractional_scale},
    },
};
pub(super) fn send_scale(surface: &WlSurface, data: &SurfaceData, scale: f64) {
    send_surface_state(
        surface,
        data,
        scale.ceil().max(1.) as i32,
        Transform::Normal,
    );
    with_fractional_scale(data, |fractional| fractional.set_preferred_scale(scale));
}
impl CompositorHandler for Server {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("registered Wayland client")
            .compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(surface, |_, _, surface| {
            crate::presentation::capture(surface)
        });
        #[cfg(any(feature = "phone", test))]
        if surface.client().as_ref().is_some_and(Role::editor) {
            self.editor_surface = Some(surface.clone());
            self.requests.request(crate::scheduler::Reason::Layout);
        }
        if let Some(panel) = self.panel {
            with_states(surface, |data| {
                send_scale(surface, data, panel.pixels_per_logical)
            });
        }
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        self.remove_layer(surface);
        self.unmap(surface);
        if self.editor_surface.as_ref() == Some(surface) {
            self.editor_surface = None;
        }
        self.layout.remove(surface);
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        self.popups.cleanup();
        self.commit_layer(surface);
        if let Some(top) = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
        {
            let serial = with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|state| state.lock().ok()?.current_serial)
            });
            self.layout.committed(surface, serial);
            let attached =
                smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
                    state.buffer().is_some()
                })
                .unwrap_or(false);
            if !attached && self.windows.contains(surface) {
                // A null commit ends this mapping. Only a subsequent
                // bufferless commit starts the next configure sequence.
                top.with_pending_state(|s| {
                    s.states.unset(xdg_toplevel::State::Activated);
                    s.states.unset(xdg_toplevel::State::Suspended);
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                    s.states.unset(xdg_toplevel::State::Maximized);
                });
                self.unmap(surface);
                self.requests.request(crate::scheduler::Reason::Layout);
                return;
            }
            self.configure_window(top);
            if let Some(serial) = top.send_pending_configure()
                && self.windows.contains(surface)
            {
                self.layout.configure(surface, serial);
            }
            if attached && !self.windows.contains(surface) {
                self.windows.map(surface);
                if let Some(output) = &self.output {
                    output.enter(surface);
                }
            }
        } else if let Some(popup) = self
            .xdg
            .popup_surfaces()
            .iter()
            .find(|p| p.wl_surface() == surface)
            && !popup.is_initial_configure_sent()
        {
            let _ = popup.send_configure();
        }
        self.requests.request(crate::scheduler::Reason::Client);
    }
}
impl FractionalScaleHandler for Server {}
smithay::delegate_fractional_scale!(Server);
smithay::delegate_compositor!(Server);
