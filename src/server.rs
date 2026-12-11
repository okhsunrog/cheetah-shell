use crate::input::ClientPointer;
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        egl::EGLDevice,
        renderer::{ImportDma, gles::GlesRenderer, utils::on_commit_buffer_handler},
    },
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_seat, delegate_shm,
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
pub struct Server {
    edge_apps: std::collections::HashSet<String>,
    compositor: CompositorState,
    shm: ShmState,
    seat: SeatState<Self>,
    seat_handle: Seat<Self>,
    data_device: DataDeviceState,
    dmabuf: DmabufState,
    imports: Vec<(Dmabuf, ImportNotifier)>,
    pointer: PointerHandle<Self>,
    xdg: XdgShellState,
    active: Option<WlSurface>,
    work_area: Option<(i32, i32, i32)>,
    pub dirty: bool,
}
impl Server {
    pub fn new(dh: &DisplayHandle, renderer: &GlesRenderer) -> anyhow::Result<Self> {
        let mut seat = SeatState::new();
        let mut seat_handle = seat.new_wl_seat(dh, "seat0");
        let pointer = seat_handle.add_pointer();
        ViewporterState::new::<Self>(dh);
        let mut dmabuf = DmabufState::new();
        let formats = renderer.dmabuf_formats();
        if formats.iter().next().is_some() {
            let device = EGLDevice::device_for_display(renderer.egl_context().display())
                .and_then(|gpu| gpu.render_device_path().or_else(|_| gpu.drm_device_path()))
                .ok()
                .and_then(|path| std::fs::metadata(path).ok());
            if let Some(device) = device {
                let feedback = DmabufFeedbackBuilder::new(device.rdev(), formats).build()?;
                dmabuf.create_global_with_default_feedback::<Self>(dh, &feedback);
            } else {
                dmabuf.create_global::<Self>(dh, formats);
            }
        }
        Ok(Self {
            compositor: CompositorState::new::<Self>(dh),
            shm: ShmState::new::<Self>(dh, vec![]),
            xdg: XdgShellState::new::<Self>(dh),
            seat,
            seat_handle,
            data_device: DataDeviceState::new::<Self>(dh),
            dmabuf,
            imports: Vec::new(),
            pointer,
            active: None,
            work_area: None,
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
    pub fn accept(&self, listener: &ListeningSocket, dh: &mut DisplayHandle) -> anyhow::Result<()> {
        while let Some(stream) = listener.accept()? {
            dh.insert_client(stream, Arc::new(ClientState::default()))?;
        }
        Ok(())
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
    pub fn client_pointer(&mut self, event: ClientPointer, time: u32) {
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match event {
            ClientPointer::Motion(p) => {
                let Some(root) = self.active.as_ref() else {
                    return;
                };
                // Invert the transform used by scene::draw, including an
                // off-origin root and any input region on its subsurfaces.
                let bounds = bbox_from_surface_tree(root, (0, 0));
                let location = (
                    f64::from(bounds.loc.x) + p[0] * f64::from(bounds.size.w),
                    f64::from(bounds.loc.y) + p[1] * f64::from(bounds.size.h),
                )
                    .into();
                let focus = under_from_surface_tree(root, location, (0, 0), WindowSurfaceType::ALL)
                    .map(|(surface, origin)| (surface, origin.to_f64()));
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
            ClientPointer::Leave => {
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
            ClientPointer::Button(state) => {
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
    pub fn activate(&mut self, dh: &DisplayHandle, active: Option<&WlSurface>, time: u32) {
        if self.active.as_ref() == active {
            return;
        }
        self.client_pointer(ClientPointer::Leave, time);
        self.active = active.cloned();
        set_data_device_focus(dh, &self.seat_handle, active.and_then(Resource::client));
        for top in self.xdg.toplevel_surfaces() {
            top.with_pending_state(|s| {
                if Some(top.wl_surface()) == active {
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
        let logical = |n: i32| (f64::from(n) / panel.pixels_per_logical).floor().max(1.) as i32;
        let area = Some((
            logical(panel.app.size.w),
            logical(panel.client_height(false)),
            logical(panel.client_height(true)),
        ));
        if self.work_area != area {
            self.work_area = area;
            self.configure_windows();
        }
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
        top.with_pending_state(|s| {
            s.size = self
                .work_area
                .map(|(w, h, full)| (w, if edge { full } else { h }).into())
        });
    }
    pub fn surfaces(&self) -> Vec<WlSurface> {
        self.xdg
            .toplevel_surfaces()
            .iter()
            .map(|t| t.wl_surface().clone())
            .filter(|s| !smithay::desktop::utils::bbox_from_surface_tree(s, (0, 0)).is_empty())
            .collect()
    }
}
#[derive(Default)]
struct ClientState(CompositorClientState);
impl ClientData for ClientState {}
impl CompositorHandler for Server {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("registered Wayland client")
            .0
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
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
impl XdgShellHandler for Server {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }
    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.configure_window(&surface);
        surface.with_pending_state(|s| {
            s.states.set(xdg_toplevel::State::Maximized);
        });
        surface.send_configure();
    }
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.configure_window(&surface);
        surface.send_pending_configure();
        self.dirty = true;
    }
    fn toplevel_destroyed(&mut self, _: ToplevelSurface) {
        self.dirty = true;
    }
    fn new_popup(&mut self, popup: PopupSurface, _: PositionerState) {
        let _ = popup.send_configure();
    }
    fn grab(&mut self, _: PopupSurface, _: WlSeat, _: Serial) {}
    fn reposition_request(&mut self, popup: PopupSurface, _: PositionerState, token: u32) {
        popup.send_repositioned(token);
    }
}
delegate_compositor!(Server);
delegate_shm!(Server);
delegate_xdg_shell!(Server);
delegate_seat!(Server);

impl smithay::wayland::output::OutputHandler for Server {}
smithay::delegate_output!(Server);
