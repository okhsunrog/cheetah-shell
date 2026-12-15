use crate::server::Server;
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        selection::primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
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
impl XdgActivationHandler for Server {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }
    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.active
            .as_ref()
            .and_then(Resource::client)
            .is_some_and(|c| Some(c.id()) == data.client_id)
    }
    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.activation.remove_token(&token);
        if !self.lock.held() && data.timestamp.elapsed().as_secs() < 10 {
            self.activation_target = Some(surface);
            self.requests.request(crate::scheduler::Reason::Layout);
        }
    }
}
impl smithay::wayland::tablet_manager::TabletSeatHandler for Server {}

smithay::delegate_cursor_shape!(Server);
smithay::delegate_single_pixel_buffer!(Server);
smithay::delegate_primary_selection!(Server);
smithay::delegate_idle_notify!(Server);
smithay::delegate_idle_inhibit!(Server);
smithay::delegate_xdg_activation!(Server);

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
    pub fn update_inhibitors(&mut self) {
        if self.inhibitors.is_empty() && !self.idle.is_inhibited() {
            return;
        }
        self.inhibitors.retain(|s| s.is_alive());
        let frames = self.frames.borrow();
        let inhibited = !self.lock.held()
            && frames.shown().is_some_and(|shown| {
                shown
                    .windows
                    .iter()
                    .any(|w| self.inhibitors.contains(&w.root))
            });
        self.idle.set_is_inhibited(inhibited);
    }
}
impl smithay::wayland::output::OutputHandler for Server {}
smithay::delegate_output!(Server);

smithay::delegate_presentation!(Server);
