//! Whether the display is lit, for clients that rest with it: droidloom puts
//! Android to sleep. The power key and the session decide, not a client.
use super::Server;
use smithay::{
    output::Output,
    reexports::{
        wayland_protocols_wlr::output_power_management::v1::server::{
            zwlr_output_power_manager_v1::{self as manager, ZwlrOutputPowerManagerV1},
            zwlr_output_power_v1::{self as power, Mode, ZwlrOutputPowerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, backend::ClientId,
        },
    },
};

pub(super) struct Power {
    lit: bool,
    clients: Vec<ZwlrOutputPowerV1>,
}

impl Power {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<Server, ZwlrOutputPowerManagerV1, _>(1, ());
        Self {
            lit: true,
            clients: Vec::new(),
        }
    }

    fn mode(&self) -> Mode {
        if self.lit { Mode::On } else { Mode::Off }
    }
}

impl Server {
    pub fn publish_power(&mut self, lit: bool) {
        if std::mem::replace(&mut self.power.lit, lit) != lit {
            for client in &self.power.clients {
                client.mode(self.power.mode());
            }
        }
    }
}

impl GlobalDispatch<ZwlrOutputPowerManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<ZwlrOutputPowerManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for Server {
    fn request(
        server: &mut Self,
        _: &Client,
        _: &ZwlrOutputPowerManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetOutputPower { id, output } = request {
            let client = init.init(id, ());
            if Output::from_resource(&output).is_some() {
                client.mode(server.power.mode());
                server.power.clients.push(client);
            } else {
                client.failed();
            }
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for Server {
    fn request(
        server: &mut Self,
        _: &Client,
        client: &ZwlrOutputPowerV1,
        request: power::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // The answer to a wish is what the display does.
        if let power::Request::SetMode { .. } = request {
            client.mode(server.power.mode());
        }
    }

    fn destroyed(server: &mut Self, _: ClientId, client: &ZwlrOutputPowerV1, _: &()) {
        server.power.clients.retain(|c| c != client);
    }
}
