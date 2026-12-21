use super::*;
use smithay::reexports::rustix::net::{Shutdown, shutdown};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1, ext_session_lock_surface_v1 as surface,
    ext_session_lock_v1 as lock,
};

pub(super) type Manager = ExtSessionLockManagerV1;
delegate_noop!(Client: ignore ExtSessionLockManagerV1);

impl Dispatch<lock::ExtSessionLockV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &lock::ExtSessionLockV1,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            lock::Event::Locked => s.locked = true,
            lock::Event::Finished => panic!("trusted lock unexpectedly refused"),
            _ => {}
        }
    }
}

impl Dispatch<surface::ExtSessionLockSurfaceV1, ()> for Client {
    fn event(
        s: &mut Self,
        surface: &surface::ExtSessionLockSurfaceV1,
        event: surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let surface::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            assert!(width > 0 && height > width);
            surface.ack_configure(serial);
            s.lock_configures += 1;
        }
    }
}

impl Fixture {
    fn lock_session(&mut self) -> lock::ExtSessionLockV1 {
        let q = self.queue.handle();
        let lock = self.client.lock_manager.as_ref().unwrap().lock(&q, ());
        let surface = self
            .client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&q, ());
        lock.get_lock_surface(&surface, self.client.output.as_ref().unwrap(), &q, ());
        self.sync();
        assert_eq!(self.client.lock_configures, 1);
        assert!(self.server.lock.held());
        assert_eq!(self.input.policy().scope(), crate::policy::Scope::Lock);
        assert!(!self.server.lock.needs_locker());
        assert!(!self.client.locked);
        lock
    }

    fn protected_frame(&mut self) -> FrameId {
        let snapshot = SceneSnapshot::lock(self.server.lock.surface(), &self.server.panel.unwrap());
        assert!(snapshot.shell.is_none());
        let id = self.server.frames.borrow_mut().begin(Rc::new(snapshot));
        self.server.lock.submitted(id);
        id
    }

    fn show_protected(&mut self, id: FrameId) {
        assert!(self.server.frames.borrow_mut().complete(id));
        self.server
            .lock
            .confirm_shown(self.server.frames.borrow().shown_id());
        self.sync();
    }
}

#[test]
fn lock_confirmation_waits_for_matching_display_completion() {
    let mut f = Fixture::with_role(Role::Locker);
    let lock = f.lock_session();
    let id = f.protected_frame();
    f.server
        .lock
        .confirm_shown(f.server.frames.borrow().shown_id());
    f.sync();
    assert!(!f.client.locked);
    f.show_protected(id);
    assert!(f.client.locked);
    lock.unlock_and_destroy();
    f.sync();
    assert!(!f.server.lock.held());
    assert!(!f.input.lock.held());
}

#[test]
fn locker_loss_stays_black_and_a_new_owner_needs_a_new_completion() {
    for confirmed in [false, true] {
        let mut f = Fixture::with_role(Role::Locker);
        let _lost = f.lock_session();
        let old = f.protected_frame();
        if confirmed {
            f.show_protected(old);
        }
        shutdown(&f.conn, Shutdown::Both).unwrap();
        f.display.dispatch_clients(&mut f.server).unwrap();
        assert!(f.server.reap_locker());
        assert!(f.server.lock.held() && f.server.lock.needs_locker());
        assert!(
            f.server
                .seat_handle
                .get_keyboard()
                .unwrap()
                .current_focus()
                .is_none()
        );
        let black = SceneSnapshot::lock(f.server.lock.surface(), &f.server.panel.unwrap());
        assert!(black.windows.is_empty() && black.shell.is_none());

        let socket = Role::Locker.socket(&mut f.display.handle()).unwrap();
        f.conn = Connection::from_socket(socket).unwrap();
        f.queue = f.conn.new_event_queue();
        f.client = Client::default();
        f.conn.display().get_registry(&f.queue.handle(), ());
        f.sync();
        let replacement = f.lock_session();
        if !confirmed {
            f.show_protected(old);
        }
        f.server.lock.confirm_shown(Some(old));
        f.sync();
        assert!(!f.client.locked);
        let next = f.protected_frame();
        f.show_protected(next);
        assert!(f.client.locked);
        replacement.unlock_and_destroy();
        f.sync();
        assert!(!f.server.lock.held());
        assert!(!f.input.lock.held());
    }
}
