//! XDG activations are one-use requests. A client must have received the
//! triggering input on this seat. The shell can issue its own launch token.
use super::{
    Server,
    clients::{ClientState, Role},
};
use crate::{
    scheduler::Reason,
    wm::{TaskId, WindowId, WindowManager},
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
    grant: Grant,
}

/// Who stands behind a request.
enum Grant {
    /// The user, with a press on a window of the client.
    Press,
    /// The user, with an answer to a notification.
    Answer,
    Shell(XdgActivationToken),
    Nobody,
}

/// On the token that goes out with such an answer.
struct Answer;

fn answers(data: &XdgActivationTokenData) -> bool {
    data.user_data.get::<Answer>().is_some()
}

/// On the token of an Android window that nobody asked for. Android names the
/// window of every launch in this way, and has no press to show for one that
/// began at a tile. It ends that launch and is good for nothing else.
struct Unasked;

fn unasked(data: &XdgActivationTokenData) -> bool {
    data.user_data.get::<Unasked>().is_some()
}

pub enum Activation {
    /// May come to the front.
    Client(TaskId),
    /// May end the launch that waits for it.
    Launch(TaskId),
}

#[derive(Default)]
pub(super) struct Policy {
    press: Option<Press>,
    pending: Option<Pending>,
}

impl Server {
    /// For the application of a notification that the user answers. It is good
    /// until the user does something in another one.
    pub fn notice_token(&mut self) -> String {
        let (token, data) = self.activation.create_external_token(None);
        data.user_data.insert_if_missing(|| Answer);
        token.to_string()
    }

    pub(super) fn note_press(&mut self, serial: Serial, target: Option<&WlSurface>) {
        if target.is_some() {
            self.activation.retain_tokens(|_, data| !answers(data));
            self.policy
                .pending
                .take_if(|p| matches!(p.grant, Grant::Answer));
        }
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
            .retain_tokens(|_, data| !all && (data.client_id.is_none() || unasked(data)));
        if all
            || self
                .policy
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.grant, Grant::Press))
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
        self.activation.retain_tokens(|token, data| {
            data.client_id.is_some() || answers(data) || Some(token) == grant
        });
    }

    /// The window that waits to come to the front. It gets there with the
    /// next frame at the earliest, and should not be told that it is hidden
    /// before.
    pub fn asked(&self) -> Option<WindowId> {
        let pending = self.policy.pending.as_ref()?;
        self.windows
            .root_id(&pending.surface)
            .filter(|_| pending.created.elapsed() < LIFETIME)
    }

    pub fn take_activation(
        &mut self,
        wm: &WindowManager<WlSurface>,
        grant: Option<&XdgActivationToken>,
    ) -> Option<Activation> {
        let request = self.policy.pending.take()?;
        let user = matches!(request.grant, Grant::Press | Grant::Answer);
        if matches!(&request.grant, Grant::Shell(t) if Some(t) != grant)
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
        task.map(if user {
            Activation::Client
        } else {
            Activation::Launch
        })
    }

    /// One recent press gives one token, to the client that got it.
    fn pressed(&mut self, data: &XdgActivationTokenData) -> bool {
        let (Some(client), Some((serial, seat))) = (&data.client_id, &data.serial) else {
            return false;
        };
        let focused = self.seat_handle.get_keyboard().unwrap().current_focus();
        if self.lock.held()
            || Seat::from_resource(seat).as_ref() != Some(&self.seat_handle)
            || !self.recent_press(*serial, client)
            || focused
                .as_ref()
                .and_then(Resource::client)
                .is_none_or(|c| &c.id() != client)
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
}

impl XdgActivationHandler for Server {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if self.pressed(&data) {
            return true;
        }
        let android = data
            .client_id
            .and_then(|id| self.dh.backend_handle().get_client_data(id).ok())
            .and_then(|state| Some(state.downcast_ref::<ClientState>()?.role))
            == Some(Role::Android);
        android && data.user_data.insert_if_missing(|| Unasked)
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
        let grant = if answers(&data) {
            Grant::Answer
        } else if data.client_id.is_none() {
            Grant::Shell(token)
        } else if !unasked(&data) {
            Grant::Press
        } else if let Some(p) = &self.policy.pending
            && !matches!(p.grant, Grant::Nobody)
        {
            return;
        } else {
            Grant::Nobody
        };
        self.policy.pending = Some(Pending {
            surface,
            created: data.timestamp,
            grant,
        });
        self.requests.request(Reason::Layout);
    }
}
smithay::delegate_xdg_activation!(Server);
