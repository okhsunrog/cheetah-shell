//! Apply the focus plan and deliver events to the exact displayed targets.
use super::Server;
use crate::{input::ClientEvent, snapshot::Coordinates};
use smithay::{
    input::{
        Seat, SeatHandler, SeatState,
        pointer::{ButtonEvent, CursorImageStatus, MotionEvent},
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, SERIAL_COUNTER},
    wayland::selection::{
        SelectionHandler,
        data_device::{
            ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            set_data_device_focus,
        },
    },
};
type InputPoint = smithay::utils::Point<f64, Logical>;
type PixelPoint = smithay::utils::Point<f64, smithay::utils::Physical>;
type Focus = (WlSurface, InputPoint);

/// After takeover no wl_touch sequence is live. Retain both identities
/// so releasing cannot navigate a new task, popup or keyboard recipient.
pub(super) enum TouchRoute {
    Client(Contacts),
    Back {
        origin: WlSurface,
        keyboard: WlSurface,
    },
}
impl TouchRoute {
    fn surface(&self) -> &WlSurface {
        match self {
            Self::Client(c) => &c.focus.0,
            Self::Back { origin, .. } => origin,
        }
    }
    fn contacts(&self) -> Option<&Contacts> {
        match self {
            Self::Client(c) => Some(c),
            Self::Back { .. } => None,
        }
    }
}
pub(super) struct Contacts {
    coords: Coordinates,
    focus: Focus,
    slots: Vec<smithay::backend::input::TouchSlot>,
}

impl Server {
    pub(super) fn surface_gone(&mut self, surface: &WlSurface) {
        crate::presentation::forget(surface);
        self.forget_activation_target(surface);
        self.keyboard.forget(surface);
        if self.active.as_ref() == Some(surface) || self.focus.as_ref() == Some(surface) {
            self.touch_revoked = true;
            self.clear_focus();
            return;
        }
        self.release_touch(surface);
    }
    /// A finger on a surface that goes away touches nothing any more.
    pub(super) fn release_touch(&mut self, surface: &WlSurface) {
        if self
            .touch_route
            .as_ref()
            .is_some_and(|route| route.surface() == surface)
        {
            self.touch_revoked = true;
            self.cancel_touch();
        }
    }
    fn dismiss_popups(&mut self) {
        if let Some(mut grab) = self.popup_grab.take() {
            grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
        }
    }
    pub fn clear_focus(&mut self) {
        self.revoke_activation(true);
        self.dismiss_popups();
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat_handle.get_keyboard().unwrap();
        keyboard.unset_grab(self);
        keyboard.set_focus(self, None, serial);
        // No subsequent wl_keyboard.enter may inherit keys held before
        // blanking or crossing a session lock boundary.
        for key in keyboard.pressed_keys() {
            self.key(key, smithay::backend::input::KeyState::Released, 0);
        }
        self.cancel_touch();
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
        self.keyboard_focus(None);
    }
    pub fn client_contacts(&self) -> usize {
        self.touch_route
            .as_ref()
            .and_then(TouchRoute::contacts)
            .map_or(0, |route| route.slots.len())
    }
    pub fn cancel_touch(&mut self) {
        self.touch_route = None;
        self.keyboard.cancel();
        let touch = self.seat_handle.get_touch().unwrap();
        touch.cancel(self);
        touch.unset_grab(self);
    }

    fn pixel(&self, p: [f64; 2]) -> Option<PixelPoint> {
        let app = self.panel.as_ref()?.app;
        Some(
            (
                p[0] * f64::from(app.size.w) + f64::from(app.loc.x),
                p[1] * f64::from(app.size.h) + f64::from(app.loc.y),
            )
                .into(),
        )
    }

    pub(crate) fn input_at(&self, pixel: PixelPoint) -> Option<(Coordinates, Option<Focus>)> {
        let frames = self.frames.borrow();
        let shown = frames.shown()?;
        let root = if self.lock.held() {
            self.lock.surface()
        } else {
            self.active.as_ref()
        };
        if !self.lock.held()
            && !shown.upper_layer_hit(pixel)
            && let Some(root) = root
            && shown.modal(root) != self.dialogs().modal(root)
        {
            return None;
        }
        let (coords, hit) = shown.input_at(root, self.lock.held(), pixel)?;
        let hit = hit.filter(|(target, _)| {
            shown
                .upper_layer_for(target)
                .is_none_or(|(root, _)| self.live_layer(root))
        });
        Some((coords, hit))
    }

    pub(crate) fn dismisses_popup(&self, focus: Option<&WlSurface>) -> bool {
        let Some(grab) = self.popup_grab.as_ref().filter(|g| !g.has_ended()) else {
            return false;
        };
        let top = grab.current_grab();
        let mut hit = focus.cloned();
        while hit.is_some() && hit != top {
            hit = hit.and_then(|s| smithay::wayland::compositor::get_parent(&s));
        }
        hit.is_none()
    }

    fn key(
        &mut self,
        code: smithay::input::keyboard::Keycode,
        state: smithay::backend::input::KeyState,
        time: u32,
    ) {
        let keyboard = self.seat_handle.get_keyboard().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        if state == smithay::backend::input::KeyState::Pressed {
            self.note_press(serial, keyboard.current_focus().as_ref());
        }
        keyboard.input::<(), _>(self, code, state, serial, time, |_, _, _| {
            smithay::input::keyboard::FilterResult::Forward
        });
    }
    pub fn client_event(&mut self, event: ClientEvent, time: u32) {
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match event {
            ClientEvent::TouchDown(slot, p, time)
            | ClientEvent::TouchJoin(slot, p, time)
            | ClientEvent::TouchMotion(slot, p, time) => {
                let Some(pixel) = self.pixel(p) else { return };
                let touch = self.seat_handle.get_touch().unwrap();
                if !matches!(event, ClientEvent::TouchMotion(..)) {
                    let route = if matches!(event, ClientEvent::TouchJoin(..)) {
                        self.touch_route
                            .as_ref()
                            .and_then(TouchRoute::contacts)
                            .map(|r| (r.coords, Some(r.focus.clone())))
                    } else {
                        self.input_at(pixel)
                    };
                    let Some((coords, focus)) = route else {
                        return;
                    };
                    if self.dismisses_popup(focus.as_ref().map(|(s, _)| s)) {
                        self.dismiss_popups();
                        self.requests.request(crate::scheduler::Reason::Layout);
                        return;
                    }
                    let Some(focus) = focus else { return };
                    if self.touch_route.is_none() {
                        self.select_layer(Some(&focus.0));
                    }
                    self.note_press(serial, Some(&focus.0));
                    let TouchRoute::Client(route) = self.touch_route.get_or_insert_with(|| {
                        TouchRoute::Client(Contacts {
                            coords,
                            focus: focus.clone(),
                            slots: Vec::new(),
                        })
                    }) else {
                        return;
                    };
                    route.slots.push(slot);
                    let first = route.slots.len() == 1;
                    let location = coords.local(pixel);
                    if first {
                        self.keyboard_press(&focus.0, location);
                    } else {
                        self.keyboard.cancel();
                    }
                    touch.down(
                        self,
                        Some(focus),
                        &smithay::input::touch::DownEvent {
                            slot,
                            location,
                            time,
                            serial,
                        },
                    );
                } else if let Some(TouchRoute::Client(route)) = &self.touch_route
                    && route.slots.contains(&slot)
                {
                    let location = route.coords.local(pixel);
                    let focus = route.focus.clone();
                    self.keyboard.motion(location);
                    touch.motion(
                        self,
                        Some(focus),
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
                let Some(TouchRoute::Client(route)) = &mut self.touch_route else {
                    return;
                };
                let Some(index) = route.slots.iter().position(|s| *s == slot) else {
                    return;
                };
                route.slots.swap_remove(index);
                if route.slots.is_empty() {
                    self.touch_route = None;
                    self.keyboard.release();
                }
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
                self.cancel_touch();
                return;
            }
            ClientEvent::Key(code, state, time) => {
                self.key(code, state, time);
                return;
            }
            ClientEvent::CaptureBack => {
                let Some(TouchRoute::Client(route)) = self.touch_route.take() else {
                    return;
                };
                self.cancel_touch();
                if let Some(keyboard) = self.focus.clone()
                    && !self.lock.held()
                {
                    self.touch_route = Some(TouchRoute::Back {
                        origin: route.focus.0,
                        keyboard,
                    });
                }
                return;
            }
            ClientEvent::TouchBack(time) | ClientEvent::Back(time) => {
                if matches!(event, ClientEvent::TouchBack(_)) {
                    let Some(TouchRoute::Back { origin, keyboard }) = self.touch_route.take()
                    else {
                        return;
                    };
                    if !origin.is_alive()
                        || self.focus.as_ref() != Some(&keyboard)
                        || self.lock.held()
                    {
                        return;
                    }
                }
                if self.dismiss_keyboard() {
                    return;
                }
                use smithay::backend::input::KeyState::{Pressed, Released};
                // Android has a key for Back, evdev's KEY_BACK, and does nothing on Escape.
                let android = self.focus.as_ref().is_some_and(super::android);
                let alt_left =
                    !android && std::env::var("CHEETAH_BACK_KEY").as_deref() == Ok("Alt+Left");
                let key: u32 = if android {
                    166
                } else if alt_left {
                    113
                } else {
                    9
                };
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
                let (location, focus) = self
                    .pixel(p)
                    .and_then(|point| {
                        self.input_at(point)
                            .map(|(coords, hit)| (coords.local(point), hit))
                    })
                    .unwrap_or_else(|| ((-1., -1.).into(), None));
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
            ClientEvent::Scroll(dy) => {
                use smithay::{
                    backend::input::{Axis, AxisSource},
                    input::pointer::AxisFrame,
                };
                pointer.axis(
                    self,
                    AxisFrame::new(time)
                        .source(AxisSource::Continuous)
                        .value(Axis::Vertical, dy.into()),
                );
            }
            ClientEvent::Button(state) => {
                if state == smithay::backend::input::ButtonState::Pressed {
                    let focus = pointer.current_focus();
                    self.select_layer(focus.as_ref());
                    self.note_press(serial, focus.as_ref());
                }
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
    pub fn apply_focus(&mut self, plan: &crate::focus::FocusPlan, time: u32) -> bool {
        self.set_focus(plan, time, false)
    }
    // A keyboard-only transition triggered by a layer press preserves the
    // initiating pointer/touch route. Task and shell transitions revoke it.
    pub(super) fn set_focus(
        &mut self,
        plan: &crate::focus::FocusPlan,
        time: u32,
        keyboard_only: bool,
    ) -> bool {
        let active = plan.active.as_ref();
        let focus = plan.keyboard.clone();
        if self.lock.held() || (self.active.as_ref() == active && self.focus == focus) {
            return false;
        }
        self.revoke_activation(false);
        self.dismiss_popups();
        let revoke = !keyboard_only || self.active.as_ref() != active;
        if revoke {
            self.client_event(ClientEvent::Leave, time);
            self.cancel_touch();
        }
        self.active = active.cloned();
        self.focus = focus.clone();
        self.seat_handle.get_keyboard().unwrap().set_focus(
            self,
            focus.clone(),
            SERIAL_COUNTER.next_serial(),
        );
        if focus.is_none() {
            self.keyboard_focus(None);
        }
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.dh,
            &self.seat_handle,
            focus.as_ref().and_then(Resource::client),
        );
        set_data_device_focus(
            &self.dh,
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
            if top.is_initial_configure_sent() {
                top.send_pending_configure();
            }
        }
        revoke
    }
}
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
smithay::delegate_data_device!(Server);

impl SeatHandler for Server {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat
    }
    // Popup grabs move the focus too. Losing it entirely is not reported.
    fn focus_changed(&mut self, _: &Seat<Self>, focus: Option<&WlSurface>) {
        self.keyboard_focus(focus);
    }
    fn cursor_image(&mut self, _: &Seat<Self>, _: CursorImageStatus) {}
}
smithay::delegate_seat!(Server);
