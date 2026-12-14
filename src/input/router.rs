//! Per-seat interaction state. The first finger chooses the owner until
//! release or cancellation. Only client sequences accept additional fingers.
use super::{ClientEvent, Contact, ShellEvent, Touch, TouchSlot};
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
        back: Option<[f64; 2]>,
    },
}

#[derive(Default)]
pub struct InputRouter {
    sequence: Sequence,
    forwarded: std::collections::HashSet<super::Keycode>,
    pub(super) pointer: [f64; 2],
    pub(super) contact: Option<Contact>,
    pub(super) moved: bool,
    pub events: Vec<ShellEvent>,
    pub client_events: Vec<ClientEvent>,
    pub access: Vec<crate::accessibility::Event>,
    pub volume_key: Option<(i32, Instant, Instant)>,
    pub power_toggle: bool,
    pub activity: bool,
    pub touch_time_us: Option<u64>,
}

pub(super) enum Dispatch {
    Down([f64; 2]),
    Motion([f64; 2]),
    Up(TouchSlot, u32),
    Cancel,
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

    #[cfg(test)]
    pub(super) fn slots(&self) -> &[TouchSlot] {
        match &self.sequence {
            Sequence::Idle => &[],
            Sequence::Shell { slot, .. } => std::slice::from_ref(slot),
            Sequence::Client { slots, .. } => slots,
        }
    }

    /// The seat has already sent wl_touch.cancel on focus loss.
    pub fn forget_client_touch(&mut self) {
        if let Some(Contact::Navigation { tap_at }) = &mut self.contact {
            *tap_at = None;
        }
        if matches!(self.sequence, Sequence::Client { .. }) {
            self.sequence = Sequence::Idle;
        }
    }

    pub(super) fn cancel_touch(&mut self) {
        if matches!(std::mem::take(&mut self.sequence), Sequence::Client { .. }) {
            self.client_events.push(ClientEvent::TouchCancel);
        }
    }

    pub(super) fn route(
        &mut self,
        sample: Touch,
        client: bool,
        locked: bool,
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
                        let edge = !(0.045..=0.955).contains(&p[0]);
                        self.sequence = Sequence::Client {
                            slots: vec![slot],
                            back: (!locked && edge).then_some(p),
                        };
                    }
                    Sequence::Client { slots, back } if !slots.contains(&slot) => {
                        *back = None;
                        slots.push(slot);
                    }
                    _ => return Dispatch::Consumed,
                }
                self.client_events
                    .push(ClientEvent::TouchDown(slot, p, time));
            }
            Touch::Motion(slot, p) => match &mut self.sequence {
                Sequence::Shell { slot: id, .. } if *id == slot => return Dispatch::Motion(p),
                Sequence::Client { slots, back } if slots.contains(&slot) => {
                    if let Some(start) = *back {
                        let inward = (p[0] - start[0]) * if start[0] < 0.5 { 1. } else { -1. };
                        if (p[1] - start[1]).abs() > 0.04 {
                            *back = None;
                        } else if inward > 0.15 {
                            self.cancel_touch();
                            self.client_events.push(ClientEvent::Back(time));
                            return Dispatch::Consumed;
                        }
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
                Sequence::Client { slots, .. } => {
                    if let Some(i) = slots.iter().position(|s| *s == slot) {
                        slots.swap_remove(i);
                        if slots.is_empty() {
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
