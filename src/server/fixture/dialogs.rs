use super::*;
use wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};

pub(super) type Manager = XdgWmDialogV1;
delegate_noop!(Client: ignore XdgWmDialogV1);
delegate_noop!(Client: ignore XdgDialogV1);

struct Dialog {
    root: wl_surface::WlSurface,
    top: xdg_toplevel::XdgToplevel,
    dialog: XdgDialogV1,
}

#[test]
fn a_dialog_and_its_parent_suspend_together() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let _dialog = f.dialog(false);
    let id = f.submit();
    assert!(f.server.frames.borrow_mut().complete(id));
    f.publish_visibility();
    f.client.suspended.clear();
    f.input.toggle_screen_power();
    f.publish_visibility();
    assert_eq!(f.client.suspended, [true, true]);
    f.input.toggle_screen_power();
    f.publish_visibility();
    assert_eq!(f.client.suspended, [true, true, false, false]);
}

impl Fixture {
    fn dialog(&mut self, modal: bool) -> Dialog {
        self.sync();
        self.client.serials.clear();
        let q = self.queue.handle();
        let root = self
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
            .get_xdg_surface(&root, &q, ());
        let top = role.get_toplevel(&q, ());
        top.set_parent(self.client.top.as_ref());
        let dialog = self
            .client
            .dialogs
            .as_ref()
            .unwrap()
            .get_xdg_dialog(&top, &q, ());
        if modal {
            dialog.set_modal();
        }
        root.commit();
        self.sync();
        role.ack_configure(*self.client.serials.last().unwrap());
        let viewport = self
            .client
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&root, &q, ());
        viewport.set_destination(120, 80);
        let buffer = self
            .client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
        root.attach(Some(&buffer), 0, 0);
        root.commit();
        self.sync();
        Dialog { root, top, dialog }
    }

    fn tap_surface(&mut self, point: [f64; 2]) -> Option<wl_surface::WlSurface> {
        self.client.touch.clear();
        let slot = Some(0).into();
        self.send(10, Touch::Down(slot, point));
        self.send(15, Touch::Up(slot));
        self.client.touch.iter().find_map(|e| match e {
            wl_touch::Event::Down { surface, .. } => Some(surface.clone()),
            _ => None,
        })
    }
}

#[test]
fn modal_grants_wait_for_display_and_do_not_leak_to_siblings_or_parent() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let first = f.submit();
    assert!(f.server.frames.borrow_mut().complete(first));
    let task = f.input.wm.active().unwrap().id;
    let modal = f.dialog(true);
    let sibling = f.dialog(false);
    let frame = f.submit();
    assert_eq!(f.input.wm.tasks().len(), 1);
    assert_eq!(f.input.wm.active().unwrap().id, task);
    assert_eq!(f.tap_surface([0.5, 0.5]), None);
    assert!(f.server.frames.borrow_mut().complete(frame));
    assert_eq!(f.tap_surface([0.5, 0.5]), Some(modal.root.clone()));
    assert_eq!(f.tap_surface([0.25, 0.25]), None);
    assert!(
        f.client
            .keys
            .iter()
            .any(|e| matches!(e, wl_keyboard::Event::Enter{surface,..} if surface==&modal.root))
    );
    modal.dialog.unset_modal();
    f.sync();
    let next = f.submit();
    assert_eq!(f.tap_surface([0.25, 0.25]), None);
    assert!(f.server.frames.borrow_mut().complete(next));
    assert_eq!(f.tap_surface([0.5, 0.5]), Some(sibling.root));
    assert_eq!(f.tap_surface([0.25, 0.25]), f.client.surface);
}

#[test]
fn changing_parent_keeps_the_root_task_and_rebuilds_the_transient_group() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let first = f.submit();
    assert!(f.server.frames.borrow_mut().complete(first));
    let task = f.input.wm.active().unwrap().id;
    let child = f.dialog(false);
    f.server.sync_tasks(&mut f.input.wm, false);
    assert_eq!(f.input.wm.tasks().len(), 1);
    child.top.set_parent(None);
    f.sync();
    f.server.sync_tasks(&mut f.input.wm, false);
    assert_eq!(f.input.wm.tasks().len(), 2);
    assert_eq!(f.input.wm.tasks()[0].id, task);
    child.top.set_parent(f.client.top.as_ref());
    f.sync();
    f.server.sync_tasks(&mut f.input.wm, false);
    assert_eq!(f.input.wm.tasks().len(), 1);
    assert_eq!(f.input.wm.tasks()[0].id, task);
}
