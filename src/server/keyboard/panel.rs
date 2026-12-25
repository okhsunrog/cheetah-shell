//! Tells a client that the user closed the keyboard. Android would go on
//! believing that it is up, and not ask for it at the next tap. The protocol
//! comes from Denial, droidloom's own compositor.
use super::super::Server;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, ObjectId},
};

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
    use smithay::reexports::{wayland_protocols::wp::text_input::zv3::server::*, wayland_server};
    pub mod __interfaces {
        use smithay::reexports::{
            wayland_protocols::wp::text_input::zv3::server::__interfaces::*,
            wayland_server::backend as wayland_backend,
        };
        wayland_scanner::generate_interfaces!("src/server/keyboard/denial-text-input-panel-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("src/server/keyboard/denial-text-input-panel-v1.xml");
}
use protocol::{
    denial_text_input_panel_manager_v1::{
        self as manager, DenialTextInputPanelManagerV1 as Manager,
    },
    denial_text_input_panel_v1::{self as panel, DenialTextInputPanelV1},
};

pub(super) type Panel = DenialTextInputPanelV1;

pub(super) fn create(dh: &DisplayHandle) {
    dh.create_global::<Server, Manager, _>(2, ());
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
        client: &Client,
        resource: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GetPanel { id, text_input } = request else {
            return;
        };
        let owner = text_input.id();
        let field = server.keyboard.pending.entry(owner.clone()).or_default();
        if text_input.client().is_none_or(|c| c.id() != client.id()) || field.panel.is_some() {
            resource.post_error(
                manager::Error::InvalidTextInput,
                "invalid or duplicate text input",
            );
            return;
        }
        field.panel = Some(init.init(id, owner));
    }
}

impl Dispatch<Panel, ObjectId> for Server {
    // Squeekboard has one Enter key for every role.
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Panel,
        _: panel::Request,
        _: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(server: &mut Self, _: ClientId, panel: &Panel, owner: &ObjectId) {
        if let Some(field) = server.keyboard.pending.get_mut(owner) {
            field.panel.take_if(|p| p == panel);
        }
    }
}
