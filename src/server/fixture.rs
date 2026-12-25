//! Run the production Wayland server without EGL, a compositor socket or a seat device.
use super::{Role, Server};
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
    rc::Rc,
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

use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer,
};

#[derive(Default)]
struct Client {
    clipboard: clipboard::Clipboard,
    /// xdg_wm_base pings, which this client leaves without an answer.
    pings: Vec<u32>,
    globals: Vec<String>,
    presentation: Option<frames::Manager>,
    power: Option<power::Manager>,
    lit: Vec<bool>,
    subcompositor: Option<wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    presented: Vec<(u32, bool)>,
    callbacks: Vec<u32>,
    dialogs: Option<dialogs::Manager>,
    activation: Option<activation::Manager>,
    token: Option<String>,
    seat: Option<wl_seat::WlSeat>,
    popups: Vec<wayland_protocols::xdg::shell::client::xdg_popup::Event>,
    lock_manager: Option<locking::Manager>,
    locked: bool,
    lock_configures: usize,
    output: Option<wayland_client::protocol::wl_output::WlOutput>,
    // The current wl_output mode and scale, and the preferred surface scale
    // in 120ths, as a client learns them.
    mode: Option<(i32, i32)>,
    output_scale: i32,
    preferred: u32,
    scales: Option<resolution::Manager>,
    outputs: Option<resolution::Outputs>,
    logical: Option<(i32, i32)>,
    contexts: Option<access::Manager>,
    compositor: Option<wl_compositor::WlCompositor>,
    layers: Option<layer_shell::ZwlrLayerShellV1>,
    /// Bound with both versions
    fields: Option<[keyboard::Fields; 2]>,
    panels: Option<keyboard::Panels>,
    dismissals: Vec<u32>,
    insets: Option<keyboard::insets::Manager>,
    /// By the number of the window
    covered: Vec<(u32, u32)>,
    bars: Vec<(u32, u32)>,
    methods: Option<keyboard::Methods>,
    layer_configures: Vec<(u32, i32, i32)>,
    synced: bool,
    serials: Vec<u32>,
    size: (i32, i32),
    maximized: bool,
    suspended: Vec<bool>,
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

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        s: &mut Self,
        _: &xdg_wm_base::XdgWmBase,
        e: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            s.pings.push(serial);
        }
    }
}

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
            s.globals.push(interface.clone());
            match interface.as_str() {
                "wl_data_device_manager" => s.clipboard.manager = Some(r.bind(name, 3, q, ())),
                "wp_presentation" => s.presentation = Some(r.bind(name, 1, q, ())),
                "zwlr_output_power_manager_v1" => s.power = Some(r.bind(name, 1, q, ())),
                "wl_subcompositor" => s.subcompositor = Some(r.bind(name, 1, q, ())),
                "xdg_wm_dialog_v1" => s.dialogs = Some(r.bind(name, 1, q, ())),
                "xdg_activation_v1" => s.activation = Some(r.bind(name, 1, q, ())),
                "ext_session_lock_manager_v1" => s.lock_manager = Some(r.bind(name, 1, q, ())),
                "wl_output" => s.output = Some(r.bind(name, 2, q, ())),
                "wp_fractional_scale_manager_v1" => s.scales = Some(r.bind(name, 1, q, ())),
                "zxdg_output_manager_v1" => s.outputs = Some(r.bind(name, 1, q, ())),
                "wp_security_context_manager_v1" => s.contexts = Some(r.bind(name, 1, q, ())),
                "wl_compositor" => {
                    let compositor = r.bind::<wl_compositor::WlCompositor, _, _>(name, 1, q, ());
                    s.surface = Some(compositor.create_surface(q, ()));
                    s.compositor = Some(compositor);
                }
                "zwlr_layer_shell_v1" => s.layers = Some(r.bind(name, 4, q, ())),
                "zwp_text_input_manager_v3" => {
                    s.fields = Some([1, 2].map(|version| r.bind(name, version, q, ())));
                }
                "denial_text_input_panel_manager_v1" => s.panels = Some(r.bind(name, 2, q, ())),
                "denial_insets_manager_v1" => s.insets = Some(r.bind(name, 3, q, ())),
                "zwp_input_method_manager_v2" => s.methods = Some(r.bind(name, 1, q, ())),
                "wl_seat" => {
                    let seat = r.bind::<wl_seat::WlSeat, _, _>(name, 1, q, ());
                    seat.get_touch(q, ());
                    seat.get_keyboard(q, ());
                    s.seat = Some(seat);
                }
                "xdg_wm_base" => s.wm = Some(r.bind(name, 6, q, ())),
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
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = e
        {
            s.maximized = states
                .as_chunks::<4>()
                .0
                .contains(&(xdg_toplevel::State::Maximized as u32).to_ne_bytes());
            s.suspended.push(
                states
                    .as_chunks::<4>()
                    .0
                    .contains(&(xdg_toplevel::State::Suspended as u32).to_ne_bytes()),
            );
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
        Self::with_role(Role::Desktop)
    }

    fn with_role(role: Role) -> Self {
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
        output.create_global::<Server>(&dh);
        server.output = Some(output);
        server.configure_work_area(&panel);
        let mut input = ShellState::new(false);
        input.frames = Some(server.frames.clone());
        input.lock = server.lock.view();
        input.configure_geometry(&panel, Atlas::new(&panel));
        server.enable_session_lock();
        smithay::wayland::presentation::PresentationState::new::<Server>(
            &dh,
            smithay::utils::Clock::<smithay::utils::Monotonic>::new().id() as u32,
        );
        let conn = Connection::from_socket(role.socket(&mut dh).unwrap()).unwrap();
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
        assert!(
            self.server
                .layout_ready(&self.input, &mut Default::default(), self.start)
        );
        let active = self.input.wm.active().unwrap().surface().unwrap();
        assert!(self.server.layout.fullscreen(active));
        self.compose(true)
    }

    fn compose(&mut self, fullscreen: bool) -> FrameId {
        let plan = self.input.focus_plan(self.server.dialogs(), None);
        self.server.apply_focus(&plan, 0);
        let scene = SceneSnapshot::build(
            crate::layout::ShellFrame::new(
                &self.input,
                self.server.panel.unwrap(),
                Atlas::new(&self.server.panel.unwrap()),
                0,
                0,
                0,
                fullscreen,
            ),
            self.server.dialogs(),
            self.server.placed_layers(),
        )
        .inspect_with(&self.input);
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
    let plan = f.input.focus_plan(f.server.dialogs(), None);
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
            .focus_plan(f.server.dialogs(), None)
            .keyboard
            .is_none()
    );
    f.input.shade.tick(f.start + Duration::from_secs(2));
    let plan = f.input.focus_plan(f.server.dialogs(), None);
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
    f.input.notices.banner = Some((crate::notifications::NoticeId(42), Default::default()));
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
        [crate::input::ShellEvent::Notice(crate::notifications::Request::At(_, crate::notifications::Action::Invoke(crate::notifications::NoticeId(42),key)))] if key == "default"
    ));
    f.input.router.events.clear();
    // Do not click either the replacement banner or the client behind it.
    f.input.notices.banner = Some((crate::notifications::NoticeId(43), Default::default()));
    let _next = f.submit();
    f.send(5, Touch::Down(slot, point));
    f.send(6, Touch::Up(slot));
    assert!(f.input.router.events.is_empty());
    assert!(f.client.touch.is_empty());
}

delegate_noop!(Client: ignore layer_shell::ZwlrLayerShellV1);
impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &layer::ZwlrLayerSurfaceV1,
        e: layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let layer::Event::Configure {
            serial,
            width,
            height,
        } = e
        {
            s.layer_configures
                .push((serial, width as i32, height as i32));
        }
    }
}

impl Fixture {
    fn show_keyboard(&mut self) {
        self.server.toggle_keyboard();
        self.server.refresh_keyboard(Instant::now());
    }
    fn layout_ready(&mut self, ms: u64) -> bool {
        self.server.layout_ready(
            &self.input,
            &mut Default::default(),
            self.start + Duration::from_millis(ms),
        )
    }
    fn commit_top(&mut self, serial: u32) {
        self.client.role.as_ref().unwrap().ack_configure(serial);
        self.client.surface.as_ref().unwrap().commit();
        self.sync();
    }
}

#[test]
fn fullscreen_reversal_waits_for_the_latest_committed_serial() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let shown = f.submit();
    assert!(f.server.frames.borrow_mut().complete(shown));
    let root = f.server.active.clone().unwrap();
    let top = f.client.top.clone().unwrap();
    top.unset_fullscreen();
    f.sync();
    let old = *f.client.serials.last().unwrap();
    assert!(!f.layout_ready(0));
    assert!(f.server.layout.fullscreen(&root));
    top.set_fullscreen(None);
    f.sync();
    let new = *f.client.serials.last().unwrap();
    assert_ne!(old, new);
    f.commit_top(old);
    assert!(!f.layout_ready(50));
    f.client.role.as_ref().unwrap().ack_configure(new);
    f.sync();
    assert!(!f.layout_ready(60));
    f.client.surface.as_ref().unwrap().commit();
    f.sync();
    assert!(f.layout_ready(70));
    assert!(f.server.layout.fullscreen(&root));
    assert_eq!(f.server.frames.borrow().shown_id(), Some(shown));
    top.unset_fullscreen();
    f.sync();
    assert!(!f.layout_ready(80));
    f.commit_top(*f.client.serials.last().unwrap());
    assert!(f.layout_ready(90));
    assert!(!f.server.layout.fullscreen(&root));
}

#[test]
fn rotation_waits_for_keyboard_and_application_commits() {
    let mut f = Fixture::with_role(Role::Keyboard);
    f.map_fullscreen();
    let frame = f.submit();
    assert!(f.server.frames.borrow_mut().complete(frame));
    f.show_keyboard();
    let q = f.queue.handle();
    let surface = f.client.compositor.as_ref().unwrap().create_surface(&q, ());
    let keyboard = f.client.layers.as_ref().unwrap().get_layer_surface(
        &surface,
        None,
        layer_shell::Layer::Overlay,
        "keyboard".into(),
        &q,
        (),
    );
    keyboard.set_anchor(layer::Anchor::Bottom | layer::Anchor::Left | layer::Anchor::Right);
    keyboard.set_size(0, 100);
    keyboard.set_exclusive_zone(100);
    surface.commit();
    f.sync();
    let (serial, w, h) = *f.client.layer_configures.last().unwrap();
    keyboard.ack_configure(serial);
    let viewport = f
        .client
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&surface, &q, ());
    viewport.set_destination(w, h);
    let buffer =
        f.client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    f.sync();
    let output = f.server.output.clone().unwrap();
    let mut portrait = f.server.panel.unwrap();
    f.server.layout_layers(&mut portrait);
    assert!(portrait.keyboard > 0);
    f.server.configure_work_area(&portrait);
    f.sync();
    assert!(!f.layout_ready(0));
    f.commit_top(*f.client.serials.last().unwrap());
    assert!(f.layout_ready(10));

    let mut landscape = Panel::new((3120, 1440).into(), Rotation::Right, true);
    output.change_current_state(None, Some(Rotation::Right.transform()), None, None);
    f.server.layout_layers(&mut landscape);
    f.server.configure_work_area(&landscape);
    f.sync();
    let (next, width, height) = *f.client.layer_configures.last().unwrap();
    assert_ne!(next, serial);
    assert_ne!(width, w);
    f.commit_top(*f.client.serials.last().unwrap());
    assert!(!f.layout_ready(20));
    keyboard.ack_configure(next);
    f.sync();
    f.server.layout_layers(&mut landscape);
    assert!(!f.layout_ready(40));
    viewport.set_destination(width, height);
    surface.commit();
    f.sync();
    f.server.layout_layers(&mut landscape);
    assert!(f.layout_ready(50));
}

mod access;
mod activation;
mod locking;

mod lifecycle;

mod dialogs;
mod keyboard;
mod layers;
mod popups;
mod power;

mod clipboard;
mod frames;
mod hung;

mod resolution;
