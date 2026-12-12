//! Exercise Smithay with real wl_touch resources over a private socket pair.
use smithay::{
    delegate_compositor, delegate_seat,
    input::{SeatHandler, SeatState, touch::DownEvent},
    reexports::wayland_server::{
        Client, Display, backend::ClientData, protocol::wl_surface::WlSurface,
    },
    utils::SERIAL_COUNTER,
    wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState},
};
use std::{os::unix::net::UnixStream, sync::Arc};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    protocol::{wl_compositor, wl_registry, wl_seat, wl_surface, wl_touch},
};

struct State {
    compositor: CompositorState,
    seats: SeatState<Self>,
    surface: Option<WlSurface>,
}
#[derive(Default)]
struct Data(CompositorClientState);
impl ClientData for Data {}
impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<Data>().unwrap().0
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        self.surface = Some(surface.clone())
    }
    fn commit(&mut self, _: &WlSurface) {}
}
impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }
}
delegate_seat!(State);
delegate_compositor!(State);

#[derive(Default)]
struct Probe(Vec<&'static str>);
delegate_noop!(Probe: ignore wl_compositor::WlCompositor);
delegate_noop!(Probe: ignore wl_surface::WlSurface);
delegate_noop!(Probe: ignore wl_seat::WlSeat);
impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    registry
                        .bind::<wl_compositor::WlCompositor, _, _>(name, 1, q, ())
                        .create_surface(q, ());
                }
                "wl_seat" => {
                    registry
                        .bind::<wl_seat::WlSeat, _, _>(name, 1, q, ())
                        .get_touch(q, ());
                }
                _ => {}
            }
        }
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        probe.0.push(match event {
            wl_touch::Event::Down { .. } => "down",
            wl_touch::Event::Frame => "frame",
            wl_touch::Event::Cancel => "cancel",
            _ => "unexpected",
        });
    }
}

#[test]
fn cancel_after_frame_ends_both_contacts_once() {
    let mut display = Display::<State>::new().unwrap();
    let mut dh = display.handle();
    let mut state = State {
        compositor: CompositorState::new::<State>(&dh),
        seats: SeatState::new(),
        surface: None,
    };
    let mut seat = state.seats.new_wl_seat(&dh, "probe");
    let touch = seat.add_touch();
    let (server, client) = UnixStream::pair().unwrap();
    dh.insert_client(server, Arc::new(Data::default())).unwrap();
    let conn = Connection::from_socket(client).unwrap();
    let mut queue = conn.new_event_queue::<Probe>();
    let mut probe = Probe::default();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    conn.flush().unwrap();
    display.dispatch_clients(&mut state).unwrap();
    display.flush_clients().unwrap();
    conn.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(&mut probe).unwrap();
    conn.flush().unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let surface = state.surface.clone().unwrap();
    for i in [0, 1] {
        touch.down(
            &mut state,
            Some((surface.clone(), (0., 0.).into())),
            &DownEvent {
                slot: Some(i).into(),
                location: (1., 1.).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 1,
            },
        );
    }
    touch.frame(&mut state);
    touch.cancel(&mut state);
    touch.cancel(&mut state);
    display.flush_clients().unwrap();
    conn.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(&mut probe).unwrap();
    assert_eq!(probe.0, ["down", "down", "frame", "cancel"]);
}
