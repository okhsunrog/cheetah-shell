use crate::server::Server;
use smithay::{
    backend::renderer::{
        Color32F, Frame, Renderer,
        gles::{GlesRenderer, GlesTarget},
        sync::SyncPoint,
        utils::draw_render_elements,
    },
    reexports::wayland_server::{
        Resource,
        backend::ClientId,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::{Physical, Rectangle, SERIAL_COUNTER, Size, Transform},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
#[derive(Default)]
pub struct Lock {
    owner: Option<ClientId>,
    confirmation: Option<SessionLocker>,
    submitted: Option<crate::presentation::FrameId>,
    surface: Option<LockSurface>,
}
impl Lock {
    pub fn held(&self) -> bool {
        self.owner.is_some()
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
            && let Some(lock) = self.confirmation.take()
        {
            lock.lock();
        }
    }

    pub fn draw(
        snapshot: &crate::snapshot::SceneSnapshot,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        mode: Size<i32, Physical>,
        transform: Transform,
        scale: f64,
    ) -> anyhow::Result<SyncPoint> {
        let mut elements = Vec::new();
        for window in &snapshot.windows {
            elements.extend(
                window
                    .nodes
                    .iter()
                    .filter_map(|node| node.element(renderer, window.placement.coords)),
            );
        }
        let damage = [Rectangle::from_size(transform.transform_size(mode))];
        let mut frame = renderer.render(target, mode, transform)?;
        frame.clear(Color32F::BLACK, &damage)?;
        draw_render_elements(&mut frame, scale, &elements, &damage)?;
        Ok(frame.finish()?)
    }
}
impl SessionLockHandler for Server {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        self.lock_manager.as_mut().expect("lock global enabled")
    }
    fn lock(&mut self, confirmation: SessionLocker) {
        if self.lock.held() {
            return;
        }
        let Some(owner) = confirmation.ext_session_lock().client() else {
            return;
        };
        self.lock.owner = Some(owner.id());
        self.lock.confirmation = Some(confirmation);
        self.activation_target = None;
        self.clear_focus();
        self.requests.request(crate::scheduler::Reason::Output);
    }
    fn new_surface(&mut self, surface: LockSurface, _: WlOutput) {
        if surface.wl_surface().client().map(|c| c.id()) != self.lock.owner || !self.lock.held() {
            return;
        }
        self.lock.surface = Some(surface.clone());
        if let Some(panel) = self.panel {
            self.lock
                .configure(panel.output_size, panel.pixels_per_logical);
        }
        self.seat_handle.get_keyboard().unwrap().set_focus(
            self,
            Some(surface.wl_surface().clone()),
            SERIAL_COUNTER.next_serial(),
        );
        self.requests.request(crate::scheduler::Reason::Output);
    }
    fn unlock(&mut self) {
        self.lock = Default::default();
        self.clear_focus();
        self.requests.request(crate::scheduler::Reason::Output);
    }
}
smithay::delegate_session_lock!(Server);
