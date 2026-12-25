use super::*;
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner};

delegate_noop!(Client: ignore xdg_positioner::XdgPositioner);

impl Dispatch<xdg_popup::XdgPopup, ()> for Client {
    fn event(
        s: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.popups.push(event);
    }
}

struct Popup {
    surface: wl_surface::WlSurface,
    role: xdg_surface::XdgSurface,
    popup: xdg_popup::XdgPopup,
}

impl Fixture {
    fn positioner(&self, x: i32, y: i32) -> xdg_positioner::XdgPositioner {
        let pos = self
            .client
            .wm
            .as_ref()
            .unwrap()
            .create_positioner(&self.queue.handle(), ());
        pos.set_size(80, 60);
        pos.set_anchor_rect(x, y, 0, 0);
        pos.set_reactive();
        pos
    }

    fn popup(&mut self, serial: Option<u32>) -> Popup {
        let q = self.queue.handle();
        let surface = self
            .client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&q, ());
        let role = self
            .client
            .wm
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &q, ());
        let pos = self.positioner(100, 120);
        let popup = role.get_popup(self.client.role.as_ref(), &pos, &q, ());
        pos.destroy();
        if let Some(serial) = serial {
            popup.grab(self.client.seat.as_ref().unwrap(), serial);
        }
        surface.commit();
        self.sync();
        assert!(
            matches!(
                self.client.popups.as_slice(),
                [xdg_popup::Event::Configure {
                    x: 60,
                    y: 90,
                    width: 80,
                    height: 60
                }]
            ),
            "{:?}",
            self.client.popups
        );
        role.ack_configure(*self.client.serials.last().unwrap());
        let viewport = self
            .client
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&surface, &q, ());
        viewport.set_destination(80, 60);
        let buffer = self
            .client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.sync();
        let frame = self.submit();
        assert!(self.server.frames.borrow_mut().complete(frame));
        self.sync();
        Popup {
            surface,
            role,
            popup,
        }
    }
}

#[test]
fn popup_repositions_once_and_touch_tracks_the_presented_frame() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.sync();
    f.client.keys.clear();
    let popup = f.popup(None);
    assert!(
        !f.client
            .keys
            .iter()
            .any(|e| matches!(e, wl_keyboard::Event::Enter { .. }))
    );
    f.client.popups.clear();
    let pos = f.positioner(240, 240);
    popup.popup.reposition(&pos, 42);
    f.sync();
    assert!(
        matches!(
            f.client.popups.as_slice(),
            [
                xdg_popup::Event::Repositioned { token: 42 },
                xdg_popup::Event::Configure { x: 200, y: 210, .. }
            ]
        ),
        "{:?}",
        f.client.popups
    );
    popup.role.ack_configure(*f.client.serials.last().unwrap());
    popup.surface.commit();
    f.sync();
    let pending = f.submit();
    let slot = Some(0).into();
    let point = [100. / 411., 120. / 891.];
    f.send(1, Touch::Down(slot, point));
    assert!(
        matches!(&f.client.touch[0], wl_touch::Event::Down { surface, .. } if surface == &popup.surface)
    );
    f.send(2, Touch::Up(slot));
    f.client.touch.clear();
    assert!(f.server.frames.borrow_mut().complete(pending));
    f.send(3, Touch::Down(slot, point));
    assert!(
        matches!(&f.client.touch[0], wl_touch::Event::Down { surface, .. } if Some(surface) == f.client.surface.as_ref())
    );
}

#[test]
fn outside_press_dismisses_grab_without_clicking_the_parent() {
    let mut f = Fixture::new();
    let slot = Some(0).into();
    let _popup = f.grab_menu();
    let hit = crate::input::control::hit_test(&f.input, &f.server, "1152", "2496").unwrap();
    assert_eq!(hit["target"], "popup-dismiss");
    assert_eq!(hit["candidate"], serde_json::Value::Null);
    f.send(3, Touch::Down(slot, [0.8, 0.8]));
    f.send(4, Touch::Up(slot));
    assert!(
        f.client
            .popups
            .iter()
            .any(|e| matches!(e, xdg_popup::Event::PopupDone))
    );
    assert!(f.client.touch.is_empty(), "{:?}", f.client.touch);
    assert_eq!(f.server.client_contacts(), 0);
}

#[test]
fn destroying_only_the_popup_role_does_not_redirect_a_stale_hit() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let popup = f.popup(None);
    popup.popup.destroy();
    f.sync();
    let point = [100. / 411., 120. / 891.];
    let slot = Some(0).into();
    f.send(10, Touch::Down(slot, point));
    f.send(11, Touch::Up(slot));
    assert!(f.client.touch.is_empty(), "{:?}", f.client.touch);
    let next = f.submit();
    assert!(f.server.frames.borrow_mut().complete(next));
    f.send(12, Touch::Down(slot, point));
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down{surface,..}) if Some(surface)==f.client.surface.as_ref())
    );
}

impl Fixture {
    fn grab_menu(&mut self) -> Popup {
        self.map_fullscreen();
        let frame = self.submit();
        assert!(self.server.frames.borrow_mut().complete(frame));
        let slot = Some(0).into();
        self.send(1, Touch::Down(slot, [0.5, 0.5]));
        let wl_touch::Event::Down { serial, .. } = self.client.touch[0] else {
            panic!("no press serial")
        };
        self.send(2, Touch::Up(slot));
        self.client.touch.clear();
        let popup = self.popup(Some(serial));
        assert!(self.client.keys.iter().any(
            |e| matches!(e, wl_keyboard::Event::Enter { surface, .. } if surface == &popup.surface)
        ));

        popup
    }
}

#[test]
fn second_finger_cannot_redirect_a_sequence_consumed_by_a_menu() {
    let mut f = Fixture::new();
    let _popup = f.grab_menu();
    let a = Some(0).into();
    let b = Some(1).into();
    f.send(3, Touch::Down(a, [0.8, 0.8]));
    f.send(4, Touch::Down(b, [0.7, 0.5]));
    f.send(5, Touch::Up(a));
    f.send(6, Touch::Up(b));
    assert!(f.client.touch.is_empty(), "{:?}", f.client.touch);
    f.send(7, Touch::Down(a, [0.7, 0.5]));
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down{surface,..}) if Some(surface)==f.client.surface.as_ref())
    );
}

#[test]
fn a_grab_dismissal_cannot_also_send_back_to_the_app() {
    let mut f = Fixture::new();
    let _popup = f.grab_menu();
    let a = Some(0).into();
    f.send(3, Touch::Down(a, [0.01, 0.5]));
    f.client.keys.clear();
    f.send(4, Touch::Motion(a, [0.3, 0.5]));
    f.send(5, Touch::Up(a));
    assert!(
        !f.client
            .keys
            .iter()
            .any(|e| matches!(e, wl_keyboard::Event::Key { .. })),
        "{:?}",
        f.client.keys
    );
}

#[test]
fn an_accepted_edge_drag_delivers_one_cancel_and_one_key_pair() {
    let alt = std::env::var("CHEETAH_BACK_KEY").as_deref() == Ok("Alt+Left");
    back_reaches_the_app_as(Role::Desktop, if alt { 105 } else { 1 });
}

#[test]
fn android_gets_its_own_back_key() {
    back_reaches_the_app_as(Role::Android, 158);
}

fn back_reaches_the_app_as(role: Role, key: u32) {
    let mut f = Fixture::with_role(role);
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let a = Some(0).into();
    f.send(1, Touch::Down(a, [0.01, 0.5]));
    f.client.keys.clear();
    f.send(2, Touch::Motion(a, [0.3, 0.5]));
    f.send(3, Touch::Motion(a, [0.7, 0.5]));
    f.send(4, Touch::Up(a));
    assert_eq!(
        f.client
            .touch
            .iter()
            .filter(|e| matches!(e, wl_touch::Event::Cancel))
            .count(),
        1
    );
    let events = f
        .client
        .keys
        .iter()
        .filter_map(|e| match e {
            wl_keyboard::Event::Key { key, state, .. } => Some((*key, *state)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let states: Vec<_> = events
        .into_iter()
        .filter_map(|(k, s)| (k == key).then_some(s))
        .collect();
    assert_eq!(
        states,
        [
            wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed),
            wayland_client::WEnum::Value(wl_keyboard::KeyState::Released)
        ]
    );
    assert_eq!(f.server.client_contacts(), 0);
}

#[test]
fn retreating_from_back_never_sends_a_key_or_resumes_the_client_stream() {
    for (edge, armed, retreat) in [(0.01, 0.23, 0.06), (0.99, 0.77, 0.94)] {
        let mut f = Fixture::new();
        f.map_fullscreen();
        let frame = f.submit();
        assert!(f.server.frames.borrow_mut().complete(frame));
        let slot = Some(0).into();
        f.send(1, Touch::Down(slot, [edge, 0.4]));
        f.client.keys.clear();
        f.send(2, Touch::Motion(slot, [armed, 0.4]));
        assert!(f.input.router.back.armed());
        assert_eq!(f.server.client_contacts(), 0);
        assert!(f.client.keys.is_empty());
        f.send(3, Touch::Motion(slot, [retreat, 0.4]));
        assert!(!f.input.router.back.armed());
        f.send(4, Touch::Up(slot));
        assert!(f.client.keys.is_empty());
        assert_eq!(f.input.router.back.pulses, 1);
        assert_eq!(
            f.client
                .touch
                .iter()
                .filter(|e| matches!(e, wl_touch::Event::Cancel))
                .count(),
            1
        );
        assert!(
            !f.client
                .touch
                .iter()
                .any(|e| matches!(e, wl_touch::Event::Up { .. }))
        );
    }
}
