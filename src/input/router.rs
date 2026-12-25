//! Per-seat interaction state. The first finger chooses the owner until
//! release or cancellation. Only client sequences accept additional fingers.
use super::{ClientEvent, Contact, ShellEvent, Touch, TouchSlot};
use crate::gesture::arena::{Arena, Kind};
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
    Intercepted {
        owner: Option<TouchSlot>,
        start: [f64; 2],
        slots: Vec<TouchSlot>,
    },
}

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
            Sequence::Shell { slot, .. } => std::slice::from_ref(slot),
            Sequence::Client { slots, .. } | Sequence::Intercepted { slots, .. } => slots,
        }
    }

    /// The seat has already sent wl_touch.cancel on focus loss.
    pub fn forget_client_touch(&mut self) {
        if let Some(Contact::Navigation { tap_at }) = &mut self.contact {
            *tap_at = None;
        }
        if matches!(
            self.sequence,
            Sequence::Client { .. } | Sequence::Intercepted { .. }
        ) {
            self.back.cancel();
            self.arena.cancel();
            self.sequence = Sequence::Idle;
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
        client: bool,
        suppress_back: bool,
        time: u32,
    ) -> Dispatch {
        match sample {
            Touch::Down(slot, p) => {
                match &mut self.sequence {
                    Sequence::Idle if self.contact.is_some() => return Dispatch::Consumed,
                    Sequence::Idle if !client => {
                        self.sequence = Sequence::Shell { slot, down: time };
                        return Dispatch::Down(p);
                    }
                    Sequence::Idle => {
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
                Sequence::Intercepted { slots, owner, .. } => {
                    let finish = *owner == Some(slot);
                    if finish {
                        *owner = None;
                        if self.back.armed() {
                            self.client_events.push(ClientEvent::TouchBack(time));
                            self.arena.complete(Kind::Back);
                        } else {
                            self.client_events.push(ClientEvent::TouchCancel);
                            self.arena.cancel();
                        }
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
            router.route(Touch::Down(a, [x, 0.5]), true, false, 1);
            router.route(Touch::Motion(a, [0.5, 0.5]), false, false, 2);
            router.route(Touch::Motion(a, [0.6, 0.5]), false, false, 3);
            router.route(Touch::Up(a), false, false, 4);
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
        router.route(Touch::Down(a, [0.01, 0.5]), true, false, 1);
        router.route(Touch::Down(b, [0.9, 0.5]), false, false, 2);
        router.route(Touch::Up(b), false, false, 3);
        router.client_events.clear();
        router.route(Touch::Motion(a, [0.5, 0.5]), false, false, 4);
        router.route(Touch::Up(a), false, false, 5);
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
            router.route(Touch::Down(a, [0.5, 0.]), false, false, 1),
            Dispatch::Down(_)
        ));
        router.route(Touch::Down(b, [0.5, 0.5]), true, false, 2);
        router.route(Touch::Up(b), false, false, 3);
        assert_eq!(router.slots(), &[a]);
        assert!(router.client_events.is_empty());
    }

    #[test]
    fn focus_loss_revokes_the_entire_client_sequence() {
        let mut router = InputRouter::default();
        let a = Some(0).into();
        let b = Some(1).into();
        router.route(Touch::Down(a, [0.01, 0.5]), true, false, 1);
        router.route(Touch::Down(b, [0.5, 0.5]), false, false, 2);
        router.client_events.clear();
        router.forget_client_touch();
        router.route(Touch::Motion(a, [0.5, 0.5]), false, false, 3);
        router.route(Touch::Up(b), false, false, 4);
        assert!(!router.touching());
        assert!(router.client_events.is_empty());
    }
}
