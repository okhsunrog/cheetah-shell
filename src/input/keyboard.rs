//! A still finger on the navigation handle asks for the on-screen keyboard, or
//! sends it away. That works wherever there is something to type into.
use super::{Contact, Kind, ShellEvent, ShellState};
use crate::{focus::KeyboardTarget, osk::Request};
use std::time::{Duration, Instant};

const HOLD: Duration = Duration::from_millis(450);

impl ShellState {
    pub(super) fn offer_keyboard(&mut self, p: [f64; 2], now: Instant) {
        self.router.handle_hold = None;
        if matches!(
            self.router.contact,
            Some(Contact::Navigation { .. } | Contact::HomeEdge { .. })
        ) && self.on_handle(p)
            && (self.typing() || self.searchable())
        {
            self.contest().offer(Kind::Keyboard);
            self.router.handle_hold = Some(now + HOLD);
        }
    }

    /// Call on every pass of the event loop: a still finger has no event.
    pub fn poll_handle(&mut self, now: Instant) {
        let now = self.motion_time(now);
        if self.router.handle_hold.is_none_or(|due| now < due) {
            return;
        }
        self.router.handle_hold = None;
        // Whoever moved has claimed the contest for another gesture.
        if self.router.contact.is_none() || !self.contest().claim(Kind::Keyboard) {
            return;
        }
        self.router.keyboard_holds = self.router.keyboard_holds.wrapping_add(1);
        if self.typing() {
            self.keyboard_request = Some(Request::Toggle);
        } else if self.searchable() {
            self.router.events.push(ShellEvent::Search);
        }
    }

    fn typing(&self) -> bool {
        matches!(
            self.keyboard_target(),
            KeyboardTarget::Application | KeyboardTarget::Editor | KeyboardTarget::Layer
        )
    }

    /// The only field of the drawer. Nobody else wants the keys there.
    fn searchable(&self) -> bool {
        self.keyboard_target() == KeyboardTarget::Shell
            && self.drawer.position >= 0.99
            && !self.shade.engaged()
    }

    /// The deck decides about the presses it accepted.
    fn contest(&mut self) -> &mut crate::gesture::arena::Arena {
        self.wm.lift.arena_mut().unwrap_or(&mut self.router.arena)
    }
}
