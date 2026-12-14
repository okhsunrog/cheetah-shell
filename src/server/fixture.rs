//! Run the production Wayland server without EGL, a compositor socket or a seat device.
use super::{ClientState, Server};
use crate::{
    input::Touch,
    panel::{Panel, Rotation},
    presentation::FrameId,
    shell_ui::Atlas,
    snapshot::SceneSnapshot,
    state::ShellState,
};
use smithay::{
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{calloop::EventLoop, wayland_server::Display},
};
use std::{
    os::unix::net::UnixStream,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_surface,
        wl_touch,
    },
};
use wayland_protocols::{
    wp::{
        single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1 as spb,
        viewporter::client::{wp_viewport, wp_viewporter},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

#[derive(Default)]
struct Client {
    synced: bool,
    serials: Vec<u32>,
    size: (i32, i32),
    touch: Vec<wl_touch::Event>,
    keys: Vec<wl_keyboard::Event>,
    surface: Option<wl_surface::WlSurface>,
    role: Option<xdg_surface::XdgSurface>,
    top: Option<xdg_toplevel::XdgToplevel>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    buffers: Option<spb::WpSinglePixelBufferManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
}
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_seat::WlSeat);
delegate_noop!(Client: ignore wp_viewport::WpViewport);
delegate_noop!(Client: ignore wp_viewporter::WpViewporter);
delegate_noop!(Client: ignore spb::WpSinglePixelBufferManagerV1);
delegate_noop!(Client: ignore xdg_wm_base::XdgWmBase);

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        s: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = e
        {
            match interface.as_str() {
                "wl_compositor" => {
                    s.surface = Some(
                        r.bind::<wl_compositor::WlCompositor, _, _>(name, 1, q, ())
                            .create_surface(q, ()),
                    )
                }
                "wl_seat" => {
                    let seat = r.bind::<wl_seat::WlSeat, _, _>(name, 1, q, ());
                    seat.get_touch(q, ());
                    seat.get_keyboard(q, ());
                }
                "xdg_wm_base" => s.wm = Some(r.bind(name, 1, q, ())),
                "wp_viewporter" => s.viewporter = Some(r.bind(name, 1, q, ())),
                "wp_single_pixel_buffer_manager_v1" => s.buffers = Some(r.bind(name, 1, q, ())),
                _ => {}
            }
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.synced = true;
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        e: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.keys.push(e);
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_touch::WlTouch,
        e: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.touch.push(e);
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        s: &mut Self,
        _: &xdg_surface::XdgSurface,
        e: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.serials.push(serial);
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        e: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = e {
            s.size = (width, height);
        }
    }
}

struct Fixture {
    display: Display<Server>,
    server: Server,
    events: EventLoop<'static, Server>,
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    input: ShellState,
    start: Instant,
}
impl Fixture {
    fn new() -> Self {
        let display = Display::new().unwrap();
        let mut dh = display.handle();
        let events = EventLoop::try_new().unwrap();
        let mut server = Server::new(&dh, None, events.handle(), None, Default::default()).unwrap();
        let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let output = Output::new(
            "virtual".into(),
            PhysicalProperties {
                size: (71, 155).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "Pixel".into(),
            },
        );
        output.change_current_state(
            Some(Mode {
                size: panel.output_size,
                refresh: 120_000,
            }),
            None,
            Some(Scale::Fractional(panel.pixels_per_logical)),
            None,
        );
        server.output = Some(output);
        server.configure_work_area(&panel);
        let mut input = ShellState::new(false);
        input.frames = Some(server.frames.clone());
        input.configure_geometry(&panel, Atlas::new(&panel));
        let (a, b) = UnixStream::pair().unwrap();
        dh.insert_client(a, Arc::new(ClientState::default()))
            .unwrap();
        let conn = Connection::from_socket(b).unwrap();
        let queue = conn.new_event_queue();
        let q = queue.handle();
        conn.display().get_registry(&q, ());
        let mut f = Self {
            display,
            server,
            events,
            conn,
            queue,
            client: Client::default(),
            input,
            start: Instant::now(),
        };
        f.sync();
        let client = &mut f.client;
        let role =
            client
                .wm
                .as_ref()
                .unwrap()
                .get_xdg_surface(client.surface.as_ref().unwrap(), &q, ());
        let top = role.get_toplevel(&q, ());
        top.set_app_id("org.cheetah.Probe".into());
        client.top = Some(top);
        client.role = Some(role);
        f
    }

    fn sync(&mut self) {
        self.client.synced = false;
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        self.display.dispatch_clients(&mut self.server).unwrap();
        self.events
            .dispatch(Duration::ZERO, &mut self.server)
            .unwrap();
        self.display.flush_clients().unwrap();
        // Nonblocking reads, bounded even when a server regression loses the callback.
        for _ in 0..16 {
            if let Some(read) = self.conn.prepare_read() {
                read.read().unwrap();
            }
            self.queue.dispatch_pending(&mut self.client).unwrap();
            if self.client.synced {
                return;
            }
        }
        panic!("missing wl_display.sync");
    }

    fn map_fullscreen(&mut self) {
        self.client.top.as_ref().unwrap().set_fullscreen(None);
        let surface = self.client.surface.clone().unwrap();
        surface.commit();
        self.sync();
        let c = &self.client;
        let q = self.queue.handle();
        c.role
            .as_ref()
            .unwrap()
            .ack_configure(*c.serials.last().unwrap());
        let viewport = c
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&surface, &q, ());
        viewport.set_destination(c.size.0, c.size.1);
        let buffer = c
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.sync();
    }

    fn submit(&mut self) -> FrameId {
        self.server.sync_tasks(&mut self.input.wm, false);
        let active = self.input.wm.active().unwrap().surface().unwrap();
        let plan = self.input.focus_plan(&self.server.dialogs, None);
        self.server.apply_focus(&plan, 0);
        self.input.immersive = self.server.fullscreen.contains(active);
        assert!(self.input.immersive);
        let scene = SceneSnapshot::build(
            &self.input,
            crate::layout::ShellFrame::new(
                &self.input,
                self.server.panel.unwrap(),
                Atlas::new(&self.server.panel.unwrap()),
                0,
                0,
                0,
            ),
            &self.server.dialogs,
            self.server.output.as_ref().unwrap(),
        );
        self.server.frames.borrow_mut().begin(Rc::new(scene))
    }

    fn send(&mut self, ms: u64, sample: Touch) {
        let now = self.start + Duration::from_millis(ms);
        for event in [sample, Touch::Frame] {
            self.input.touch(event, ms * 1000, now);
        }
        for event in self.input.router.client_events.drain(..) {
            self.server.client_event(event, ms as u32);
        }
        self.sync();
    }
}

#[test]
fn configure_follows_initial_commit() {
    let mut f = Fixture::new();
    f.client.top.as_ref().unwrap().set_fullscreen(None);
    f.sync();
    assert!(
        f.client.serials.is_empty(),
        "early configure {:?}",
        f.client.serials
    );
    f.client.surface.as_ref().unwrap().commit();
    f.sync();
    assert_eq!(f.client.serials.len(), 1);
}

#[test]
fn fullscreen_touch_requires_a_displayed_frame() {
    use wl_touch::Event::*;
    let mut f = Fixture::new();
    f.map_fullscreen();
    let rejected = f.submit();
    f.server.frames.borrow_mut().reject(rejected);
    let id = f.submit();
    let first = Some(0).into();
    let second = Some(1).into();
    let search = [1048. / 1440., 73. / 3120.];
    f.send(1, Touch::Down(first, search));
    f.send(2, Touch::Up(first));
    assert!(f.client.touch.is_empty());
    assert!(!f.server.frames.borrow_mut().complete(rejected));
    assert!(f.server.frames.borrow_mut().complete(id));
    f.send(3, Touch::Down(first, search));
    f.send(4, Touch::Down(second, [0.5, 0.5]));
    f.send(5, Touch::Motion(second, [0.6, 0.6]));
    f.send(6, Touch::Cancel);
    f.send(7, Touch::Cancel);
    assert!(
        matches!(
            f.client.touch.as_slice(),
            [
                Down { id: 0, time: 3, .. },
                Frame,
                Down { id: 1, .. },
                Frame,
                Motion { id: 1, .. },
                Frame,
                Cancel
            ]
        ),
        "{:?}",
        f.client.touch
    );
    assert_eq!(f.input.shade.position, 0.);
}

#[test]
fn shade_revokes_keyboard_without_replacing_the_active_task() {
    use smithay::backend::input::KeyState;
    use wl_keyboard::Event::*;
    let mut f = Fixture::new();
    f.map_fullscreen();
    let id = f.submit();
    assert!(f.server.frames.borrow_mut().complete(id));
    f.sync();
    let active = f.server.active.clone();
    assert!(active.is_some());
    assert!(f.client.keys.iter().any(|e| matches!(e, Enter { .. })));
    f.client.keys.clear();

    let send_key = |f: &mut Fixture, state| {
        f.input.forward_key(38u32.into(), state, 5);
        for event in f.input.router.client_events.drain(..) {
            f.server.client_event(event, 5);
        }
        f.sync();
    };
    send_key(&mut f, KeyState::Pressed);
    assert!(
        f.client
            .keys
            .iter()
            .any(|e| matches!(e, Key { key: 30, .. }))
    );
    f.client.keys.clear();

    f.input.shade.open(f.start);
    // A second key arrives before a frame can apply the new focus.
    f.input.forward_key(39u32.into(), KeyState::Pressed, 6);
    f.input.forward_key(39u32.into(), KeyState::Released, 7);
    assert!(f.input.router.client_events.is_empty());
    let plan = f.input.focus_plan(&f.server.dialogs, None);
    f.server.apply_focus(&plan, 8);
    send_key(&mut f, KeyState::Released);
    assert_eq!(f.server.active, active);
    assert!(f.client.keys.iter().any(|e| matches!(e, Leave { .. })));
    assert!(!f.client.keys.iter().any(|e| matches!(e, Key { .. })));
    assert!(
        f.server
            .seat_handle
            .get_keyboard()
            .unwrap()
            .pressed_keys()
            .is_empty()
    );
    f.client.keys.clear();
    f.input.shade.tick(f.start + Duration::from_secs(1));
    f.input.shade.close(f.start + Duration::from_secs(1));
    assert!(
        f.input
            .focus_plan(&f.server.dialogs, None)
            .keyboard
            .is_none()
    );
    f.input.shade.tick(f.start + Duration::from_secs(2));
    let plan = f.input.focus_plan(&f.server.dialogs, None);
    f.server.apply_focus(&plan, 10);
    f.sync();
    assert!(
        f.client
            .keys
            .iter()
            .any(|e| matches!(e,Enter{keys,..} if keys.is_empty()))
    );
}

#[test]
fn navigation_edge_replays_a_touch_tap_but_consumes_a_swipe() {
    use wl_touch::Event::*;
    let mut f = Fixture::new();
    f.map_fullscreen();
    let id = f.submit();
    assert!(f.server.frames.borrow_mut().complete(id));
    let slot = Some(3).into();
    let edge = [0.9, 0.99];
    f.send(11, Touch::Down(slot, edge));
    assert!(f.client.touch.is_empty());
    f.send(54, Touch::Up(slot));
    assert!(
        matches!(
            f.client.touch.as_slice(),
            [
                Down {
                    id: 3,
                    time: 11,
                    ..
                },
                Frame,
                Up {
                    id: 3,
                    time: 54,
                    ..
                },
                Frame
            ]
        ),
        "{:?}",
        f.client.touch
    );
    f.client.touch.clear();
    f.send(100, Touch::Down(slot, edge));
    f.send(180, Touch::Motion(slot, [0.9, 0.6]));
    f.send(200, Touch::Up(slot));
    assert!(f.client.touch.is_empty(), "{:?}", f.client.touch);
}

#[test]
fn a_pending_or_rejected_banner_cannot_steal_touch() {
    use wl_touch::Event::*;
    let mut f = Fixture::new();
    f.map_fullscreen();
    let first = f.submit();
    assert!(f.server.frames.borrow_mut().complete(first));
    f.input.banner = 42;
    let pending = f.submit();
    let slot = Some(0).into();
    let point = [0.5, 0.10];
    f.send(1, Touch::Down(slot, point));
    f.send(2, Touch::Up(slot));
    assert!(matches!(
        f.client.touch.as_slice(),
        [Down { .. }, Frame, Up { .. }, Frame]
    ));
    f.client.touch.clear();
    f.server.frames.borrow_mut().reject(pending);
    let next = f.submit();
    assert!(!f.server.frames.borrow_mut().complete(pending));
    assert!(f.server.frames.borrow_mut().complete(next));
    f.send(3, Touch::Down(slot, point));
    f.send(4, Touch::Up(slot));
    assert!(f.client.touch.is_empty());
    assert!(matches!(
        f.input.router.events.as_slice(),
        [crate::input::ShellEvent::Banner(42, 0)]
    ));
    f.input.router.events.clear();
    // Do not click either the replacement banner or the client behind it.
    f.input.banner = 43;
    let _next = f.submit();
    f.send(5, Touch::Down(slot, point));
    f.send(6, Touch::Up(slot));
    assert!(f.input.router.events.is_empty());
    assert!(f.client.touch.is_empty());
}
