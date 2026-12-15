use super::*;

struct PanelClient {
    root: wl_surface::WlSurface,
    role: layer::ZwlrLayerSurfaceV1,
}

impl Fixture {
    fn panel_client(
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
