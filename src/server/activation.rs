//! XDG activations are one-use requests. A client must have received the
//! triggering input on this seat. The shell can issue its own launch token.
use super::Server;
use crate::{
    scheduler::Reason,
    wm::{TaskId, WindowManager},
};
use smithay::{
    input::Seat,
    reexports::wayland_server::{Resource, backend::ClientId, protocol::wl_surface::WlSurface},
    utils::Serial,
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(10);

struct Press {
    serial: Serial,
    client: ClientId,
    at: Instant,
    issued: bool,
}

struct Pending {
    surface: WlSurface,
    created: Instant,
    external: Option<XdgActivationToken>,
}

pub enum Activation {
    Client(TaskId),
    Launch(TaskId),
}

#[derive(Default)]
pub(super) struct Policy {
    press: Option<Press>,
    pending: Option<Pending>,
}

impl Server {
    pub(super) fn note_press(&mut self, serial: Serial, target: Option<&WlSurface>) {
        self.policy.press = target
            .filter(|_| !self.lock.held())
            .and_then(Resource::client)
            .map(|client| Press {
                client: client.id(),
                serial,
                at: Instant::now(),
                issued: false,
            });
    }

    pub(super) fn recent_press(&self, serial: Serial, client: &ClientId) -> bool {
        self.policy
            .press
            .as_ref()
            .is_some_and(|p| &p.client == client && p.serial == serial && p.at.elapsed() < LIFETIME)
    }

    /// Desktop focus changes do not cancel an in-progress shell launch.
    /// Power or lock transitions revoke every token including the launch.
    pub(super) fn revoke_activation(&mut self, all: bool) {
        self.policy.press = None;
        self.activation
            .retain_tokens(|_, data| !all && data.client_id.is_none());
        if all
            || self
                .policy
                .pending
                .as_ref()
                .is_some_and(|p| p.external.is_none())
        {
            self.policy.pending = None;
        }
    }

    pub(super) fn forget_activation_target(&mut self, surface: &WlSurface) {
        if self
            .policy
            .pending
            .as_ref()
            .is_some_and(|p| &p.surface == surface)
        {
            self.policy.pending = None;
        }
    }

    pub fn expire_tokens(&mut self) {
        self.activation
            .retain_tokens(|_, data| data.timestamp.elapsed() < LIFETIME);
    }

    /// Keep the protocol registry in step with the launch that is still
    /// waiting for a window. Regular client tokens follow seat policy.
    pub fn sync_launch_grant(&mut self, grant: Option<&XdgActivationToken>) {
        self.activation
            .retain_tokens(|token, data| data.client_id.is_some() || Some(token) == grant);
    }

    pub fn take_activation(
        &mut self,
        wm: &WindowManager<WlSurface>,
        grant: Option<&XdgActivationToken>,
    ) -> Option<Activation> {
        let request = self.policy.pending.take()?;
        let external = request.external.is_some();
        if request.external.as_ref().is_some_and(|t| Some(t) != grant)
            || self.lock.held()
            || !request.surface.is_alive()
            || request.created.elapsed() >= LIFETIME
        {
            return None;
        }
        let task = wm.find_window(|root| {
            root == &request.surface
                || self
                    .dialogs()
                    .get(root)
                    .is_some_and(|children| children.contains(&request.surface))
        });
        if task.is_none() {
            // The token may arrive before the first buffer. Unmapping the
            // recipient explicitly revokes this request, even on surface reuse.
            self.policy.pending = Some(request);
        }
        task.map(if external {
            Activation::Launch
        } else {
            Activation::Client
        })
    }
}

impl XdgActivationHandler for Server {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let (Some(client), Some((serial, seat))) = (data.client_id, data.serial) else {
            return false;
        };
        let focused = self.seat_handle.get_keyboard().unwrap().current_focus();
        if self.lock.held()
            || Seat::from_resource(&seat).as_ref() != Some(&self.seat_handle)
            || !self.recent_press(serial, &client)
            || focused
                .as_ref()
                .and_then(Resource::client)
                .is_none_or(|c| c.id() != client)
            || data
                .surface
                .as_ref()
                .is_some_and(|s| Some(s) != focused.as_ref() && Some(s) != self.active.as_ref())
        {
            return false;
        }
        let Some(press) = &mut self.policy.press else {
            return false;
        };
        !std::mem::replace(&mut press.issued, true)
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if !self.activation.remove_token(&token)
            || self.lock.held()
            || data.timestamp.elapsed() >= LIFETIME
            || !self
                .xdg
                .toplevel_surfaces()
                .iter()
                .any(|t| t.wl_surface() == &surface)
        {
            return;
        }
        self.policy.pending = Some(Pending {
            surface,
            created: data.timestamp,
            external: data.client_id.is_none().then_some(token),
        });
        self.requests.request(Reason::Layout);
    }
}
smithay::delegate_xdg_activation!(Server);
