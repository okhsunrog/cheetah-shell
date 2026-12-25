//! Tells a client how much of its window the keyboard covers. For Android a
//! new size is a new configuration: the field would lose its focus and the
//! keyboard would close again. The protocol comes from Denial, droidloom's own
//! compositor.
use super::super::{Room, Server};
use crate::scheduler::Reason;
use smithay::{
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::ClientId, protocol::wl_surface::WlSurface,
    },
    wayland::compositor::with_states,
};
use std::cell::RefCell;

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    clippy::all
)]
mod protocol {
    use smithay::reexports::wayland_server::{self, protocol::*};
    pub mod __interfaces {
        use smithay::reexports::wayland_server::{
            backend as wayland_backend, protocol::__interfaces::*,
        };
        wayland_scanner::generate_interfaces!("src/server/keyboard/denial-insets-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("src/server/keyboard/denial-insets-v1.xml");
}
use protocol::{
    denial_insets_manager_v1::{self as manager, DenialInsetsManagerV1 as Manager},
    denial_keyboard_inset_v1::{self as inset, DenialKeyboardInsetV1 as Inset},
    denial_system_insets_v1::{self as system, DenialSystemInsetsV1 as SystemInsets},
};

/// The client's object for a window, and the height it has heard last.
type Told = RefCell<Option<(Inset, u32)>>;

pub(super) fn create(dh: &DisplayHandle) {
    // With an older version droidloom takes it that bars lie over its windows.
    dh.create_global::<Server, Manager, _>(3, ());
}

/// The keyboard covers this much of the window, in its own units.
pub(in crate::server) fn tell(window: &WlSurface, height: u32) {
    with_states(window, |state| {
        if let Some(told) = state.data_map.get::<Told>()
            && let Some((inset, last)) = told.borrow_mut().as_mut()
            && *last != height
        {
            *last = height;
            // The keyboard appears at once.
            inset.inset(height, 0);
        }
    });
}

impl Server {
    fn inform(&mut self, window: &WlSurface, inset: Option<Inset>) {
        Room::change(window, |room| room.informed = inset.is_some());
        with_states(window, |state| {
            let told = state.data_map.get_or_insert(Told::default);
            told.replace(inset.map(|inset| (inset, 0)));
        });
        self.configure_windows();
        self.requests.request(Reason::Layout);
    }
}

impl GlobalDispatch<Manager, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<Manager, ()> for Server {
    fn request(
        server: &mut Self,
        _: &Client,
        resource: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetKeyboardInset { surface, .. } if Room::of(&surface).informed => {
                resource.post_error(
                    manager::Error::KeyboardInsetExists,
                    "the surface already has a keyboard inset object",
                );
            }
            manager::Request::GetKeyboardInset { id, surface } => {
                let inset = init.init(id, surface.clone());
                inset.inset(0, 0);
                server.inform(&surface, Some(inset));
            }
            // The bars of the shell are beside the windows and not over them.
            manager::Request::GetSystemInsets { id, .. } => init.init(id, ()).insets(0, 0),
            _ => {}
        }
    }
}

impl Dispatch<Inset, WlSurface> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Inset,
        _: inset::Request,
        _: &WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(server: &mut Self, _: ClientId, _: &Inset, window: &WlSurface) {
        if window.is_alive() {
            server.inform(window, None);
        }
    }
}

impl Dispatch<SystemInsets, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &SystemInsets,
        _: system::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
