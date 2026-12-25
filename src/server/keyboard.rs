//! What the policy in `osk` needs to know: text fields, focus and touches. The
//! keyboard's program gets every activation, but its surface is part of the
//! layout only while the policy wants it.
pub(super) mod insets;
mod panel;

use super::{Room, Server};
use crate::{
    osk::{Field, Osk},
    scheduler::Reason,
};
use smithay::{
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::{
            zwp_text_input_manager_v3::ZwpTextInputManagerV3,
            zwp_text_input_v3::{
                ChangeCause, ContentHint, ContentPurpose, Request, ZwpTextInputV3,
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource, WEnum,
            backend::{ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point},
    wayland::{
        compositor::get_parent,
        text_input::{TextInputManagerState, TextInputSeat, TextInputUserData},
    },
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Hints of the second version, which input-method-v2 does not know.
const NEW_HINTS: ContentHint = ContentHint::OnScreenInputProvided
    .union(ContentHint::NoEmoji)
    .union(ContentHint::PreeditShown);

#[derive(Default)]
struct Pending {
    enable: Option<bool>,
    field: Field,
    commits: u32,
    panel: Option<panel::Panel>,
}

#[derive(Default)]
pub(super) struct Keyboard {
    osk: Osk<WlSurface>,
    pending: HashMap<ObjectId, Pending>,
    /// The window that makes room.
    typing: Option<WlSurface>,
}

impl Keyboard {
    pub fn shown(&self) -> bool {
        self.osk.shown()
    }
    pub fn forget(&mut self, root: &WlSurface) {
        self.osk.forget(root);
    }
    pub fn motion(&mut self, p: Point<f64, Logical>) {
        self.osk.motion([p.x, p.y]);
    }
    pub fn release(&mut self) {
        self.osk.release(Instant::now());
    }
    pub fn cancel(&mut self) {
        self.osk.cancel();
    }
}

impl Server {
    /// Smithay's own global has the first version, in which a client can
    /// neither ask for the keyboard nor say that it brings one. The requests of
    /// the second end here.
    pub(super) fn text_fields(dh: &DisplayHandle) {
        dh.create_global::<Self, ZwpTextInputManagerV3, _>(2, ());
        panel::create(dh);
        insets::create(dh);
    }

    /// The window that a surface belongs to, with its dialogs and popups.
    fn window_of(&self, surface: &WlSurface) -> WlSurface {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(popup) = self.popups.find_popup(&root)
            && let Ok(top) = smithay::desktop::find_popup_root_surface(&popup)
        {
            root = top;
        }
        self.windows.root(&root).clone()
    }

    pub(super) fn keyboard_focus(&mut self, surface: Option<&WlSurface>) {
        let root = surface.map(|s| self.window_of(s));
        self.keyboard.osk.focus(root, Instant::now());
    }

    /// `p` is where the first finger landed, in the coordinates of the window
    /// that `touched` belongs to.
    pub(super) fn keyboard_press(&mut self, touched: &WlSurface, p: Point<f64, Logical>) {
        let root = self.window_of(touched);
        if self.is_keyboard(&root) {
            return;
        }
        let focus = self.seat_handle.text_input().focus();
        let line = focus
            .and_then(|surface| Some(self.frames.borrow().shown()?.origin(&surface)?.y))
            .map_or(p.y, |top| p.y - top);
        self.keyboard.osk.press(root, [p.x, p.y], line);
    }

    /// The user tapped a text field of the shell.
    #[cfg(feature = "phone")]
    pub fn editor_tapped(&mut self) {
        if let Some(surface) = self.editor_surface.clone() {
            self.keyboard.osk.press(surface, [0.; 2], 0.);
            self.keyboard.osk.release(Instant::now());
        }
    }

    /// On the screen, and not only wanted there.
    pub fn keyboard_up(&self) -> bool {
        self.keyboard.shown() && self.keyboard_mapped()
    }

    /// Wanted, but its program has nothing to show. True inside if no text
    /// field will activate it.
    pub fn keyboard_missing(&self) -> Option<bool> {
        (self.keyboard.shown() && !self.keyboard_mapped())
            .then(|| self.keyboard.osk.without_field())
    }

    pub fn toggle_keyboard(&mut self) {
        // Closing is also news for the client.
        if !self.dismiss_keyboard() {
            self.keyboard.osk.ask();
        }
    }

    /// False if there was none to close.
    pub fn dismiss_keyboard(&mut self) -> bool {
        let up = self.keyboard_up();
        if up {
            self.keyboard.osk.dismiss();
            if let Some(field) = self
                .active_field()
                .and_then(|id| self.keyboard.pending.get(&id))
                && let Some(panel) = &field.panel
            {
                panel.dismissed(field.commits);
            }
        }
        up
    }

    pub fn keyboard_timeout(&self, now: Instant) -> Option<Duration> {
        self.keyboard.osk.timeout(now)
    }

    pub fn refresh_keyboard(&mut self, now: Instant) {
        let changed = self.keyboard.osk.refresh(now);
        if changed {
            self.keyboard_changed();
            self.requests.request(Reason::Layout);
        }
        let typing = self.keyboard.osk.typing().cloned();
        if typing != self.keyboard.typing {
            let last = std::mem::replace(&mut self.keyboard.typing, typing.clone());
            for (window, caret) in [(last, None), (typing, Some(0.))] {
                if let Some(window) = window.filter(Resource::is_alive) {
                    Room::change(&window, |room| room.caret = caret);
                }
            }
            let field = self.active_field();
            let caret = field.and_then(|id| self.keyboard.pending.get(&id)?.field.caret);
            if let Some([_, bottom]) = caret {
                self.follow_caret(bottom);
            }
            // Otherwise the work area changes, which has the same effect.
            if !changed {
                self.configure_windows();
                self.requests.request(Reason::Layout);
            }
        }
    }

    /// A text field has the focus, but not the keyboard.
    pub fn keyboard_offered(&self) -> bool {
        self.keyboard.osk.offered()
    }

    pub fn hardware_keyboard(&mut self, present: bool) {
        self.keyboard.osk.hardware(present);
    }

    /// Where the caret is in the window that makes room.
    fn follow_caret(&mut self, bottom: f64) {
        let Some(window) = &self.keyboard.typing else {
            return;
        };
        let focus = self.seat_handle.text_input().focus();
        let Some(origin) = focus.and_then(|s| self.frames.borrow().shown()?.origin(&s)) else {
            return;
        };
        let caret = Some(origin.y + bottom);
        if Room::of(window).caret != caret {
            Room::change(window, |room| room.caret = caret);
            self.requests.request(Reason::Client);
        }
    }

    /// The field that Smithay forwards to the keyboard, if it is of this client.
    fn active_field(&self) -> Option<ObjectId> {
        let mut id = None;
        self.seat_handle
            .text_input()
            .with_active_text_input(|field, _| id = Some(field.id()));
        id
    }

    fn field_committed(&mut self, field: ObjectId, was_active: bool) {
        let active = self.active_field().as_ref() == Some(&field);
        let Some(pending) = self.keyboard.pending.get_mut(&field) else {
            return;
        };
        let enable = pending.enable.take();
        pending.commits = pending.commits.wrapping_add(1);
        let state = pending.field;
        let now = Instant::now();
        if active {
            self.keyboard.osk.field(state, enable == Some(true), now);
            if let Some([_, bottom]) = state.caret {
                self.follow_caret(bottom);
            }
        } else if was_active && enable == Some(false) {
            // A field that lost the seat's focus is disabled as well. That is
            // not what the user or the application chose.
            self.keyboard.osk.no_field(now);
        }
    }
}

impl Dispatch<ZwpTextInputV3, TextInputUserData> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        resource: &ZwpTextInputV3,
        mut request: Request,
        data: &TextInputUserData,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let id = resource.id();
        let committed = matches!(request, Request::Commit);
        let was_active = committed && server.active_field().as_ref() == Some(&id);
        let pending = server.keyboard.pending.entry(id.clone()).or_default();
        match &mut request {
            Request::Enable | Request::Disable => {
                pending.enable = Some(matches!(request, Request::Enable));
                pending.field = Field {
                    outspoken: resource.version() >= 2,
                    ..Default::default()
                };
            }
            Request::ShowInputPanel => {
                if server.active_field() == Some(id) {
                    server.keyboard.osk.wanted(Instant::now());
                }
                return;
            }
            Request::HideInputPanel => {
                if server.active_field() == Some(id) {
                    server.keyboard.osk.unwanted();
                }
                return;
            }
            // Squeekboard's Enter is a key event, which every client has a use for.
            Request::SetAvailableActions { .. } => return,
            Request::SetContentType { hint, purpose } => {
                let bits = match *hint {
                    WEnum::Value(hint) => hint,
                    WEnum::Unknown(bits) => ContentHint::from_bits_truncate(bits),
                };
                pending.field.quiet = bits.contains(ContentHint::OnScreenInputProvided);
                // Smithay unwraps these. A client can be newer than we are.
                *hint = WEnum::Value(bits.difference(NEW_HINTS));
                if matches!(purpose, WEnum::Unknown(_)) {
                    *purpose = WEnum::Value(ContentPurpose::Normal);
                }
                pending.field.terminal = *purpose == WEnum::Value(ContentPurpose::Terminal);
            }
            Request::SetTextChangeCause { cause } if matches!(cause, WEnum::Unknown(_)) => {
                *cause = WEnum::Value(ChangeCause::Other);
            }
            Request::SetCursorRectangle { y, height, .. } => {
                let (top, height) = (f64::from(*y), f64::from(*height));
                pending.field.caret = (height > 0.).then_some([top, top + height]);
            }
            _ => {}
        }
        <TextInputManagerState as Dispatch<_, _, Self>>::request(
            server, client, resource, request, data, dh, init,
        );
        if committed {
            server.field_committed(id, was_active);
        }
    }

    fn destroyed(
        server: &mut Self,
        client: ClientId,
        resource: &ZwpTextInputV3,
        data: &TextInputUserData,
    ) {
        server.keyboard.pending.remove(&resource.id());
        <TextInputManagerState as Dispatch<_, _, Self>>::destroyed(server, client, resource, data);
    }
}
delegate_global_dispatch!(Server: [ZwpTextInputManagerV3: ()] => TextInputManagerState);
delegate_dispatch!(Server: [ZwpTextInputManagerV3: ()] => TextInputManagerState);
