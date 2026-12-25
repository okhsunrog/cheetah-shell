use crate::server::Server;
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        selection::primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
    },
};

impl PrimarySelectionHandler for Server {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary
    }
}
impl IdleInhibitHandler for Server {
    fn inhibit(&mut self, surface: WlSurface) {
        self.inhibitors.push(surface);
        self.update_inhibitors();
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(i) = self.inhibitors.iter().position(|s| s == &surface) {
            self.inhibitors.swap_remove(i);
        }
        self.update_inhibitors();
    }
}
impl IdleNotifierHandler for Server {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle
    }
}
impl smithay::wayland::tablet_manager::TabletSeatHandler for Server {}

smithay::delegate_cursor_shape!(Server);
smithay::delegate_single_pixel_buffer!(Server);
smithay::delegate_primary_selection!(Server);
smithay::delegate_idle_notify!(Server);
smithay::delegate_idle_inhibit!(Server);

impl smithay::wayland::xdg_foreign::XdgForeignHandler for Server {
    fn xdg_foreign_state(&mut self) -> &mut smithay::wayland::xdg_foreign::XdgForeignState {
        &mut self.foreign
    }
}
smithay::delegate_xdg_foreign!(Server);

impl Server {
    pub fn notify_activity(&mut self) {
        self.idle.notify_activity(&self.seat_handle);
    }
    /// A window that is displayed asks for the display to stay on.
    pub fn display_inhibited(&mut self) -> bool {
        self.idle.is_inhibited()
    }
    pub fn update_inhibitors(&mut self) {
        if self.inhibitors.is_empty() && !self.idle.is_inhibited() {
            return;
        }
        self.inhibitors.retain(|s| s.is_alive());
        let frames = self.frames.borrow();
        let inhibited = !self.lock.held()
            && frames
                .shown()
                .is_some_and(|shown| shown.nodes().any(|n| self.inhibitors.contains(&n.surface)));
        self.idle.set_is_inhibited(inhibited);
    }
}
impl smithay::wayland::output::OutputHandler for Server {}
smithay::delegate_output!(Server);

smithay::delegate_presentation!(Server);
