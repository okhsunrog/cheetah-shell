mod clients;
use clients::{ClientState, Role};
use crate::wm::{WindowId,WindowManager};
use crate::{input::ClientEvent, snapshot::Coordinates};
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        egl::EGLDevice,
        renderer::{ImportDma, gles::GlesRenderer, utils::on_commit_buffer_handler},
    },
    delegate_compositor, delegate_fractional_scale, delegate_xdg_decoration, delegate_data_device, delegate_dmabuf, delegate_seat, delegate_shm,
    delegate_viewporter, delegate_xdg_shell,
    desktop::utils::bbox_from_surface_tree,
    input::{
        Seat, SeatHandler, SeatState,
        pointer::{ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle},
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Client, DisplayHandle, Resource,
            protocol::{wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface},
        },
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
        },
        shm::{ShmHandler, ShmState},
        viewporter::ViewporterState,
    },
};
use smithay::wayland::{
    compositor::{with_states, send_surface_state, SurfaceData},
    fractional_scale::{with_fractional_scale, FractionalScaleManagerState, FractionalScaleHandler},
    shell::xdg::{SurfaceCachedState, decoration::{XdgDecorationHandler, XdgDecorationState}},
};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::utils::{Logical, Rectangle, Size, Transform};
use crate::panel::Panel;
use std::os::unix::fs::MetadataExt;
#[derive(Default)]
struct EdgeToEdge(std::cell::Cell<bool>);
pub fn edge_to_edge(surface: &WlSurface) -> bool {
    smithay::wayland::compositor::with_states(surface, |state| {
        state
            .data_map
            .get::<EdgeToEdge>()
            .is_some_and(|flag| flag.0.get())
    })
}
pub fn window_geometry(surface: &WlSurface) -> Rectangle<i32, Logical> {
    let bbox = bbox_from_surface_tree(surface, (0, 0));
    with_states(surface, |state| {
        state
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    })
    .and_then(|geo| geo.intersection(bbox))
    .unwrap_or(bbox)
}

/// Transient toplevels share their parent's card. Origins are relative to the
/// root window geometry, so the same positions drive composition and input.
pub type Dialogs = std::collections::HashMap<WlSurface, Vec<WlSurface>>;
pub fn window_stack(
    root: &WlSurface,
    dialogs: &Dialogs,
) -> Vec<(WlSurface, smithay::utils::Point<i32, Logical>)> {
    let area = window_geometry(root);
    let mut stack = Vec::new();
    if let Some(children) = dialogs.get(root) {
        for child in children.iter().rev() {
            let g = window_geometry(child);
            let xy = (
                (area.size.w - g.size.w) / 2 - g.loc.x,
                (area.size.h - g.size.h) / 2 - g.loc.y,
            );
            stack.push((child.clone(), xy.into()));
        }
    }
    stack.push((root.clone(), (0 - area.loc.x, 0 - area.loc.y).into()));
    stack
}

fn send_scale(surface: &WlSurface, data: &SurfaceData, scale: f64) {
    send_surface_state(
        surface,
        data,
        scale.ceil().max(1.) as i32,
        Transform::Normal,
    );
    with_fractional_scale(data, |fractional| fractional.set_preferred_scale(scale));
}
type InputPoint = smithay::utils::Point<f64, Logical>;
type PixelPoint = smithay::utils::Point<f64, smithay::utils::Physical>;
type Focus = (WlSurface, InputPoint);

struct TouchRoute {
    coords: Coordinates,
    focus: Focus,
    slots: Vec<smithay::backend::input::TouchSlot>,
}

pub struct Server {
    pub output: Option<smithay::output::Output>,
    pub layers: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    pub popups: smithay::desktop::PopupManager,
    protocol_loop: smithay::reexports::calloop::LoopHandle<'static, Self>,
    edge_apps: std::collections::HashSet<String>,
    compositor: CompositorState,
    shm: ShmState,
    seat: SeatState<Self>,
    pub seat_handle: Seat<Self>,
    data_device: DataDeviceState,
    dmabuf: DmabufState,
    feedback: Option<(
        smithay::wayland::dmabuf::DmabufFeedback,
        smithay::wayland::dmabuf::DmabufFeedback,
    )>,
    imports: Vec<(Dmabuf, ImportNotifier)>,
    pointer: PointerHandle<Self>,
    xdg: XdgShellState,
    pub foreign: smithay::wayland::xdg_foreign::XdgForeignState,
    pub active: Option<WlSurface>,
    pub editor_surface: Option<WlSurface>,
    pub layout: crate::layout_transaction::LayoutTransaction<WlSurface>,
    pub dialogs: Dialogs,
    mapped: std::collections::HashMap<WlSurface, WindowId>,
    next_window: u64,
    topology_changed: bool,
    focus: Option<WlSurface>,
    popup_grab: Option<smithay::desktop::PopupGrab<Self>>,
    pub idle: smithay::wayland::idle_notify::IdleNotifierState<Self>,
    pub inhibitors: Vec<WlSurface>,
    pub primary: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    pub activation: smithay::wayland::xdg_activation::XdgActivationState,
    pub activation_target: Option<WlSurface>,
    pub panel: Option<Panel>,
    frames: crate::presentation::DisplayedScene,
    touch_route: Option<TouchRoute>,
    pub lock: crate::lock::Lock,
    pub lock_manager: Option<smithay::wayland::session_lock::SessionLockManagerState>,
    dh: DisplayHandle,
    pub requests: crate::scheduler::Requests,
}
impl Server {
    pub fn new(
        dh: &DisplayHandle,
        renderer: Option<&GlesRenderer>,
        timers: smithay::reexports::calloop::LoopHandle<'static, Self>,
        scanout: Option<(u64, smithay::backend::allocator::format::FormatSet)>,
        frames: crate::presentation::DisplayedScene,
    ) -> anyhow::Result<Self> {
        let mut seat = SeatState::new();
        let mut seat_handle = seat.new_wl_seat(dh, "seat0");
        smithay::wayland::security_context::SecurityContextState::new::<Self, _>(dh, Role::desktop);
        smithay::wayland::input_method::InputMethodManagerState::new::<Self, _>(dh, Role::keyboard);
        smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Self, _>(
            dh,
            Role::keyboard,
        );
        smithay::wayland::text_input::TextInputManagerState::new::<Self>(dh);
        smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(dh);
        smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<Self>(dh);
        smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Self>(dh);
        let pointer = seat_handle.add_pointer();
        seat_handle.add_touch();
        seat_handle.add_keyboard(Default::default(), 400, 25)?;
        FractionalScaleManagerState::new::<Self>(dh);
        XdgDecorationState::new::<Self>(dh);
        ViewporterState::new::<Self>(dh);
        let mut dmabuf = DmabufState::new();
        let mut surface_feedback = None;
        if let Some(renderer) = renderer {
            let formats = renderer.dmabuf_formats();
            if formats.iter().next().is_some() {
                let device = EGLDevice::device_for_display(renderer.egl_context().display())
                    .and_then(|gpu| gpu.render_device_path().or_else(|_| gpu.drm_device_path()))
                    .ok()
                    .and_then(|path| std::fs::metadata(path).ok());
                if let Some(device) = device {
                    let feedback =
                        DmabufFeedbackBuilder::new(device.rdev(), formats.clone()).build()?;
                    if let Some((kms, plane)) = scanout {
                        use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
                        let compatible = formats.intersection(&plane).copied().filter(|f| {
                            f.modifier != smithay::backend::allocator::Modifier::Invalid
                        });
                        let direct = DmabufFeedbackBuilder::new(device.rdev(), formats.clone())
                            .add_preference_tranche(kms, Some(TrancheFlags::Scanout), compatible)
                            .build()?;
                        surface_feedback = Some((feedback.clone(), direct));
                    }
                    dmabuf.create_global_with_default_feedback::<Self>(dh, &feedback);
                } else {
                    dmabuf.create_global::<Self>(dh, formats);
                }
            }
        }
        Ok(Self {
            protocol_loop: timers.clone(),
            output: None,
            layers: smithay::wayland::shell::wlr_layer::WlrLayerShellState::new_with_filter::<
                Self,
                _,
            >(dh, Role::layers),
            popups: Default::default(),
            compositor: CompositorState::new_v6::<Self>(dh),
            shm: ShmState::new::<Self>(dh, vec![]),
            xdg: XdgShellState::new_with_capabilities::<Self>(
                dh,
                [
                    xdg_toplevel::WmCapabilities::Fullscreen,
                    xdg_toplevel::WmCapabilities::Maximize,
                ],
            ),
            foreign: smithay::wayland::xdg_foreign::XdgForeignState::new::<Self>(dh),
            seat,
            seat_handle,
            data_device: DataDeviceState::new::<Self>(dh),
            dmabuf,
            feedback: surface_feedback,
            imports: Vec::new(),
            pointer,
            active: None,
            editor_surface: None,
            layout: Default::default(),
            dialogs: Default::default(),
            mapped: Default::default(),
            next_window: 1,
            topology_changed: false,
            focus: None,
            popup_grab: None,
            idle: smithay::wayland::idle_notify::IdleNotifierState::new(dh, timers),
            inhibitors: vec![],
            primary: smithay::wayland::selection::primary_selection::PrimarySelectionState::new::<
                Self,
            >(dh),
            activation: smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(dh),
            activation_target: None,
            panel: None,
            frames,
            touch_route: None,
            lock: Default::default(),
            lock_manager: None,
            dh: dh.clone(),
            edge_apps: Default::default(),
            requests: Default::default(),
        })
    }
    pub fn import_buffers(&mut self, renderer: &mut GlesRenderer) {
        for (buffer, notifier) in self.imports.drain(..) {
            match renderer.import_dmabuf(&buffer, None) {
                Ok(_) => {
                    let _ = notifier.successful::<Self>();
                }
                Err(error) => {
                    tracing::warn!(%error, "reject client DMA-BUF");
                    notifier.failed();
                }
            }
        }
    }
    fn dismiss_popups(&mut self) {
        if let Some(mut grab) = self.popup_grab.take() {
            grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
        }
    }
    pub fn clear_focus(&mut self) {
        self.dismiss_popups();
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat_handle.get_keyboard().unwrap();
        keyboard.unset_grab(self);
        keyboard.set_focus(self, None, serial);
        // No subsequent wl_keyboard.enter may inherit keys held before
        // blanking or crossing a session lock boundary.
        for key in keyboard.pressed_keys() {
            self.key(key, smithay::backend::input::KeyState::Released, 0);
        }
        self.cancel_touch();
        self.pointer.clone().unset_grab(self, serial, 0);
        self.client_event(ClientEvent::Leave, 0);
        set_data_device_focus(&self.dh, &self.seat_handle, None);
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.dh,
            &self.seat_handle,
            None,
        );
        self.active = None;
        self.focus = None;
    }
    pub fn notify_activity(&mut self) {
        self.idle.notify_activity(&self.seat_handle);
    }
    pub fn update_inhibitors(&mut self) {
        if self.inhibitors.is_empty() && !self.idle.is_inhibited() {
            return;
        }
        self.inhibitors.retain(|s| s.is_alive());
        let frames = self.frames.borrow();
        let inhibited = !self.lock.held()
            && frames.shown().is_some_and(|shown| {
                shown
                    .windows
                    .iter()
                    .any(|w| self.inhibitors.contains(&w.root))
            });
        self.idle.set_is_inhibited(inhibited);
    }
    pub fn request_close(&self, surface: &WlSurface) {
        if let Some(top) = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
        {
            top.send_close();
        }
    }
    pub fn client_contacts(&self) -> usize {
        self.touch_route
            .as_ref()
            .map_or(0, |route| route.slots.len())
    }
    pub fn cancel_touch(&mut self) {
        self.touch_route = None;
        let touch = self.seat_handle.get_touch().unwrap();
        touch.cancel(self);
        touch.unset_grab(self);
    }

    fn pixel(&self, p: [f64; 2]) -> Option<PixelPoint> {
        let app = self.panel.as_ref()?.app;
        Some(
            (
                p[0] * f64::from(app.size.w) + f64::from(app.loc.x),
                p[1] * f64::from(app.size.h) + f64::from(app.loc.y),
            )
                .into(),
        )
    }

    fn input_at(&self, pixel: PixelPoint) -> Option<(Coordinates, Option<Focus>)> {
        let frames = self.frames.borrow();
        let shown = frames.shown()?;
        let root = if self.lock.held() {
            self.lock.surface()
        } else {
            self.active.as_ref()
        };
        shown.input_at(root, self.lock.held(), pixel)
    }

    fn key(
        &mut self,
        code: smithay::input::keyboard::Keycode,
        state: smithay::backend::input::KeyState,
        time: u32,
    ) {
        let keyboard = self.seat_handle.get_keyboard().unwrap();
        keyboard.input::<(), _>(
            self,
            code,
            state,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| smithay::input::keyboard::FilterResult::Forward,
        );
    }
    pub fn client_event(&mut self, event: ClientEvent, time: u32) {
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match event {
            ClientEvent::TouchDown(slot, p, time) | ClientEvent::TouchMotion(slot, p, time) => {
                let Some(pixel) = self.pixel(p) else { return };
                let touch = self.seat_handle.get_touch().unwrap();
                if matches!(event, ClientEvent::TouchDown(..)) {
                    let Some((coords, focus)) = self
                        .touch_route
                        .as_ref()
                        .map(|r| (r.coords, Some(r.focus.clone())))
                        .or_else(|| self.input_at(pixel))
                    else {
                        return;
                    };
                    if let Some(grab) = &self.popup_grab
                        && !grab.has_ended()
                    {
                        let top = grab.current_grab();
                        let mut hit = focus.as_ref().map(|(surface, _)| surface.clone());
                        while hit.is_some() && hit != top {
                            hit = hit.and_then(|s| smithay::wayland::compositor::get_parent(&s));
                        }
                        if hit.is_none() {
                            self.dismiss_popups();
                            self.requests.request(crate::scheduler::Reason::Layout);
                            return;
                        }
                    }
                    let Some(focus) = focus else { return };
                    let route = self.touch_route.get_or_insert_with(|| TouchRoute {
                        coords,
                        focus: focus.clone(),
                        slots: Vec::new(),
                    });
                    route.slots.push(slot);
                    let location = coords.local(pixel);
                    touch.down(
                        self,
                        Some(focus),
                        &smithay::input::touch::DownEvent {
                            slot,
                            location,
                            time,
                            serial,
                        },
                    );
                } else if let Some(route) = &self.touch_route
                    && route.slots.contains(&slot)
                {
                    let location = route.coords.local(pixel);
                    let focus = route.focus.clone();
                    touch.motion(
                        self,
                        Some(focus),
                        &smithay::input::touch::MotionEvent {
                            slot,
                            location,
                            time,
                        },
                    );
                }
                return;
            }
            ClientEvent::TouchUp(slot, time) => {
                let Some(route) = &mut self.touch_route else {
                    return;
                };
                let Some(index) = route.slots.iter().position(|s| *s == slot) else {
                    return;
                };
                route.slots.swap_remove(index);
                if route.slots.is_empty() {
                    self.touch_route = None;
                }
                self.seat_handle
                    .get_touch()
                    .unwrap()
                    .up(self, &smithay::input::touch::UpEvent { slot, time, serial });
                return;
            }
            ClientEvent::TouchFrame => {
                self.seat_handle.get_touch().unwrap().frame(self);
                return;
            }
            ClientEvent::TouchCancel => {
                self.cancel_touch();
                return;
            }
            ClientEvent::Key(code, state, time) => {
                self.key(code, state, time);
                return;
            }
            ClientEvent::Back(time) => {
                use smithay::backend::input::KeyState::{Pressed, Released};
                let alt_left = std::env::var("CHEETAH_BACK_KEY").as_deref() == Ok("Alt+Left");
                let key: u32 = if alt_left { 113 } else { 9 };
                if alt_left {
                    self.key(64u32.into(), Pressed, time);
                }
                self.key(key.into(), Pressed, time);
                self.key(key.into(), Released, time);
                if alt_left {
                    self.key(64u32.into(), Released, time);
                }
                return;
            }
            ClientEvent::Motion(p) => {
                let (location, focus) = self
                    .pixel(p)
                    .and_then(|point| {
                        self.input_at(point)
                            .map(|(coords, hit)| (coords.local(point), hit))
                    })
                    .unwrap_or_else(|| ((-1., -1.).into(), None));
                pointer.motion(
                    self,
                    focus,
                    &MotionEvent {
                        location,
                        serial,
                        time,
                    },
                );
            }
            ClientEvent::Leave => {
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location: (-1., -1.).into(),
                        serial,
                        time,
                    },
                );
            }
            ClientEvent::Scroll(dy) => {
                use smithay::{
                    backend::input::{Axis, AxisSource},
                    input::pointer::AxisFrame,
                };
                pointer.axis(
                    self,
                    AxisFrame::new(time)
                        .source(AxisSource::Continuous)
                        .value(Axis::Vertical, dy.into()),
                );
            }
            ClientEvent::Button(state) => {
                pointer.button(
                    self,
                    &ButtonEvent {
                        button: 0x110,
                        state,
                        serial,
                        time,
                    },
                );
            }
        }
        pointer.frame(self);
    }
    pub fn apply_focus(&mut self, plan: &crate::focus::FocusPlan, time: u32) -> bool {
        let active = plan.active.as_ref();
        let focus = plan.keyboard.clone();
        if self.lock.held() || (self.active.as_ref() == active && self.focus == focus) {
            return false;
        }
        self.dismiss_popups();
        self.client_event(ClientEvent::Leave, time);
        self.cancel_touch();
        self.active = active.cloned();
        self.focus = focus.clone();
        self.seat_handle.get_keyboard().unwrap().set_focus(
            self,
            focus.clone(),
            SERIAL_COUNTER.next_serial(),
        );
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.dh,
            &self.seat_handle,
            focus.as_ref().and_then(Resource::client),
        );
        set_data_device_focus(
            &self.dh,
            &self.seat_handle,
            focus.as_ref().and_then(Resource::client),
        );
        for top in self.xdg.toplevel_surfaces() {
            top.with_pending_state(|s| {
                if Some(top.wl_surface()) == focus.as_ref() || Some(top.wl_surface()) == active {
                    s.states.set(xdg_toplevel::State::Activated);
                } else {
                    s.states.unset(xdg_toplevel::State::Activated);
                }
            });
            if top.is_initial_configure_sent() {
                top.send_pending_configure();
            }
        }
        true
    }
    pub fn set_edge_apps(&mut self, rules: std::collections::HashSet<String>) -> bool {
        if self.edge_apps == rules {
            return false;
        }
        self.edge_apps = rules;
        self.configure_windows();
        true
    }
    pub fn configure_work_area(&mut self, panel: &crate::panel::Panel) {
        if self.panel.as_ref() != Some(panel) {
            if self.panel.is_some_and(|p| p.app != panel.app) {
                self.cancel_touch();
                self.frames.borrow_mut().invalidate();
            }
            self.panel = Some(*panel);
            self.lock
                .configure(panel.output_size, panel.pixels_per_logical);
            self.configure_windows();
        }
    }
    // The phone tiles ordinary windows to the work area. Maximization
    // remains an independent client request, including before first commit.
    fn set_maximized(&self, top: &ToplevelSurface, enabled: bool) {
        let maximize = enabled && top.parent().is_none();
        top.with_pending_state(|s| {
            if maximize {
                s.states.set(xdg_toplevel::State::Maximized);
            } else {
                s.states.unset(xdg_toplevel::State::Maximized);
            }
        });
        if top.is_initial_configure_sent() {
            top.send_configure();
        }
    }

    fn set_fullscreen(&mut self, top: &ToplevelSurface, enabled: bool) {
        let changed = self.layout.requested(top.wl_surface()) != enabled;
        self.layout.request_fullscreen(top.wl_surface(), enabled);
        if let Some((normal, scanout)) = &self.feedback {
            with_states(top.wl_surface(), |state| {
                if let Some(fb) =
                    smithay::wayland::dmabuf::SurfaceDmabufFeedbackState::from_states(state)
                {
                    fb.set_feedback(if enabled { scanout } else { normal });
                }
            });
        }
        top.with_pending_state(|s| {
            if enabled {
                s.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                s.states.unset(xdg_toplevel::State::Fullscreen);
            }
        });
        self.configure_window(top);
        if top.is_initial_configure_sent() {
            let serial = top.send_configure();
            if changed {
                self.layout.configure(top.wl_surface(), serial);
            }
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn configure_windows(&mut self) {
        for top in self.xdg.toplevel_surfaces() {
            self.configure_window(top);
            if top.is_initial_configure_sent()
                && let Some(serial) = top.send_pending_configure()
                && self.mapped.contains_key(top.wl_surface())
            {
                self.layout.configure(top.wl_surface(), serial);
            }
        }
    }

    pub fn layout_ready(
        &mut self,
        shell: &crate::state::ShellState,
        work: &mut crate::scheduler::Requests,
        now: std::time::Instant,
    ) -> bool {
        let lift = &shell.wm.lift;
        let tasks = shell.wm.tasks();
        let visible = |surface: &WlSurface| {
            tasks.iter().enumerate().any(|(i, task)| {
                let Some(root) = task.surface() else {
                    return false;
                };
                shell.card_visible(i)
                    && (root == surface
                        || self
                            .dialogs
                            .get(root)
                            .is_some_and(|children| children.contains(surface)))
            })
        };
        let interactive = shell.covered
            || lift.animating()
            || shell.shade.animating()
            || shell.drawer.animating()
            || shell.router.shell_gesture();
        self.layout.ready(now, work, visible, interactive)
    }
    fn configure_window(&self, top: &ToplevelSurface) {
        let edge =
            crate::session::app_id(top.wl_surface()).is_some_and(|id| self.edge_apps.contains(&id));
        smithay::wayland::compositor::with_states(top.wl_surface(), |state| {
            state
                .data_map
                .get_or_insert(EdgeToEdge::default)
                .0
                .set(edge);
        });
        let Some(panel) = self.panel else { return };
        let panel = if self.layout.requested(top.wl_surface()) {
            panel.fullscreen()
        } else {
            panel
        };
        let (width, height) = (panel.app.size.w, panel.client_height(edge));
        let (min, max) = with_states(top.wl_surface(), |state| {
            let mut cached = state.cached_state.get::<SurfaceCachedState>();
            let hints = cached.current();
            (hints.min_size, hints.max_size)
        });
        let scale = panel
            .pixels_per_logical
            .min(f64::from(width) / f64::from(min.w.max(1)))
            .min(f64::from(height) / f64::from(min.h.max(1)));
        let axis = |px: i32, min: i32, max: i32| {
            let size = (f64::from(px) / scale).round().max(1.) as i32;
            size.clamp(
                min.max(1),
                if max > 0 {
                    max.max(min).max(1)
                } else {
                    i32::MAX
                },
            )
        };
        let size = (axis(width, min.w, max.w), axis(height, min.h, max.h));
        let dialog = top.parent().is_some();
        top.with_pending_state(|s| {
            let bounds = Size::from(size);
            s.bounds = Some(bounds);
            s.size = (!dialog).then_some(bounds);
            for flag in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if dialog {
                    s.states.unset(flag);
                } else {
                    s.states.set(flag);
                }
            }
        });
        smithay::desktop::utils::with_surfaces_surface_tree(top.wl_surface(), |surface, data| {
            send_scale(surface, data, panel.client_scale(scale))
        });
    }
    fn unmap(&mut self, surface: &WlSurface) {
        if self.mapped.remove(surface).is_some() {
            self.layout.remove(surface);
            self.topology_changed = true;
        }
    }

    /// The order comes from XDG. Do not rebuild parent chains on frame-only commits.
    pub fn sync_tasks(&mut self, wm: &mut WindowManager<WlSurface>, expanding: bool) -> bool {
        if !self.topology_changed || (expanding && wm.tasks().iter().all(|t| t.surface().is_none()))
        {
            return false;
        }
        self.topology_changed = false;
        let mapped: Vec<_> = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .filter(|t| self.mapped.contains_key(t.wl_surface()))
            .collect();
        let mut roots = vec![];
        self.dialogs.clear();
        for top in &mapped {
            let mut parent = *top;
            for _ in 0..mapped.len() {
                let Some(next) = parent
                    .parent()
                    .and_then(|p| mapped.iter().find(|t| t.wl_surface() == &p))
                else {
                    break;
                };
                parent = *next;
            }
            if parent == *top {
                roots.push((self.mapped[top.wl_surface()], top.wl_surface().clone()));
            } else {
                self.dialogs
                    .entry(parent.wl_surface().clone())
                    .or_default()
                    .push(top.wl_surface().clone());
            }
        }
        if let Some(output) = &self.output {
            for old in wm.tasks().iter().filter_map(|t| t.surface()) {
                if !roots.iter().any(|(_, s)| s == old) {
                    output.leave(old);
                }
            }
            for (_, new) in &roots {
                if wm.find_window(|s| s == new).is_none() {
                    output.enter(new);
                }
            }
        }
        wm.sync(roots)
    }
}
impl CompositorHandler for Server {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("registered Wayland client")
            .compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        #[cfg(any(feature = "phone", test))]
        if surface.client().as_ref().is_some_and(Role::editor) {
            self.editor_surface = Some(surface.clone());
            self.requests.request(crate::scheduler::Reason::Layout);
        }
        if let Some(panel) = self.panel {
            with_states(surface, |data| {
                send_scale(surface, data, panel.client_scale(panel.pixels_per_logical))
            });
        }
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        self.unmap(surface);
        if self.editor_surface.as_ref() == Some(surface) {
            self.editor_surface = None;
        }
        if self
            .touch_route
            .as_ref()
            .is_some_and(|route| &route.focus.0 == surface)
        {
            self.cancel_touch();
        }
        self.layout.remove(surface);
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        self.popups.cleanup();
        if let Some(output) = &self.output {
            crate::layers::commit(output, surface);
        }
        if let Some(top) = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
        {
            let serial = with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|state| state.lock().ok()?.current_serial)
            });
            self.layout.committed(surface, serial);
            let attached =
                smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
                    state.buffer().is_some()
                })
                .unwrap_or(false);
            if !attached && self.mapped.contains_key(surface) {
                // A null commit ends this mapping. Only a subsequent
                // bufferless commit starts the next configure sequence.
                top.with_pending_state(|s| {
                    s.states.unset(xdg_toplevel::State::Activated);
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                    s.states.unset(xdg_toplevel::State::Maximized);
                });
                self.unmap(surface);
                self.requests.request(crate::scheduler::Reason::Layout);
                return;
            }
            self.configure_window(top);
            if let Some(serial) = top.send_pending_configure()
                && self.mapped.contains_key(surface)
            {
                self.layout.configure(surface, serial);
            }
            if attached && !self.mapped.contains_key(surface) {
                self.mapped
                    .insert(surface.clone(), WindowId(self.next_window));
                self.next_window += 1;
                self.topology_changed = true;
            }
        } else if let Some(popup) = self
            .xdg
            .popup_surfaces()
            .iter()
            .find(|p| p.wl_surface() == surface)
            && !popup.is_initial_configure_sent()
        {
            let _ = popup.send_configure();
        }
        self.requests.request(crate::scheduler::Reason::Client);
    }
}
impl BufferHandler for Server {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}
impl ShmHandler for Server {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl DmabufHandler for Server {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }
    fn new_surface_feedback(
        &mut self,
        surface: &WlSurface,
        _: &DmabufGlobal,
    ) -> Option<smithay::wayland::dmabuf::DmabufFeedback> {
        self.feedback.as_ref().map(|(normal, direct)| {
            if self.layout.requested(surface) {
                direct.clone()
            } else {
                normal.clone()
            }
        })
    }
    fn dmabuf_imported(&mut self, _: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        self.imports.push((buffer, notifier));
    }
}
delegate_dmabuf!(Server);
delegate_viewporter!(Server);

impl SelectionHandler for Server {
    type SelectionUserData = ();
}
impl DataDeviceHandler for Server {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}
impl ClientDndGrabHandler for Server {}
impl ServerDndGrabHandler for Server {}
delegate_data_device!(Server);

impl SeatHandler for Server {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat
    }
    fn focus_changed(&mut self, _: &Seat<Self>, _: Option<&WlSurface>) {}
    fn cursor_image(&mut self, _: &Seat<Self>, _: CursorImageStatus) {}
}
impl FractionalScaleHandler for Server {}
delegate_fractional_scale!(Server);
impl XdgDecorationHandler for Server {
    fn new_decoration(&mut self, top: ToplevelSurface) {
        top.with_pending_state(|s| s.decoration_mode = Some(Mode::ServerSide));
        if top.is_initial_configure_sent() {
            top.send_pending_configure();
        }
    }
    fn request_mode(&mut self, top: ToplevelSurface, _: Mode) {
        self.new_decoration(top);
    }
    fn unset_mode(&mut self, top: ToplevelSurface) {
        self.new_decoration(top);
    }
}
delegate_xdg_decoration!(Server);
fn popup_geometry(surface: &PopupSurface, positioner: PositionerState) -> Rectangle<i32, Logical> {
    let popup = surface.clone().into();
    let Ok(root) = smithay::desktop::find_popup_root_surface(&popup) else {
        return positioner.get_geometry();
    };
    let mut bounds = Rectangle::from_size(window_geometry(&root).size);
    bounds.loc -= smithay::desktop::get_popup_toplevel_coords(&popup);
    positioner.get_unconstrained_geometry(bounds)
}
impl XdgShellHandler for Server {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }
    fn new_toplevel(&mut self, _: ToplevelSurface) {
        // Initial configure is a reply to the first bufferless commit. Requests
        // before that (including fullscreen) only update pending state.
    }
    fn maximize_request(&mut self, top: ToplevelSurface) {
        self.set_maximized(&top, true);
    }
    fn unmaximize_request(&mut self, top: ToplevelSurface) {
        self.set_maximized(&top, false);
    }
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        self.set_fullscreen(&surface, true);
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.set_fullscreen(&surface, false);
    }
    fn parent_changed(&mut self, top: ToplevelSurface) {
        self.topology_changed = true;
        self.configure_window(&top);
        if top.is_initial_configure_sent() {
            top.send_pending_configure();
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.configure_window(&surface);
        if surface.is_initial_configure_sent() {
            surface.send_pending_configure();
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn toplevel_destroyed(&mut self, top: ToplevelSurface) {
        self.unmap(top.wl_surface());
        self.layout.remove(top.wl_surface());
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn new_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        let geometry = popup_geometry(&popup, positioner);
        popup.with_pending_state(|s| s.geometry = geometry);
        if let Err(e) = self.popups.track_popup(popup.clone().into()) {
            tracing::warn!(%e, "track popup");
        }
    }
    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        use smithay::desktop::{
            PopupKeyboardGrab, PopupManager, PopupPointerGrab, find_popup_root_surface,
        };
        use smithay::wayland::input_method::InputMethodSeat;
        let popup = surface.into();
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        if self.lock.held()
            || self.focus.as_ref() != Some(&root)
            || Seat::from_resource(&seat).as_ref() != Some(&self.seat_handle)
        {
            let _ = PopupManager::dismiss_popup(&root, &popup);
            return;
        }
        let kb = self.seat_handle.get_keyboard().unwrap();
        let pt = self.pointer.clone();
        let ime = self.seat_handle.input_method().keyboard_grabbed();
        if let Ok(mut grab) = self
            .popups
            .grab_popup(root, popup, &self.seat_handle, serial)
        {
            let previous = grab.previous_serial();
            if (pt.is_grabbed()
                && !pt.has_grab(serial)
                && !previous.is_some_and(|s| pt.has_grab(s)))
                || (!ime
                    && kb.is_grabbed()
                    && !kb.has_grab(serial)
                    && !previous.is_some_and(|s| kb.has_grab(s)))
            {
                grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
                return;
            }
            if !ime {
                kb.set_focus(self, grab.current_grab(), serial);
                kb.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
            }
            pt.set_grab(
                self,
                PopupPointerGrab::new(&grab),
                serial,
                smithay::input::pointer::Focus::Keep,
            );
            self.popup_grab = Some(grab);
        }
    }
    fn reposition_request(&mut self, popup: PopupSurface, positioner: PositionerState, token: u32) {
        let geometry = popup_geometry(&popup, positioner);
        popup.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
        // Smithay sends repositioned, popup.configure and xdg_surface.configure together.
        popup.send_repositioned(token);
    }
}
delegate_compositor!(Server);
delegate_shm!(Server);
delegate_xdg_shell!(Server);
delegate_seat!(Server);

impl smithay::wayland::output::OutputHandler for Server {}
smithay::delegate_output!(Server);

smithay::delegate_presentation!(Server);

#[cfg(test)]
mod fixture;
