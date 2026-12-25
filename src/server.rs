//! Smithay protocol state for one display. The outer runtime owns the
//! event loops. Only the seat adapter applies keyboard and selection focus.
mod activation;
mod activity;
mod buffers;
mod clients;
mod clipboard;
mod hung;
mod keyboard;
pub(crate) mod layers;
mod lock;
mod output_power;
mod protocols;
mod seat;
mod surfaces;
mod windows;
mod xdg;

use crate::panel::Panel;
pub use activation::Activation;
use buffers::Buffers;
pub use buffers::Offer;
use clients::Role;
pub use clients::{ApplicationPeer, android};
pub use lock::{Lock, LockView};
use smithay::{
    input::{Seat, SeatState, pointer::PointerHandle},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    wayland::{
        compositor::CompositorState,
        fractional_scale::FractionalScaleManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::{XdgShellState, decoration::XdgDecorationState},
        shm::ShmState,
        viewporter::ViewporterState,
    },
};
pub use windows::{Dialogs, Room, app_id, edge_to_edge, window_geometry, window_stack};
pub struct Server {
    pub output: Option<smithay::output::Output>,
    stack: layers::Stack,
    layers: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    popups: smithay::desktop::PopupManager,
    protocol_loop: smithay::reexports::calloop::LoopHandle<'static, Self>,
    edge_apps: std::collections::HashSet<String>,
    compositor: CompositorState,
    shm: ShmState,
    seat: SeatState<Self>,
    pub seat_handle: Seat<Self>,
    data_device: DataDeviceState,
    buffers: Buffers,
    pointer: PointerHandle<Self>,
    xdg: XdgShellState,
    foreign: smithay::wayland::xdg_foreign::XdgForeignState,
    pub active: Option<WlSurface>,
    pub editor_surface: Option<WlSurface>,
    keyboard: keyboard::Keyboard,
    pub layout: crate::layout_transaction::LayoutTransaction<WlSurface>,
    windows: windows::Windows,
    questions: hung::Questions,
    clipboard: clipboard::Clipboard,
    focus: Option<WlSurface>,
    popup_grab: Option<smithay::desktop::PopupGrab<Self>>,
    idle: smithay::wayland::idle_notify::IdleNotifierState<Self>,
    inhibitors: Vec<WlSurface>,
    primary: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    pub activation: smithay::wayland::xdg_activation::XdgActivationState,
    policy: activation::Policy,
    pub touch_revoked: bool,
    pub panel: Option<Panel>,
    power: output_power::Power,
    frames: crate::presentation::DisplayedScene,
    touch_route: Option<seat::TouchRoute>,
    pub lock: Lock,
    lock_manager: Option<smithay::wayland::session_lock::SessionLockManagerState>,
    dh: DisplayHandle,
    pub requests: crate::scheduler::Requests,
}
impl Server {
    pub fn new(
        dh: &DisplayHandle,
        offer: Option<Offer>,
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
        Self::text_fields(dh);
        smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(dh);
        smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<Self>(dh);
        smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Self>(dh);
        // The size in logical pixels tells the scale exactly. wl_output alone has 4 for 3.5.
        smithay::wayland::output::OutputManagerState::new_with_xdg_output::<Self>(dh);
        let pointer = seat_handle.add_pointer();
        seat_handle.add_touch();
        seat_handle.add_keyboard(Default::default(), 400, 25)?;
        FractionalScaleManagerState::new::<Self>(dh);
        XdgDecorationState::new::<Self>(dh);
        smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<Self>(dh);
        ViewporterState::new::<Self>(dh);
        Ok(Self {
            protocol_loop: timers.clone(),
            output: None,
            stack: Default::default(),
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
            buffers: Buffers::new(dh, offer, scanout)?,
            pointer,
            active: None,
            editor_surface: None,
            keyboard: Default::default(),
            layout: Default::default(),
            windows: Default::default(),
            questions: Default::default(),
            clipboard: Default::default(),
            focus: None,
            popup_grab: None,
            idle: smithay::wayland::idle_notify::IdleNotifierState::new(dh, timers),
            inhibitors: vec![],
            primary: smithay::wayland::selection::primary_selection::PrimarySelectionState::new::<
                Self,
            >(dh),
            activation: smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(dh),
            policy: Default::default(),
            touch_revoked: false,
            panel: None,
            power: output_power::Power::new(dh),
            frames,
            touch_route: None,
            lock: Default::default(),
            lock_manager: None,
            dh: dh.clone(),
            edge_apps: Default::default(),
            requests: Default::default(),
        })
    }
}
#[cfg(test)]
mod fixture;
