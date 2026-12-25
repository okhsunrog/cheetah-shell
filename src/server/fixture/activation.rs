use super::*;
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1 as token, xdg_activation_v1::XdgActivationV1,
};

pub(super) type Manager = XdgActivationV1;
delegate_noop!(Client: ignore XdgActivationV1);

impl Dispatch<token::XdgActivationTokenV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &token::XdgActivationTokenV1,
        event: token::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let token::Event::Done { token } = event {
            s.token = Some(token);
        }
    }
}

impl Fixture {
    fn issue_token(&mut self, serial: Option<u32>) -> String {
        let handle = self
            .client
            .activation
            .as_ref()
            .unwrap()
            .get_activation_token(&self.queue.handle(), ());
        if let Some(serial) = serial {
            handle.set_serial(serial, self.client.seat.as_ref().unwrap());
        }
        handle.set_surface(self.client.surface.as_ref().unwrap());
        handle.commit();
        self.sync();
        handle.destroy();
        self.client.token.take().unwrap()
    }
    fn use_token(&mut self, token: &str) -> Option<crate::wm::TaskId> {
        self.client
            .activation
            .as_ref()
            .unwrap()
            .activate(token.to_owned(), self.client.surface.as_ref().unwrap());
        self.sync();
        self.server
            .take_activation(&self.input.wm, Some(&token.to_owned().into()))
            .map(|request| match request {
                crate::server::Activation::Launch(id) | crate::server::Activation::Client(id) => id,
            })
    }
    fn touch_serial(&mut self) -> u32 {
        self.client.touch.clear();
        let slot = Some(0).into();
        self.send(10, Touch::Down(slot, [0.5, 0.5]));
        self.send(12, Touch::Up(slot));
        let wl_touch::Event::Down { serial, .. } = self.client.touch[0] else {
            panic!("no serial")
        };
        serial
    }
}

#[test]
fn retiring_a_launch_removes_only_its_unused_grant() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let serial = f.touch_serial();
    let client = f.issue_token(Some(serial));
    let launch = f.server.activation.create_external_token(None).0.clone();
    f.server.sync_launch_grant(Some(&launch));
    assert_eq!(f.server.activation.tokens().count(), 2);
    f.server.sync_launch_grant(None);
    assert_eq!(f.server.activation.tokens().count(), 1);
    assert_eq!(f.use_token(launch.as_str()), None);
    assert!(f.use_token(&client).is_some());
}

#[test]
fn a_consumed_launch_token_cannot_focus_after_its_tile_was_replaced() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let old = f
        .server
        .activation
        .create_external_token(None)
        .0
        .to_string();
    let newer = f
        .server
        .activation
        .create_external_token(None)
        .0
        .to_string();
    f.client
        .activation
        .as_ref()
        .unwrap()
        .activate(old, f.client.surface.as_ref().unwrap());
    f.sync();
    assert!(
        f.server
            .take_activation(&f.input.wm, Some(&newer.clone().into()))
            .is_none()
    );
    assert!(f.use_token(&newer).is_some());
}

#[test]
fn one_focused_press_can_issue_one_one_shot_token() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let serial = f.touch_serial();
    let missing = f.issue_token(None);
    let unrelated = f.issue_token(Some(serial.wrapping_add(1)));
    assert_eq!(f.use_token(&missing), None);
    assert_eq!(f.use_token(&unrelated), None);
    let valid = f.issue_token(Some(serial));
    let duplicate = f.issue_token(Some(serial));
    assert_eq!(f.use_token(&duplicate), None);
    assert_eq!(f.use_token(&valid), Some(f.input.wm.active().unwrap().id));
    assert_eq!(f.use_token(&valid), None);
}

#[test]
fn an_android_window_that_nobody_asked_for_can_only_end_a_launch() {
    use crate::server::Activation;
    for role in [Role::Desktop, Role::Android] {
        let mut f = Fixture::with_role(role);
        f.map_fullscreen();
        let frame = f.submit();
        assert!(f.server.frames.borrow_mut().complete(frame));
        let token = f.issue_token(None);
        // The way to Home takes the rights of clients away.
        f.server.revoke_activation(false);
        let surface = f.client.surface.clone().unwrap();
        let manager = f.client.activation.clone().unwrap();
        manager.activate(token, &surface);
        f.sync();
        let request = f.server.take_activation(&f.input.wm, None);
        match role {
            Role::Android => assert!(matches!(request, Some(Activation::Launch(_)))),
            _ => assert!(request.is_none()),
        }
        assert!(f.server.take_activation(&f.input.wm, None).is_none());
    }
}

#[test]
fn the_answer_to_a_notification_opens_its_application_until_another_is_touched() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let task = f.input.wm.active().unwrap().id;
    let request = |f: &mut Fixture, token: String| {
        let surface = f.client.surface.clone().unwrap();
        f.client
            .activation
            .clone()
            .unwrap()
            .activate(token, &surface);
        f.sync();
        // The shade closes and an unrelated launch ends meanwhile.
        f.server.revoke_activation(false);
        f.server.sync_launch_grant(None);
        f.server.take_activation(&f.input.wm, None)
    };
    let token = f.server.notice_token();
    f.server.revoke_activation(false);
    f.server.sync_launch_grant(None);
    let answer = request(&mut f, token.clone());
    assert!(matches!(answer, Some(crate::server::Activation::Client(id)) if id == task));
    assert!(request(&mut f, token).is_none());
    let late = f.server.notice_token();
    f.touch_serial();
    assert!(request(&mut f, late).is_none());
}

#[test]
fn shade_and_lock_revoke_client_authority() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let serial = f.touch_serial();
    let prior = f.issue_token(Some(serial));
    let external = f
        .server
        .activation
        .create_external_token(None)
        .0
        .to_string();
    f.input.shade.open(f.start);
    let plan = f.input.focus_plan(f.server.dialogs(), None);
    f.server.apply_focus(&plan, 0);
    assert_eq!(f.use_token(&prior), None);
    let stale = f.issue_token(Some(serial));
    assert_eq!(f.use_token(&stale), None);
    assert!(f.use_token(&external).is_some());
    let external = f
        .server
        .activation
        .create_external_token(None)
        .0
        .to_string();
    f.server.seal();
    assert_eq!(f.use_token(&external), None);
    assert_eq!(f.server.activation.tokens().count(), 0);
}

#[test]
fn unmap_revokes_touch_keyboard_and_pending_activation_before_another_frame() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.send(1, Touch::Down(Some(0).into(), [0.5, 0.5]));
    assert_eq!(f.server.client_contacts(), 1);
    let external = f
        .server
        .activation
        .create_external_token(None)
        .0
        .to_string();
    let surface = f.client.surface.as_ref().unwrap();
    f.client
        .activation
        .as_ref()
        .unwrap()
        .activate(external.clone(), surface);
    surface.attach(None, 0, 0);
    surface.commit();
    f.sync();
    assert!(f.server.touch_revoked);
    assert!(matches!(
        f.client.touch.last(),
        Some(wl_touch::Event::Cancel)
    ));
    assert!(f.server.active.is_none());
    assert_eq!(f.server.client_contacts(), 0);
    assert!(
        f.server
            .seat_handle
            .get_keyboard()
            .unwrap()
            .current_focus()
            .is_none()
    );
    // Keep the launch grant valid here. It is unmapping the recipient
    // that must invalidate the pending action, independently of the tile.
    assert!(
        f.server
            .take_activation(&f.input.wm, Some(&external.into()))
            .is_none()
    );
}
