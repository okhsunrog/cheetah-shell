use super::*;

pub(super) struct PanelClient {
    pub root: wl_surface::WlSurface,
    role: layer::ZwlrLayerSurfaceV1,
}

impl Fixture {
    pub(super) fn panel_client(
        &mut self,
        plane: layer_shell::Layer,
        anchor: layer::Anchor,
        size: (u32, u32),
        zone: i32,
        keyboard: layer::KeyboardInteractivity,
    ) -> PanelClient {
        let q = self.queue.handle();
        let root = self
            .client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&q, ());
        let role = self.client.layers.as_ref().unwrap().get_layer_surface(
            &root,
            None,
            plane,
            "panel".into(),
            &q,
            (),
        );
        role.set_size(size.0, size.1);
        role.set_anchor(anchor);
        role.set_exclusive_zone(zone);
        role.set_keyboard_interactivity(keyboard);
        self.client.layer_configures.clear();
        root.commit();
        self.sync();
        let (serial, w, h) = *self.client.layer_configures.last().unwrap();
        role.ack_configure(serial);
        let viewport = self
            .client
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&root, &q, ());
        viewport.set_destination(w, h);
        let buffer = self
            .client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
        root.attach(Some(&buffer), 0, 0);
        root.commit();
        self.sync();
        PanelClient { root, role }
    }
}

#[test]
fn reserved_edges_move_the_client_and_unmapping_restores_the_original_area() {
    use layer::{Anchor as A, KeyboardInteractivity::None as Passive};
    let mut f = Fixture::with_role(Role::Layer);
    let mut panel = f.server.panel.unwrap();
    let base = panel.client_area(false);
    let a = f.panel_client(
        layer_shell::Layer::Top,
        A::Top | A::Left | A::Right,
        (0, 60),
        60,
        Passive,
    );
    let b = f.panel_client(
        layer_shell::Layer::Bottom,
        A::Left | A::Top | A::Bottom,
        (50, 0),
        50,
        Passive,
    );
    f.server.layout_layers(&mut panel);
    assert_eq!(
        panel.client_area(false),
        crate::panel::rect(175, 210, 1265, 2826)
    );
    let layers = f.server.placed_layers();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].origin, (0, 0).into());
    assert_eq!(layers[1].origin, (0, 60).into());
    a.root.attach(None, 0, 0);
    a.root.commit();
    b.role.destroy();
    f.sync();
    f.server.layout_layers(&mut panel);
    assert_eq!(panel.client_area(false), base);
    assert!(f.server.placed_layers().is_empty());
    f.client.layer_configures.clear();
    a.root.commit();
    f.sync();
    assert_eq!(
        f.client.layer_configures.len(),
        1,
        "remap needs a fresh configure"
    );
    assert!(f.server.placed_layers().is_empty());
}

impl Fixture {
    fn sync_layers(&mut self) {
        self.server.sync_layer_focus(&mut self.input, 1);
        self.sync();
    }
}

#[test]
fn on_demand_focus_follows_the_press_without_cancelling_it() {
    use layer::{Anchor as A, KeyboardInteractivity::OnDemand};
    let mut f = Fixture::with_role(Role::Layer);
    f.map_fullscreen();
    let panel = f.panel_client(
        layer_shell::Layer::Top,
        A::Left | A::Top,
        (180, 200),
        0,
        OnDemand,
    );
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.sync_layers();
    assert!(f.input.layer_focus.is_none());
    f.client.keys.clear();
    let slot = Some(0).into();
    f.send(1, Touch::Down(slot, [0.01, 0.12]));
    f.sync_layers();
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down {surface,..}) if surface == &panel.root)
    );
    assert!(
        f.client
            .keys
            .iter()
            .any(|e| matches!(e, wl_keyboard::Event::Enter{surface,..} if surface==&panel.root))
    );
    assert_eq!(f.server.client_contacts(), 1);
    // An edge swipe on a keyboard or system panel is never app Back.
    f.send(2, Touch::Motion(slot, [0.24, 0.12]));
    f.send(3, Touch::Up(slot));
    assert!(
        !f.client
            .touch
            .iter()
            .any(|e| matches!(e, wl_touch::Event::Cancel))
    );
    f.send(4, Touch::Down(slot, [0.8, 0.5]));
    f.sync_layers();
    assert!(f.input.layer_focus.is_none());
    assert_eq!(f.server.client_contacts(), 1);
    assert_eq!(
        f.server.seat_handle.get_keyboard().unwrap().current_focus(),
        f.server.active
    );
}

#[test]
fn exclusive_focus_waits_for_presentation_and_yields_to_the_shell() {
    use layer::{Anchor as A, KeyboardInteractivity::*};
    let mut f = Fixture::with_role(Role::Layer);
    f.map_fullscreen();
    let first = f.submit();
    assert!(f.server.frames.borrow_mut().complete(first));
    let active = f.server.active.clone();
    let panel = f.panel_client(
        layer_shell::Layer::Overlay,
        A::Top | A::Left | A::Right,
        (0, 100),
        0,
        Exclusive,
    );
    let next = f.submit();
    f.sync_layers();
    assert!(f.input.layer_focus.is_none());
    assert!(f.server.frames.borrow_mut().complete(next));
    f.sync_layers();
    assert!(f.input.layer_focus.is_some());
    assert_eq!(f.server.active, active);
    f.input.shade.open(f.start);
    f.sync_layers();
    assert!(
        f.server
            .seat_handle
            .get_keyboard()
            .unwrap()
            .current_focus()
            .is_none()
    );
    f.input.shade = Default::default();
    f.sync_layers();
    assert!(f.input.layer_focus.is_some());
    panel.role.set_keyboard_interactivity(None);
    panel.root.commit();
    f.sync();
    f.sync_layers();
    assert!(f.input.layer_focus.is_none());
    assert_eq!(
        f.server.seat_handle.get_keyboard().unwrap().current_focus(),
        active
    );
}

#[test]
fn passive_keyboard_receives_touches_over_the_open_drawer_but_never_keys() {
    use layer::Anchor as A;
    let mut f = Fixture::with_role(Role::Keyboard);
    f.map_fullscreen();
    let panel = f.panel_client(
        layer_shell::Layer::Overlay,
        A::Left | A::Right | A::Bottom,
        (0, 200),
        0,
        layer::KeyboardInteractivity::None,
    );
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.show_keyboard();
    let mut area = f.server.panel.unwrap();
    f.server.layout_layers(&mut area);
    f.input.drawer.open(f.start);
    f.input.drawer.tick(f.start + Duration::from_secs(2));
    let panel_geometry = f.server.panel.unwrap();
    let layout = crate::layout::ShellFrame::new(
        &f.input,
        panel_geometry,
        Atlas::new(&panel_geometry),
        0,
        0,
        0,
        false,
    );
    let scene = SceneSnapshot::build(layout, f.server.dialogs(), f.server.placed_layers());
    let frame = f.server.frames.borrow_mut().begin(Rc::new(scene));
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.send(5, Touch::Down(Some(0).into(), [0.25, 0.90]));
    f.sync_layers();
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down {surface,..}) if surface == &panel.root)
    );
    assert!(f.input.layer_focus.is_none());
}

#[test]
fn an_unmapped_layer_cannot_receive_another_press_or_pass_it_through() {
    use layer::Anchor as A;
    let mut f = Fixture::with_role(Role::Layer);
    f.map_fullscreen();
    let panel = f.panel_client(
        layer_shell::Layer::Overlay,
        A::Left | A::Top,
        (180, 200),
        0,
        layer::KeyboardInteractivity::None,
    );
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    panel.root.attach(None, 0, 0);
    panel.root.commit();
    f.sync();
    f.send(4, Touch::Down(Some(0).into(), [0.19, 0.12]));
    assert!(f.client.touch.is_empty());
    assert_eq!(f.server.client_contacts(), 0);
}
