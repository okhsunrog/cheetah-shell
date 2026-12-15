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
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    let slot = Some(0).into();
    f.send(1, Touch::Down(slot, [0.5, 0.5]));
    let wl_touch::Event::Down { serial, .. } = f.client.touch[0] else {
        panic!("no press serial")
    };
    f.send(2, Touch::Up(slot));
    f.client.touch.clear();
    let popup = f.popup(Some(serial));
    assert!(f.client.keys.iter().any(
        |e| matches!(e, wl_keyboard::Event::Enter { surface, .. } if surface == &popup.surface)
    ));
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
