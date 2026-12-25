//! Per-seat interaction state. The first finger chooses the owner until
//! release or cancellation. Only client sequences accept additional fingers.
use super::{ClientEvent, Contact, ShellEvent, Touch, TouchSlot};
use crate::gesture::{
    arena::{Arena, Kind},
    back::Direction,
};
use std::time::Instant;

#[derive(Default)]
enum Sequence {
    #[default]
    Idle,
    Shell {
        slot: TouchSlot,
        down: u32,
    },
    Client {
        slots: Vec<TouchSlot>,
        start: [f64; 2],
    },
    /// On a key at the edge of the display. The keyboard types at the press, so
    /// it hears of the finger only when this is not going to be Back.
    Key {
        slot: TouchSlot,
        start: [f64; 2],
        down: u32,
        due: Instant,
    },
    Intercepted {
        owner: Option<TouchSlot>,
        start: [f64; 2],
        slots: Vec<TouchSlot>,
        /// The client had the contact before and still waits for its end.
        delivered: bool,
    },
}

/// Who gets the first finger of a contact.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Recipient {
    Shell,
    Client,
    /// Neither a panel nor a locker knows Back.
    Panel,
    Keyboard,
}

/// Longer than a quick tap on a key, too short to feel for a slow one.
const KEY_DELAY: std::time::Duration = std::time::Duration::from_millis(80);

#[derive(Default)]
pub struct InputRouter {
    pub back: crate::gesture::back::Back,
    sequence: Sequence,
    forwarded: std::collections::HashSet<super::Keycode>,
    pub(super) pointer: [f64; 2],
    pub(super) contact: Option<Contact>,
    pub(super) arena: Arena,
    /// When a still finger on the handle asks for the keyboard.
    pub(super) handle_hold: Option<Instant>,
    pub keyboard_holds: u64,
    pub events: Vec<ShellEvent>,
    pub client_events: Vec<ClientEvent>,
    pub access: Vec<crate::accessibility::Event>,
    pub volume_key: Option<(i32, Instant, Instant)>,
    pub power_key: crate::power_menu::Key,
    pub power_toggle: bool,
    pub activity: bool,
    /// Contacts that only lit a dimmed display. Nobody else hears of them.
    pub(super) swallowed: Vec<TouchSlot>,
    pub touch_time_us: Option<u64>,
}

pub(super) enum Dispatch {
    Down([f64; 2]),
    Motion([f64; 2]),
    Up(TouchSlot, u32),
    Cancel,
    BackMotion,
    BackUp,
    Consumed,
}

impl InputRouter {
    /// Pair releases with forwarded presses across focus changes. Otherwise
    /// Smithay may retain a modifier while the shell owns the keyboard.
    pub(super) fn forward_key(&mut self, code: super::Keycode, state: super::KeyState, time: u32) {
        match state {
            super::KeyState::Pressed => {
                self.forwarded.insert(code);
            }
            super::KeyState::Released if !self.forwarded.remove(&code) => return,
            super::KeyState::Released => {}
        }
        self.client_events.push(ClientEvent::Key(code, state, time));
    }
    /// Paired with Server::clear_focus at display blank and lock boundaries.
    pub fn reset_client(&mut self) {
        self.client_events.clear();
        self.forwarded.clear();
        self.touch_time_us = None;
    }
    /// Output recovery invalidates only contact targets. Keep key presses
    /// and releases paired while the same keyboard focus is still active.
    #[cfg(any(feature = "phone", test))]
    pub fn discard_pointer_targets(&mut self) {
        self.client_events.retain(|e| {
            matches!(
                e,
                ClientEvent::Key(..)
                    | ClientEvent::Leave
                    | ClientEvent::Button(super::ButtonState::Released)
            )
        });
        self.touch_time_us = None;
    }
    pub fn shell_gesture(&self) -> bool {
        matches!(self.sequence, Sequence::Shell { .. })
            || self
                .contact
                .as_ref()
                .is_some_and(|c| !matches!(c, Contact::Client))
    }
    pub fn touching(&self) -> bool {
        !matches!(self.sequence, Sequence::Idle)
    }
    /// Whether a finger or a mouse button is down, whoever has it.
    pub fn held(&self) -> bool {
        self.touching() || self.contact.is_some() || !self.swallowed.is_empty()
    }

    #[cfg(test)]
    pub(super) fn slots(&self) -> &[TouchSlot] {
        match &self.sequence {
            Sequence::Idle => &[],
            Sequence::Shell { slot, .. } | Sequence::Key { slot, .. } => std::slice::from_ref(slot),
            Sequence::Client { slots, .. } | Sequence::Intercepted { slots, .. } => slots,
        }
    }

    /// The seat has already sent wl_touch.cancel on focus loss.
    pub fn forget_client_touch(&mut self) {
        if let Some(Contact::Navigation { tap_at, .. }) = &mut self.contact {
            *tap_at = None;
        }
        if matches!(
            self.sequence,
            Sequence::Client { .. } | Sequence::Key { .. } | Sequence::Intercepted { .. }
        ) {
            self.back.cancel();
            self.arena.cancel();
            self.sequence = Sequence::Idle;
        }
    }

    /// The finger on the edge of the keyboard types after all.
    fn press_key(&mut self) {
        let Sequence::Key {
            slot, start, down, ..
        } = self.sequence
        else {
            return;
        };
        self.arena.claim(Kind::Client);
        self.sequence = Sequence::Client {
            slots: vec![slot],
            start,
        };
        self.client_events
            .push(ClientEvent::TouchDown(slot, start, down));
    }

    pub fn key_timeout(&self, now: Instant) -> Option<std::time::Duration> {
        match self.sequence {
            Sequence::Key { due, .. } => Some(due.saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Call on every pass of the event loop: a still finger has no event.
    pub fn poll_key(&mut self, now: Instant) {
        if self.key_timeout(now).is_some_and(|left| left.is_zero()) {
            self.press_key();
            self.client_events.push(ClientEvent::TouchFrame);
        }
    }

    pub(super) fn cancel_touch(&mut self) {
        self.arena.cancel();
        self.back.cancel();
        if matches!(
            std::mem::take(&mut self.sequence),
            Sequence::Client { .. } | Sequence::Intercepted { .. }
        ) {
            self.client_events.push(ClientEvent::TouchCancel);
        }
    }

    pub(super) fn route(
        &mut self,
        sample: Touch,
        to: Recipient,
        time: u32,
        now: Instant,
    ) -> Dispatch {
        if let Sequence::Key { slot, start, .. } = self.sequence {
            match sample {
                Touch::Motion(id, p) if id == slot => match self.back.extent.direction(start, p) {
                    Direction::Pending => return Dispatch::Consumed,
                    Direction::Inward => {
                        self.arena.claim(Kind::Back);
                        self.back.drag(start, p);
                        self.sequence = Sequence::Intercepted {
                            start,
                            owner: Some(slot),
                            slots: vec![slot],
                            delivered: false,
                        };
                        return Dispatch::BackMotion;
                    }
                    Direction::Scroll => self.press_key(),
                },
                Touch::Cancel | Touch::Frame => {}
                _ => self.press_key(),
            }
        }
        match sample {
            Touch::Down(slot, p) => {
                match &mut self.sequence {
                    Sequence::Idle if self.contact.is_some() => return Dispatch::Consumed,
                    Sequence::Idle if to == Recipient::Keyboard && self.back.extent.at_edge(p) => {
                        self.arena = Arena::for_client(p, false, self.back.extent);
                        self.sequence = Sequence::Key {
                            slot,
                            start: p,
                            down: time,
                            due: now + KEY_DELAY,
                        };
                        return Dispatch::Consumed;
                    }
                    Sequence::Idle if to == Recipient::Shell => {
                        self.sequence = Sequence::Shell { slot, down: time };
                        return Dispatch::Down(p);
                    }
                    Sequence::Idle => {
                        let suppress_back = to != Recipient::Client;
                        self.arena = Arena::for_client(p, suppress_back, self.back.extent);
                        self.sequence = Sequence::Client {
                            slots: vec![slot],
                            start: p,
                        };
                    }
                    Sequence::Intercepted { slots, .. } if !slots.contains(&slot) => {
                        slots.push(slot);
                        return Dispatch::Consumed;
                    }
                    Sequence::Client { slots, .. } if !slots.contains(&slot) => {
                        self.arena.claim(Kind::Client);
                        slots.push(slot);
                        self.client_events
                            .push(ClientEvent::TouchJoin(slot, p, time));
                        return Dispatch::Consumed;
                    }
                    _ => return Dispatch::Consumed,
                }
                self.client_events
                    .push(ClientEvent::TouchDown(slot, p, time));
            }
            Touch::Motion(slot, p) => match &mut self.sequence {
                Sequence::Shell { slot: id, .. } if *id == slot => return Dispatch::Motion(p),
                Sequence::Intercepted {
                    start,
                    owner: Some(id),
                    ..
                } if *id == slot => {
                    self.back.drag(*start, p);
                    return Dispatch::BackMotion;
                }
                Sequence::Client { slots, start } if slots.contains(&slot) => {
                    if self.arena.intercept_back(*start, p, self.back.extent) {
                        self.back.drag(*start, p);
                        self.sequence = Sequence::Intercepted {
                            start: *start,
                            owner: Some(slot),
                            slots: std::mem::take(slots),
                            delivered: true,
                        };
                        self.client_events.push(ClientEvent::CaptureBack);
                        return Dispatch::BackMotion;
                    }
                    self.client_events
                        .push(ClientEvent::TouchMotion(slot, p, time));
                }
                _ => {}
            },
            Touch::Up(slot) => match &mut self.sequence {
                Sequence::Shell { slot: id, down } if *id == slot => {
                    let down = *down;
                    self.sequence = Sequence::Idle;
                    return Dispatch::Up(slot, down);
                }
                Sequence::Intercepted {
                    slots,
                    owner,
                    delivered,
                    ..
                } => {
                    let finish = *owner == Some(slot);
                    if finish {
                        *owner = None;
                        let armed = self.back.armed();
                        if armed {
                            self.arena.complete(Kind::Back);
                        } else {
                            self.arena.cancel();
                        }
                        self.client_events.extend(match (armed, *delivered) {
                            (true, true) => Some(ClientEvent::TouchBack(time)),
                            (true, false) => Some(ClientEvent::Back(time)),
                            (false, true) => Some(ClientEvent::TouchCancel),
                            (false, false) => None,
                        });
                    }
                    slots.retain(|s| *s != slot);
                    if slots.is_empty() {
                        self.sequence = Sequence::Idle;
                    }
                    if finish {
                        return Dispatch::BackUp;
                    }
                }
                Sequence::Client { slots, .. } => {
                    if let Some(i) = slots.iter().position(|s| *s == slot) {
                        slots.swap_remove(i);
                        if slots.is_empty() {
                            self.arena.complete(Kind::Client);
                            self.sequence = Sequence::Idle;
                        }
                        self.client_events.push(ClientEvent::TouchUp(slot, time));
                    }
                }
                _ => {}
            },
            Touch::Cancel => return Dispatch::Cancel,
            Touch::Frame => self.client_events.push(ClientEvent::TouchFrame),
        }
        Dispatch::Consumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lost_output_keeps_keyboard_ownership_but_drops_unpublished_pointer_targets() {
        use super::super::{ButtonState, KeyState};
        let mut router = InputRouter::default();
        router.forward_key(40u32.into(), KeyState::Pressed, 1);
        router.client_events.extend([
            ClientEvent::Button(ButtonState::Pressed),
            ClientEvent::Leave,
            ClientEvent::Button(ButtonState::Released),
        ]);
        router.discard_pointer_targets();
        router.forward_key(40u32.into(), KeyState::Released, 2);
        assert!(matches!(
            router.client_events.as_slice(),
            [
                ClientEvent::Key(_, KeyState::Pressed, 1),
                ClientEvent::Leave,
                ClientEvent::Button(ButtonState::Released),
                ClientEvent::Key(_, KeyState::Released, 2)
            ]
        ));
    }

    #[test]
    fn back_requests_one_guarded_cancel_and_key_pair() {
        for x in [0.01, 0.99] {
            let mut router = InputRouter::default();
            let a = Some(0).into();
            router.route(
                Touch::Down(a, [x, 0.5]),
                Recipient::Client,
                1,
                Instant::now(),
            );
            router.route(
                Touch::Motion(a, [0.5, 0.5]),
                Recipient::Shell,
                2,
                Instant::now(),
            );
            router.route(
                Touch::Motion(a, [0.6, 0.5]),
                Recipient::Shell,
                3,
                Instant::now(),
            );
            router.route(Touch::Up(a), Recipient::Shell, 4, Instant::now());
            assert!(matches!(
                router.client_events.as_slice(),
                [
                    ClientEvent::TouchDown(_, _, 1),
                    ClientEvent::CaptureBack,
                    ClientEvent::TouchBack(4)
                ]
            ));
        }
    }

    #[test]
    fn a_second_finger_permanently_disarms_back() {
        let mut router = InputRouter::default();
        let a = Some(0).into();
        let b = Some(1).into();
        router.route(
            Touch::Down(a, [0.01, 0.5]),
            Recipient::Client,
            1,
            Instant::now(),
        );
        router.route(
            Touch::Down(b, [0.9, 0.5]),
            Recipient::Shell,
            2,
            Instant::now(),
        );
        router.route(Touch::Up(b), Recipient::Shell, 3, Instant::now());
        router.client_events.clear();
        router.route(
            Touch::Motion(a, [0.5, 0.5]),
            Recipient::Shell,
            4,
            Instant::now(),
        );
        router.route(Touch::Up(a), Recipient::Shell, 5, Instant::now());
        assert!(matches!(
            router.client_events.as_slice(),
            [
                ClientEvent::TouchMotion(_, _, 4),
                ClientEvent::TouchUp(_, 5)
            ]
        ));
    }

    #[test]
    fn a_second_finger_cannot_steal_a_shell_gesture() {
        let mut router = InputRouter::default();
        let a = Some(0).into();
        let b = Some(1).into();
        assert!(matches!(
            router.route(
                Touch::Down(a, [0.5, 0.]),
                Recipient::Shell,
                1,
                Instant::now()
            ),
            Dispatch::Down(_)
        ));
        router.route(
            Touch::Down(b, [0.5, 0.5]),
            Recipient::Client,
            2,
            Instant::now(),
        );
        router.route(Touch::Up(b), Recipient::Shell, 3, Instant::now());
        assert_eq!(router.slots(), &[a]);
        assert!(router.client_events.is_empty());
    }

    #[test]
    fn focus_loss_revokes_the_entire_client_sequence() {
        let mut router = InputRouter::default();
        let a = Some(0).into();
        let b = Some(1).into();
        router.route(
            Touch::Down(a, [0.01, 0.5]),
            Recipient::Client,
            1,
            Instant::now(),
        );
        router.route(
            Touch::Down(b, [0.5, 0.5]),
            Recipient::Shell,
            2,
            Instant::now(),
        );
        router.client_events.clear();
        router.forget_client_touch();
        router.route(
            Touch::Motion(a, [0.5, 0.5]),
            Recipient::Shell,
            3,
            Instant::now(),
        );
        router.route(Touch::Up(b), Recipient::Shell, 4, Instant::now());
        assert!(!router.touching());
        assert!(router.client_events.is_empty());
    }
}
