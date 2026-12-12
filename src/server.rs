use crate::input::ClientEvent;
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        egl::EGLDevice,
        renderer::{ImportDma, gles::GlesRenderer, utils::on_commit_buffer_handler},
    },
    delegate_compositor, delegate_fractional_scale, delegate_xdg_decoration, delegate_data_device, delegate_dmabuf, delegate_seat, delegate_shm,
    delegate_viewporter, delegate_xdg_shell,
    desktop::{
        WindowSurfaceType,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    input::{
        Seat, SeatHandler, SeatState,
        pointer::{ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle},
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Client, DisplayHandle, ListeningSocket, Resource,
            backend::ClientData,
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
use std::{os::unix::fs::MetadataExt, sync::Arc};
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

pub struct WindowFit {
    pub scale: f64,
    pub offset: (f64, f64),
}
impl WindowFit {
    pub fn new(panel: &Panel, edge: bool, logical: Size<i32, Logical>) -> Self {
        let w = f64::from(panel.app.size.w);
        let h = f64::from(panel.client_height(edge));
        let scale = (w / f64::from(logical.w.max(1))).min(h / f64::from(logical.h.max(1)));
        Self {
            scale,
            offset: (
                (w - scale * f64::from(logical.w)) / 2.,
                (h - scale * f64::from(logical.h)) / 2.,
            ),
        }
    }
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

pub struct Server {
    pub output: Option<smithay::output::Output>,
    pub layers: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    pub popups: smithay::desktop::PopupManager,
    pub keyboard_pid: Option<i32>,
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
    pub fullscreen: std::collections::HashSet<WlSurface>,
    pub dialogs: Dialogs,
    focus: Option<WlSurface>,
    popup_grab: Option<smithay::desktop::PopupGrab<Self>>,
    pub idle: smithay::wayland::idle_notify::IdleNotifierState<Self>,
    pub inhibitors: Vec<WlSurface>,
    pub primary: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    pub activation: smithay::wayland::xdg_activation::XdgActivationState,
    pub activation_target: Option<WlSurface>,
    pub panel: Option<Panel>,
    pub lock: crate::lock::Lock,
    pub lock_manager: Option<smithay::wayland::session_lock::SessionLockManagerState>,
    dh: DisplayHandle,
    pub dirty: bool,
}
impl Server {
    pub fn new(
        dh: &DisplayHandle,
        renderer: &GlesRenderer,
        timers: smithay::reexports::calloop::LoopHandle<'static, Self>,
        scanout: Option<(u64, smithay::backend::allocator::format::FormatSet)>,
    ) -> anyhow::Result<Self> {
        let mut seat = SeatState::new();
        let mut seat_handle = seat.new_wl_seat(dh, "seat0");
        let trusted_keyboard =
            |client: &Client| client.get_data::<ClientState>().is_some_and(|s| s.keyboard);
        smithay::wayland::input_method::InputMethodManagerState::new::<Self, _>(
            dh,
            trusted_keyboard,
        );
        smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Self, _>(
            dh,
            trusted_keyboard,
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
        let formats = renderer.dmabuf_formats();
        let mut surface_feedback = None;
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
                    let compatible = formats
                        .intersection(&plane)
                        .copied()
                        .filter(|f| f.modifier != smithay::backend::allocator::Modifier::Invalid);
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
        Ok(Self {
            keyboard_pid: None,
            output: None,
            layers: smithay::wayland::shell::wlr_layer::WlrLayerShellState::new::<Self>(dh),
            popups: Default::default(),
            compositor: CompositorState::new_v6::<Self>(dh),
            shm: ShmState::new::<Self>(dh, vec![]),
            xdg: XdgShellState::new::<Self>(dh),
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
            fullscreen: Default::default(),
            dialogs: Default::default(),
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
            lock: Default::default(),
            lock_manager: None,
            dh: dh.clone(),
            edge_apps: Default::default(),
            dirty: true,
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
    #[cfg(feature = "phone")]
    pub fn editor_socket(
        &self,
        dh: &mut DisplayHandle,
    ) -> anyhow::Result<std::os::unix::net::UnixStream> {
        let (server, client) = std::os::unix::net::UnixStream::pair()?;
        dh.insert_client(
            server,
            Arc::new(ClientState {
                editor: true,
                ..Default::default()
            }),
        )?;
        Ok(client)
    }
    pub fn accept(&self, listener: &ListeningSocket, dh: &mut DisplayHandle) -> anyhow::Result<()> {
        while let Some(stream) = listener.accept()? {
            let peer = smithay::reexports::rustix::net::sockopt::socket_peercred(&stream)?;
            dh.insert_client(
                stream,
                Arc::new(ClientState {
                    compositor: Default::default(),
                    editor: false,
                    keyboard: self.keyboard_pid == Some(peer.pid.as_raw_nonzero().get()),
                }),
            )?;
        }
        Ok(())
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
        let touch = self.seat_handle.get_touch().unwrap();
        touch.cancel(self);
        touch.unset_grab(self);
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
    pub fn update_inhibitors(&mut self, visible: &[&WlSurface]) {
        self.inhibitors.retain(|s| s.is_alive());
        self.idle
            .set_is_inhibited(self.inhibitors.iter().any(|s| visible.contains(&s)));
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
    fn input_at(&self, p: [f64; 2]) -> Option<(InputPoint, Option<(WlSurface, InputPoint)>)> {
        // Invert the transform used by scene::draw, including an
        // off-origin root and any input region on its subsurfaces.
        let panel = self.panel.as_ref()?;
        let global = smithay::utils::Point::<f64, smithay::utils::Physical>::from((
            p[0] * f64::from(panel.app.size.w) + f64::from(panel.app.loc.x),
            p[1] * f64::from(panel.app.size.h) + f64::from(panel.app.loc.y),
        ))
        .to_logical(panel.pixels_per_logical);
        if self.lock.held() {
            let surface = self.lock.surface()?;
            return Some((
                global,
                under_from_surface_tree(surface, global, (0, 0), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, p.to_f64())),
            ));
        }
        if let Some(focus) = self
            .output
            .as_ref()
            .and_then(|o| crate::layers::under(o, global))
        {
            return Some((global, Some(focus)));
        }
        let root = self.active.as_ref()?;
        let bounds = window_geometry(root);
        let edge = edge_to_edge(root);
        let area = if self.fullscreen.contains(root) {
            panel.fullscreen()
        } else {
            *panel
        };
        let fit = WindowFit::new(&area, edge, bounds.size);
        let location = (
            f64::from(bounds.loc.x)
                + (p[0] * f64::from(panel.app.size.w)
                    + f64::from(panel.app.loc.x - area.app.loc.x)
                    - fit.offset.0)
                    / fit.scale,
            f64::from(bounds.loc.y)
                + (p[1] * f64::from(panel.app.size.h)
                    + f64::from(panel.app.loc.y - area.app.loc.y)
                    - fit.offset.1)
                    / fit.scale,
        )
            .into();
        let focus = bounds
            .to_f64()
            .contains(location)
            .then(|| {
                window_stack(root, &self.dialogs)
                    .into_iter()
                    .find_map(|(window, offset)| {
                        let origin = bounds.loc + offset;
                        let geometry = window_geometry(&window);
                        smithay::desktop::PopupManager::popups_for_surface(&window)
                            .find_map(|(popup, pos)| {
                                under_from_surface_tree(
                                    popup.wl_surface(),
                                    location,
                                    origin + geometry.loc + pos - popup.geometry().loc,
                                    WindowSurfaceType::ALL,
                                )
                            })
                            .or_else(|| {
                                under_from_surface_tree(
                                    &window,
                                    location,
                                    origin,
                                    WindowSurfaceType::ALL,
                                )
                            })
                    })
            })
            .flatten()
            .map(|(surface, origin)| (surface, origin.to_f64()));
        Some((location, focus))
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
                let Some((location, focus)) = self.input_at(p) else {
                    return;
                };
                let touch = self.seat_handle.get_touch().unwrap();
                if matches!(event, ClientEvent::TouchDown(..)) {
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
                            self.dirty = true;
                            return;
                        }
                    }
                    touch.down(
                        self,
                        focus,
                        &smithay::input::touch::DownEvent {
                            slot,
                            location,
                            time,
                            serial,
                        },
                    );
                } else {
                    touch.motion(
                        self,
                        focus,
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
                self.seat_handle.get_touch().unwrap().cancel(self);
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
                let Some((location, focus)) = self.input_at(p) else {
                    return;
                };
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
    pub fn activate(
        &mut self,
        dh: &DisplayHandle,
        active: Option<&WlSurface>,
        editing: bool,
        time: u32,
    ) {
        let focus = if editing {
            self.editor_surface.clone()
        } else {
            active
                .map(|root| {
                    self.dialogs
                        .get(root)
                        .and_then(|d| d.last())
                        .unwrap_or(root)
                })
                .cloned()
        };
        if self.lock.held() || (self.active.as_ref() == active && self.focus == focus) {
            return;
        }
        self.dismiss_popups();
        self.client_event(ClientEvent::Leave, time);
        self.seat_handle.get_touch().unwrap().cancel(self);
        self.active = active.cloned();
        self.focus = focus.clone();
        self.seat_handle.get_keyboard().unwrap().set_focus(
            self,
            focus.clone(),
            SERIAL_COUNTER.next_serial(),
        );
        smithay::wayland::selection::primary_selection::set_primary_focus(
            dh,
            &self.seat_handle,
            focus.as_ref().and_then(Resource::client),
        );
        set_data_device_focus(
            dh,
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
            top.send_pending_configure();
        }
    }
    pub fn reload_edge_apps(&mut self) -> bool {
        let Some(path) = crate::shell_ui::config_file("edge-to-edge") else {
            return false;
        };
        let contents = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                tracing::warn!(%e, path=%path.display(), "read edge-to-edge rules");
                return false;
            }
        };
        let rules = contents
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .map(str::to_owned)
            .collect();
        if self.edge_apps == rules {
            return false;
        }
        self.edge_apps = rules;
        self.configure_windows();
        true
    }
    pub fn configure_work_area(&mut self, panel: &crate::panel::Panel) {
        if self.panel.as_ref() != Some(panel) {
            self.panel = Some(*panel);
            self.lock
                .configure(panel.output_size, panel.pixels_per_logical);
            self.configure_windows();
        }
    }
    fn set_fullscreen(&mut self, top: &ToplevelSurface, enabled: bool) {
        if enabled {
            self.fullscreen.insert(top.wl_surface().clone());
        } else {
            self.fullscreen.remove(top.wl_surface());
        }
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
        top.send_configure();
        self.dirty = true;
    }
    fn configure_windows(&self) {
        for top in self.xdg.toplevel_surfaces() {
            self.configure_window(top);
            top.send_pending_configure();
        }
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
        let panel = if self.fullscreen.contains(top.wl_surface()) {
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
                xdg_toplevel::State::Maximized,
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
    pub fn surfaces(&mut self) -> Vec<WlSurface> {
        let mapped: Vec<_> = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .filter(|t| !window_geometry(t.wl_surface()).is_empty())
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
                roots.push(top.wl_surface().clone());
            } else {
                self.dialogs
                    .entry(parent.wl_surface().clone())
                    .or_default()
                    .push(top.wl_surface().clone());
            }
        }
        roots
    }
}
#[derive(Default)]
struct ClientState {
    editor: bool,
    compositor: CompositorClientState,
    keyboard: bool,
}
impl ClientData for ClientState {}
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
        if surface.client().is_some_and(|c| {
            c.get_data::<ClientState>()
                .is_some_and(|state| state.editor)
        }) {
            self.editor_surface = Some(surface.clone());
            self.dirty = true;
        }
        if let Some(panel) = self.panel {
            with_states(surface, |data| {
                send_scale(surface, data, panel.client_scale(panel.pixels_per_logical))
            });
        }
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        if self.editor_surface.as_ref() == Some(surface) {
            self.editor_surface = None;
        }
        self.fullscreen.remove(surface);
        self.dirty = true;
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
            self.configure_window(top);
            top.send_pending_configure();
        }
        self.dirty = true;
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
            if self.fullscreen.contains(surface) {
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
        top.send_pending_configure();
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
    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.configure_window(&surface);
        surface.send_configure();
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
        self.configure_window(&top);
        top.send_pending_configure();
        self.dirty = true;
    }
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.configure_window(&surface);
        surface.send_pending_configure();
        self.dirty = true;
    }
    fn toplevel_destroyed(&mut self, _: ToplevelSurface) {
        self.dirty = true;
    }
    fn new_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        let geometry = popup_geometry(&popup, positioner);
        popup.with_pending_state(|s| s.geometry = geometry);
        if let Err(e) = self.popups.track_popup(popup.clone().into()) {
            tracing::warn!(%e, "track popup");
        }
        let _ = popup.send_configure();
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
        popup.send_repositioned(token);
        let _ = popup.send_configure();
    }
}
delegate_compositor!(Server);
delegate_shm!(Server);
delegate_xdg_shell!(Server);
delegate_seat!(Server);

impl smithay::wayland::output::OutputHandler for Server {}
smithay::delegate_output!(Server);

smithay::delegate_presentation!(Server);
