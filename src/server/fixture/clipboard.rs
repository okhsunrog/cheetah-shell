use super::*;
use wayland_client::protocol::{
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
};

#[derive(Default)]
pub(super) struct Clipboard {
    pub manager: Option<WlDataDeviceManager>,
    offered: Vec<String>,
    offer: Option<WlDataOffer>,
}

delegate_noop!(Client: ignore WlDataDeviceManager);
impl Dispatch<WlDataSource, ()> for Client {
    fn event(
        _: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { mime_type, fd } = event {
            use std::io::Write;
            let mut file = std::fs::File::from(fd);
            file.write_all(format!("{mime_type}: copied").as_bytes())
                .unwrap();
        }
    }
}
impl Dispatch<WlDataOffer, ()> for Client {
    fn event(
        s: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            s.clipboard.offered.push(mime_type);
        }
    }
}
impl Dispatch<WlDataDevice, ()> for Client {
    fn event(
        s: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { .. } => s.clipboard.offered.clear(),
            wl_data_device::Event::Selection { id } => s.clipboard.offer = id,
            _ => {}
        }
    }
    wayland_client::event_created_child!(Client, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Fixture {
    fn focus_window(&mut self) {
        let surface = self.server.xdg.toplevel_surfaces()[0].wl_surface().clone();
        let plan = crate::focus::FocusPlan {
            active: Some(surface.clone()),
            keyboard: Some(surface),
        };
        self.server.set_focus(&plan, 0, false);
        self.sync();
    }
}

#[test]
fn a_copy_outlives_the_application_it_came_from() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    f.focus_window();
    let q = f.queue.handle();
    let manager = f.client.clipboard.manager.clone().unwrap();
    let seat = f.client.seat.clone().unwrap();
    let device = manager.get_data_device(&seat, &q, ());
    let source = manager.create_data_source(&q, ());
    source.offer("text/plain".into());
    source.offer("application/x-own".into());
    device.set_selection(Some(&source), 1);
    f.sync();
    f.server.keep_clipboard();
    // Our request reaches the application, its answer the thread.
    f.sync();
    for _ in 0..100 {
        f.sync();
        if f.server.has_copy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(f.server.has_copy());

    // The application leaves. What it said is still there, by the shell.
    drop((manager, seat, device, source));
    let next = Role::Desktop.socket(&mut f.server.dh).unwrap();
    let conn = Connection::from_socket(next).unwrap();
    f.queue = conn.new_event_queue();
    f.conn = conn;
    f.client = Client::default();
    for _ in 0..3 {
        f.sync();
    }
    assert!(f.server.offered_copy().is_none());
    f.server.keep_clipboard();
    let copy = f.server.offered_copy().unwrap();
    let text = b"text/plain: copied".to_vec();
    assert_eq!(copy.as_slice(), [("text/plain".to_string(), text)]);
}
