use crate::input::ClientPointer;
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_seat, delegate_shm, delegate_xdg_shell,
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
            Client, DisplayHandle, ListeningSocket,
            backend::ClientData,
            protocol::{wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface},
        },
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::sync::Arc;
pub struct Server {
    compositor: CompositorState,
    shm: ShmState,
    seat: SeatState<Self>,
    pointer: PointerHandle<Self>,
    xdg: XdgShellState,
    active: Option<WlSurface>,
    work_area: Option<(i32, i32)>,
    pub dirty: bool,
}
impl Server {
    pub fn new(dh: &DisplayHandle) -> Self {
        let mut seat = SeatState::new();
        let pointer = seat.new_wl_seat(dh, "seat0").add_pointer();
        Self {
            compositor: CompositorState::new::<Self>(dh),
            shm: ShmState::new::<Self>(dh, vec![]),
            xdg: XdgShellState::new::<Self>(dh),
            seat,
            pointer,
            active: None,
            work_area: None,
            dirty: true,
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
    pub fn activate(&mut self, active: Option<&WlSurface>, time: u32) {
        if self.active.as_ref() == active {
            return;
        }
        self.client_pointer(ClientPointer::Leave, time);
        self.active = active.cloned();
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
    pub fn configure_work_area(&mut self, w: i32, h: i32) {
        if self.work_area == Some((w, h)) {
            return;
        }
        self.work_area = Some((w, h));
        for top in self.xdg.toplevel_surfaces() {
            top.with_pending_state(|s| s.size = Some((w, h).into()));
            top.send_pending_configure();
        }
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
        surface.with_pending_state(|s| {
            s.size = self.work_area.map(Into::into);
            s.states.set(xdg_toplevel::State::Maximized);
        });
        surface.send_configure();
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
