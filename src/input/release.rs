//! Decide how to finish an interaction without mutating the scene. Complete
//! or roll back the drag before delivering the action it produced.
use super::{Contact, Kind, Layer, ShellEvent, ShellState, TouchPhase};
use std::time::{Duration, Instant};

pub(super) enum Motion {
    None,
    ResetCover,
    LeaveLine,
    CancelDeck,
    FinishDeck,
    CancelDrawer,
    FinishDrawer(f64),
    CancelShade,
    FinishShade(f64),
}

pub(super) enum Action {
    None,
    Uncover,
    LeavePad,
    ReleaseKey,
    Media(crate::media::Order),
    Volume { mute: bool },
    Brightness(f64),
    Home,
    LeaveOverview,
    ClearSelection,
    ClosePowerMenu,
    OpenShade,
    CloseShade,
    Shell(ShellEvent),
    SettingsTap([f64; 2], Instant),
    ClientBack,
    ClientTap([f64; 2]),
    ReleaseButton,
}

pub(super) struct Finish {
    pub motion: Motion,
    pub action: Action,
}

impl Finish {
    fn new(motion: Motion, action: Action) -> Self {
        Self { motion, action }
    }

    pub fn cancel(contact: Contact, p: [f64; 2], now: Instant) -> Self {
        match contact {
            Contact::Settings => Self::new(
                Motion::None,
                Action::Shell(ShellEvent::SettingsTouch(p, TouchPhase::Cancelled, now)),
            ),
            Contact::Client => Self::new(Motion::None, Action::ReleaseButton),
            Contact::HomeEdge { shade: true, .. } | Contact::Shade { .. } => {
                Self::new(Motion::CancelShade, Action::None)
            }
            Contact::HomeEdge { shade: false, .. } | Contact::Launcher { .. } => {
                Self::new(Motion::CancelDrawer, Action::None)
            }
            Contact::Navigation { .. } | Contact::Card { .. } => {
                Self::new(Motion::CancelDeck, Action::None)
            }
            Contact::Cover(..) => Self::new(Motion::ResetCover, Action::None),
            Contact::Seek { .. } => Self::new(Motion::LeaveLine, Action::None),
            Contact::Pad => Self::new(Motion::None, Action::ReleaseKey),
            Contact::Audio(_)
            | Contact::Light { .. }
            | Contact::Power(_)
            | Contact::Banner(..)
            | Contact::SettingsEdge { .. }
            | Contact::SideBar(_) => Self::new(Motion::None, Action::None),
        }
    }
}

impl ShellState {
    pub(super) fn release(&self, contact: Contact, now: Instant) -> Finish {
        let p = self.router.pointer;
        if self.gesture().winner() == Some(Kind::Keyboard) {
            // The hold has done its work. Leave the scene where it was.
            return Finish::cancel(contact, p, now);
        }
        let moved = !self.gesture().accepts(Kind::Tap);
        let action = match contact {
            Contact::Cover(start, press) => {
                let up = (start[1] - p[1]) * self.height_dp;
                // Down again puts the keys of the PIN away.
                let along = if self.pin.open() { -up } else { up };
                let swipe = !self.dark()
                    && along >= 68.
                    && along > ((p[0] - start[0]) * self.light.width).abs();
                return Finish::new(
                    Motion::ResetCover,
                    match swipe {
                        true if self.pin.open() => Action::LeavePad,
                        true => Action::Uncover,
                        false => {
                            let shown = self.shown();
                            let frame = shown.as_ref().and_then(|s| s.shell.as_ref());
                            press
                                .filter(|press| self.media_hit(p, frame) == Some(*press))
                                .map_or(Action::None, |press| {
                                    Action::Media(crate::media::Order::Card(press.command))
                                })
                        }
                    },
                );
            }
            Contact::Seek { turn, .. } => {
                let there = self.media.shown && self.media.turn == turn;
                let seeks = !moved || self.router.arena.winner() == Some(Kind::Seek);
                return Finish::new(
                    Motion::LeaveLine,
                    if there && seeks {
                        let part = self.media.part(p[0] * self.light.width);
                        Action::Media(crate::media::Order::Line(part))
                    } else {
                        Action::None
                    },
                );
            }
            Contact::Pad => Action::ReleaseKey,
            Contact::Audio(mute) => Action::Volume {
                mute: mute
                    && matches!(
                        self.displayed_hit(p),
                        Some(crate::system::Hit::Volume { mute: true })
                    ),
            },
            Contact::Banner(banner, close, start) if self.notices.contains(banner) => {
                use crate::notifications::{Action as Notice, Request};
                let dx = ((p[0] - start[0]) * self.light.width).abs();
                let action = if close || dx > 54. {
                    Notice::Dismiss(banner.id)
                } else if (p[1] - start[1]) * self.height_dp > 35. {
                    Notice::Expand(banner.id)
                } else if (start[1] - p[1]) * self.height_dp > 20. {
                    Notice::Hide(banner.id)
                } else {
                    Notice::Invoke(banner.id, "default".into())
                };
                Action::Shell(ShellEvent::Notice(Request::At(banner.revision, action)))
            }
            Contact::Banner(..) => Action::None,
            // Lift on the row that took the press. Anywhere else on the
            // dimmed scene dismisses, a slide off a row does nothing.
            Contact::Power(Some(choice))
                if self.displayed_hit(p)
                    == Some(crate::system::Hit::Power(
                        crate::power_menu::Menu::Ready,
                        Some(choice),
                    )) =>
            {
                Action::Shell(ShellEvent::Power(choice))
            }
            Contact::Power(Some(_)) => Action::None,
            Contact::Power(None) => Action::ClosePowerMenu,
            Contact::Light { .. } => Action::Brightness(p[0]),
            Contact::HomeEdge { start, shade } => {
                let travel = start[1] - p[1];
                if travel * self.height_dp >= 32. && travel > (p[0] - start[0]).abs() {
                    return Finish::new(Motion::None, Action::Home);
                }
                if shade && !moved && self.on_handle(p) {
                    Action::CloseShade
                } else {
                    return Finish::new(
                        if shade {
                            Motion::CancelShade
                        } else {
                            Motion::CancelDrawer
                        },
                        Action::None,
                    );
                }
            }
            Contact::Card { hit, modal, .. } => {
                if moved && !modal {
                    return Finish::new(Motion::FinishDeck, Action::None);
                }
                let action = if !moved && let Some(point) = hit.and_then(|h| h.resolve(&self.cards))
                {
                    Action::Shell(ShellEvent::Tap(point, Layer::Recents, false))
                } else {
                    Action::ClearSelection
                };
                return Finish::new(Motion::CancelDeck, action);
            }
            Contact::Settings => {
                Action::Shell(ShellEvent::SettingsTouch(p, TouchPhase::Ended, now))
            }
            Contact::SettingsEdge { start, down } => {
                if self.router.arena.winner() == Some(Kind::Back) && self.router.back.armed() {
                    Action::Shell(ShellEvent::SettingsBack)
                } else if !moved {
                    Action::SettingsTap(start, down)
                } else {
                    Action::None
                }
            }
            Contact::SideBar(start) => self.side_action(start, p),
            Contact::Shade { open, revision, .. } => {
                // A tap is synthesized at release. Never let Slint hit a newly
                // inserted or reordered button at the original coordinates.
                let action = if open && !moved && p[1] >= 0. && revision == self.notices.revision {
                    Action::Shell(ShellEvent::Tap(p, Layer::Shade, false))
                } else {
                    Action::None
                };
                return Finish::new(Motion::FinishShade(p[1]), action);
            }
            Contact::Launcher {
                start, down, top, ..
            } => {
                if self.router.arena.winner() == Some(Kind::Drawer) {
                    let travel = 1. - self.wm.lift.sheet_fraction();
                    return Finish::new(Motion::FinishDrawer(-p[1] / travel), Action::None);
                }
                return Finish::new(
                    Motion::CancelDrawer,
                    self.launcher_action(start, p, top, now.duration_since(down)),
                );
            }
            Contact::Navigation { tap_at } => {
                let tap = tap_at
                    .filter(|_| !moved)
                    .map_or(Action::None, Action::ClientTap);
                return Finish::new(Motion::FinishDeck, tap);
            }
            Contact::Client => Action::ReleaseButton,
        };
        Finish::new(Motion::None, action)
    }

    fn side_action(&self, start: [f64; 2], p: [f64; 2]) -> Action {
        if self.gesture().accepts(Kind::Tap) {
            return if self.shade.position > 0. {
                Action::CloseShade
            } else {
                Action::OpenShade
            };
        }
        if self.router.arena.winner() != Some(Kind::Back)
            || !self.router.back.armed()
            || self.shade.engaged()
        {
            return Action::None;
        }
        if self.settings_active() {
            Action::Shell(ShellEvent::SettingsBack)
        } else if (p[1] - start[1]).abs() < 0.10
            && self.wm.lift.active_index().is_some()
            && !self.drawer.engaged()
        {
            Action::ClientBack
        } else {
            Action::None
        }
    }

    fn launcher_action(&self, start: [f64; 2], p: [f64; 2], top: f64, elapsed: Duration) -> Action {
        if !self.gesture().accepts(Kind::Tap) {
            return if top < 0.01 && (p[0] - start[0]).abs() > 0.12 {
                Action::Shell(ShellEvent::Page(if p[0] < start[0] { 1 } else { -1 }))
            } else {
                Action::None
            };
        }
        let held = elapsed >= Duration::from_millis(450);
        if self.wm.lift.in_overview() && top > 0. && p[1] >= 1. - self.wm.lift.rise {
            // Memory gauges have no tap action.
            Action::None
        } else if p[1] >= top {
            Action::Shell(ShellEvent::Tap([p[0], p[1] - top], Layer::Drawer, held))
        } else if self.wm.lift.in_overview() {
            Action::LeaveOverview
        } else if self.wm.lift.home_visible()
            && (self.pins_top..self.pins_top + self.pins_height).contains(&p[1])
        {
            Action::Shell(ShellEvent::Tap(
                [p[0], p[1] - self.pins_top],
                Layer::Shortcuts,
                held,
            ))
        } else {
            Action::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{ClientEvent, Touch};

    #[test]
    fn replacement_banner_cannot_receive_an_old_press() {
        let mut input = ShellState::new(false);
        input.notices.banner = Some(crate::notifications::NoticeId(22));
        let result = input.release(
            Contact::Banner(
                crate::system::Banner {
                    id: crate::notifications::NoticeId(11),
                    revision: input.notices.revision,
                },
                false,
                [0.5, 0.1],
            ),
            Instant::now(),
        );
        assert!(matches!(result.action, Action::None));
    }

    #[test]
    fn cancelling_a_sheet_never_activates_its_controls() {
        let now = Instant::now();
        let p = [0.4, 0.45];
        for contact in [
            Contact::Shade {
                open: true,
                revision: Default::default(),
                start: p,
            },
            Contact::Launcher {
                down: now,
                start: p,
                top: 0.,
                home: false,
            },
            Contact::HomeEdge {
                start: p,
                shade: true,
            },
        ] {
            let finish = Finish::cancel(contact, p, now);
            assert!(matches!(
                finish.motion,
                Motion::CancelShade | Motion::CancelDrawer
            ));
            assert!(matches!(finish.action, Action::None));
        }
    }

    #[test]
    fn a_vertical_launcher_drag_cannot_also_change_page() {
        let mut input = ShellState::new(false);
        let now = Instant::now();
        let contact = Contact::Launcher {
            start: [0.5, 0.6],
            down: now,
            top: 0.,
            home: false,
        };
        input.router.arena = super::super::Arena::for_contact(&contact);
        input
            .router
            .arena
            .observe(&contact, [0.5, 0.4], Default::default());
        input.router.pointer = [0.1, 0.5];
        input
            .router
            .arena
            .observe(&contact, input.router.pointer, Default::default());
        let result = input.release(contact, now);
        assert!(matches!(result.motion, Motion::FinishDrawer(_)));
        assert!(matches!(result.action, Action::None));
        assert!(input.router.events.is_empty());
    }

    #[test]
    fn deferred_tap_keeps_its_slot_and_times_unless_revoked() {
        let now = Instant::now();
        let slot = Some(3).into();
        for revoke in [false, true] {
            let mut input = ShellState::new(false);
            input.wm.lift.reconcile(1, 0.);
            input.height_dp = 800.;
            input.handle_top = 0.96;
            input.handle_x = [0.4, 0.6];
            input.touch(Touch::Down(slot, [0.9, 0.98]), 11000, now);
            input.router.client_events.clear();
            if revoke {
                input.router.forget_client_touch();
            }
            input.touch(Touch::Up(slot), 73000, now + Duration::from_millis(62));
            if revoke {
                assert!(matches!(
                    input.router.client_events.as_slice(),
                    [ClientEvent::Leave]
                ));
            } else {
                assert!(matches!(input.router.client_events.as_slice(), [
                    ClientEvent::TouchDown(a, [0.9, 0.98], 11),
                    ClientEvent::TouchFrame,
                    ClientEvent::TouchUp(b, 73),
                    ClientEvent::Leave,
                ] if *a == slot && *b == slot));
            }
        }
    }
}
