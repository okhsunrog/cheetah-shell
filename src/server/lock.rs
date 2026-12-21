use crate::{scheduler::Reason, server::Server};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::{
    reexports::wayland_server::{
        Resource,
        backend::ClientId,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::{Physical, SERIAL_COUNTER, Size},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
#[derive(Default)]
enum Phase {
    #[default]
    Open,
    // Render black while waiting for the first locker or its replacement.
    Sealed,
    Owned(ExtSessionLockV1),
}

/// Read-only view of the server-owned protocol phase. The event loop
/// and the seat cannot observe two different values of "locked".
#[derive(Clone, Default)]
pub struct LockView(std::rc::Rc<std::cell::RefCell<Phase>>);
impl LockView {
    pub fn held(&self) -> bool {
        !matches!(*self.0.borrow(), Phase::Open)
    }

    #[cfg(test)]
    pub fn sealed() -> Self {
        let view = Self::default();
        *view.0.borrow_mut() = Phase::Sealed;
        view
    }
}

#[derive(Default)]
pub struct Lock {
    phase: LockView,
    changed: bool,
    confirmation: Option<SessionLocker>,
    submitted: Option<crate::presentation::FrameId>,
    surface: Option<LockSurface>,
}
impl Lock {
    pub fn held(&self) -> bool {
        self.phase.held()
    }
    pub fn view(&self) -> LockView {
        self.phase.clone()
    }

    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn transition(&mut self, phase: Phase) {
        *self.phase.0.borrow_mut() = phase;
        self.changed = true;
        self.confirmation = None;
        self.submitted = None;
        self.surface = None;
    }

    pub fn needs_locker(&self) -> bool {
        matches!(*self.phase.0.borrow(), Phase::Sealed)
    }
    fn owner(&self) -> Option<ClientId> {
        match &*self.phase.0.borrow() {
            Phase::Owned(lock) => lock.client().map(|client| client.id()),
            _ => None,
        }
    }
    pub fn surface(&self) -> Option<&WlSurface> {
        self.surface
            .as_ref()
            .filter(|s| s.alive())
            .map(LockSurface::wl_surface)
    }
    pub fn configure(&self, size: Size<i32, Physical>, scale: f64) {
        if let Some(surface) = &self.surface {
            let size = size.to_f64().to_logical(scale).to_i32_round::<u32>();
            surface.with_pending_state(|s| s.size = Some(size));
            surface.send_configure();
        }
    }
    pub fn submitted(&mut self, id: crate::presentation::FrameId) {
        self.submitted = Some(id);
    }

    pub fn confirm_shown(&mut self, shown: Option<crate::presentation::FrameId>) {
        if self.submitted.is_some()
            && self.submitted == shown
            && matches!(&*self.phase.0.borrow(), Phase::Owned(owner) if owner.is_alive())
            && let Some(lock) = self.confirmation.take()
        {
            lock.lock();
        }
    }
}
impl Server {
    pub fn seal(&mut self) {
        self.lock.transition(Phase::Sealed);
        self.clear_focus();
        self.requests.request(Reason::Output);
    }

    /// A locker can disappear before or after confirmation. Neither case
    /// allows a desktop frame or delivery of the previous owner's input.
    pub fn reap_locker(&mut self) -> bool {
        if matches!(&*self.lock.phase.0.borrow(), Phase::Owned(owner) if !owner.is_alive()) {
            self.seal();
            return true;
        }
        false
    }
}
impl SessionLockHandler for Server {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        self.lock_manager.as_mut().expect("lock global enabled")
    }
    fn lock(&mut self, confirmation: SessionLocker) {
        if matches!(*self.lock.phase.0.borrow(), Phase::Owned(_)) {
            return;
        }
        let owner = confirmation.ext_session_lock().clone();
        if !owner.is_alive() {
            return;
        }
        self.lock.transition(Phase::Owned(owner));
        self.clear_focus();
        self.requests.request(Reason::Output);
        self.lock.confirmation = Some(confirmation);
    }
    fn new_surface(&mut self, surface: LockSurface, _: WlOutput) {
        let Some(owner) = self.lock.owner() else {
            return;
        };
        if surface
            .wl_surface()
            .client()
            .is_none_or(|c| c.id() != owner)
        {
            return;
        }
        self.lock.surface = Some(surface.clone());
        if let Some(panel) = self.panel {
            // Smithay sends the initial configure after this handler returns.
            let size = panel
                .output_size
                .to_f64()
                .to_logical(panel.pixels_per_logical)
                .to_i32_round::<u32>();
            surface.with_pending_state(|s| s.size = Some(size));
        }
        self.seat_handle.get_keyboard().unwrap().set_focus(
            self,
            Some(surface.wl_surface().clone()),
            SERIAL_COUNTER.next_serial(),
        );
        self.requests.request(Reason::Output);
    }
    fn unlock(&mut self) {
        self.lock.transition(Phase::Open);
        self.clear_focus();
        self.requests.request(Reason::Output);
    }
}
smithay::delegate_session_lock!(Server);
