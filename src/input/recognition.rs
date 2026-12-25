//! Candidate selection only. This module never sends protocol events or
//! mutates the deck. A claim stays in force until release or cancellation.
use super::Contact;
use crate::gesture::arena::{Arena, Kind};

use crate::gesture::back::{Direction, Extent};

impl Arena {
    pub(super) fn for_client(start: [f64; 2], suppress_back: bool, extent: Extent) -> Self {
        if !suppress_back && extent.at_edge(start) {
            Self::new(&[Kind::Client, Kind::Back])
        } else {
            Self::exclusive(Kind::Client)
        }
    }
    pub(super) fn intercept_back(&mut self, start: [f64; 2], p: [f64; 2], extent: Extent) -> bool {
        match extent.direction(start, p) {
            Direction::Scroll => {
                self.claim(Kind::Client);
                false
            }
            Direction::Inward => self.claim(Kind::Back),
            Direction::Pending => false,
        }
    }
    pub(super) fn for_contact(contact: &Contact) -> Self {
        use Contact::*;
        match contact {
            Client => Self::exclusive(Kind::Client),
            Cover(..) | Pad => Self::exclusive(Kind::Cover),
            Audio(_) => Self::exclusive(Kind::Volume),
            Banner(..) => Self::exclusive(Kind::Banner),
            Power(_) => Self::new(&[Kind::Tap]),
            Light { .. } => Self::exclusive(Kind::Brightness),
            Settings => Self::exclusive(Kind::Settings),
            SettingsEdge { .. } => Self::new(&[Kind::Tap, Kind::Back, Kind::Settings]),
            SideBar(_) => Self::new(&[Kind::Tap, Kind::Back]),
            Shade { .. } => Self::new(&[Kind::Tap, Kind::Shade]),
            Notices { .. } => Self::new(&[Kind::Tap, Kind::Page, Kind::Dismiss, Kind::Shade]),
            HomeEdge { .. } => Self::new(&[Kind::Tap, Kind::HomeEdge]),
            Seek { .. } => Self::new(&[Kind::Tap, Kind::Seek, Kind::Shade]),
            Launcher { home: true, .. } => {
                Self::new(&[Kind::Tap, Kind::Drawer, Kind::Page, Kind::Shade])
            }
            Launcher { .. } => Self::new(&[Kind::Tap, Kind::Drawer, Kind::Page]),
            // The deck supplies its own candidates when it accepted the
            // press. The fallback covers menus and non-interactive cards.
            Card { .. } | Navigation { .. } => Self::new(&[Kind::Tap]),
        }
    }

    pub(super) fn observe(&mut self, contact: &Contact, p: [f64; 2], extent: Extent) {
        if !self.pending() {
            return;
        }
        use Contact::*;
        if let Notices {
            start, spot, reach, ..
        } = contact
        {
            let (dx, dy) = (
                (p[0] - start[0]) * extent.width,
                (p[1] - start[1]) * extent.height,
            );
            if dx.abs().max(dy.abs()) > 8. {
                let aside = dx.abs() > dy.abs();
                // At its end the list lets the shade go.
                self.claim(if aside && spot.is_some() {
                    Kind::Dismiss
                } else if !aside && dy < 0. && !reach.0 {
                    Kind::Shade
                } else {
                    Kind::Page
                });
            }
            return;
        }
        let start = match *contact {
            Card { start, .. }
            | Navigation {
                tap_at: Some(start),
                ..
            }
            | Launcher { start, .. }
            | Shade { start, .. }
            | HomeEdge { start, .. }
            | Seek { start, .. }
            | SettingsEdge { start, .. }
            | SideBar(start) => start,
            _ => return,
        };
        let dx = (p[0] - start[0]).abs();
        let dy = (p[1] - start[1]).abs();
        let decisive = dx.max(dy) > 0.012;
        let drag = dx > 0.025 || dy > 0.016;
        match contact {
            Launcher { home, .. } if decisive => {
                let way = if *home && p[1] > start[1] {
                    Kind::Shade
                } else {
                    Kind::Drawer
                };
                if dy > dx && self.claim(way) {
                    return;
                }
                // Tiny horizontal drift can still end as a tap. It rules
                // out a late jump to vertical scrolling on the next sample.
                self.reject(Kind::Drawer);
                self.reject(Kind::Shade);
                if drag {
                    self.claim(Kind::Page);
                }
            }
            SettingsEdge { .. } | SideBar(_) => match extent.direction(start, p) {
                Direction::Scroll => {
                    if matches!(contact, SettingsEdge { .. }) {
                        self.claim(Kind::Settings);
                    } else {
                        self.cancel();
                    }
                }
                Direction::Inward => {
                    self.claim(Kind::Back);
                }
                Direction::Pending if drag => self.reject(Kind::Tap),
                _ => {}
            },
            Shade { .. } if drag => {
                self.claim(Kind::Shade);
            }
            // Along the line, or away with the shade.
            Seek { .. } => {
                let (x, y) = (dx * extent.width, dy * extent.height);
                if x.max(y) > 8. {
                    self.claim(if y > x { Kind::Shade } else { Kind::Seek });
                }
            }
            HomeEdge { .. } if drag => {
                self.claim(Kind::HomeEdge);
            }
            Card { .. } | Navigation { .. } if decisive => self.reject(Kind::Tap),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scroll_rejects_back_even_after_returning_to_the_edge() {
        for x in [0.01, 0.99] {
            let start = [x, 0.5];
            let mut race = Arena::for_client(start, false, Extent::default());
            assert!(!race.intercept_back(start, [0.5, 0.6], Extent::default()));
            assert!(!race.intercept_back(start, [0.5, 0.5], Extent::default()));
            assert_eq!(race.winner(), Some(Kind::Client));
            assert!(
                Arena::for_client(start, false, Extent::default()).intercept_back(
                    start,
                    [0.5, 0.5],
                    Extent::default()
                )
            );
            assert!(!Arena::for_client(start, true, Extent::default()).accepts(Kind::Back));
        }
    }

    #[test]
    fn launcher_axis_and_tap_rejection_are_sticky() {
        let c = Contact::Launcher {
            start: [0.5, 0.5],
            top: 0.,
            down: std::time::Instant::now(),
            home: false,
        };
        let mut race = Arena::for_contact(&c);
        race.observe(&c, [0.485, 0.5], Extent::default());
        assert!(race.accepts(Kind::Tap));
        assert!(!race.accepts(Kind::Drawer));
        for p in [[0.4, 0.5], [0.5, 0.1], [0.5, 0.5]] {
            race.observe(&c, p, Extent::default());
            assert_eq!(race.winner(), Some(Kind::Page));
            assert!(!race.accepts(Kind::Tap));
        }
    }
}

#[cfg(test)]
mod sequences {
    use super::*;
    use crate::{
        input::{ShellEvent, Touch, TouchPhase},
        state::ShellState,
    };
    use std::time::{Duration, Instant};

    fn settings(t: Instant) -> ShellState {
        let mut s = ShellState::new(false);
        s.show_settings(t);
        s.wm.lift.animate(t + Duration::from_secs(2));
        s.height_dp = 800.;
        s.light.width = 400.;
        s
    }

    #[test]
    fn a_settings_scroll_from_the_edge_replays_the_press_and_never_navigates_back() {
        let t = Instant::now();
        let mut s = settings(t);
        let slot = Some(0).into();
        let start = t + Duration::from_secs(3);
        s.touch(Touch::Down(slot, [0.01, 0.6]), 0, start);
        assert!(s.gesture().accepts(Kind::Back) && s.gesture().accepts(Kind::Settings));
        assert!(s.router.events.is_empty());
        s.touch(
            Touch::Motion(slot, [0.02, 0.5]),
            10000,
            start + Duration::from_millis(10),
        );
        assert_eq!(s.gesture().winner(), Some(Kind::Settings));
        s.touch(
            Touch::Motion(slot, [0.5, 0.6]),
            20000,
            start + Duration::from_millis(20),
        );
        s.touch(Touch::Up(slot), 30000, start + Duration::from_millis(30));
        assert!(matches!(s.router.events.as_slice(), [
            ShellEvent::SettingsTouch([0.01,0.6],TouchPhase::Started,when),
            ShellEvent::SettingsTouch(_,TouchPhase::Moved,_),
            ShellEvent::SettingsTouch(_,TouchPhase::Moved,_),
            ShellEvent::SettingsTouch(_,TouchPhase::Ended,_),
        ] if *when==start));
        assert_eq!(s.gesture().phase(), "completed");
    }

    #[test]
    fn a_slider_excludes_the_shade_until_cancelled() {
        let t = Instant::now();
        let mut s = settings(t);
        s.shade.open(t);
        s.shade.tick(t + Duration::from_secs(1));
        s.down([0.5, 0.16], t);
        assert_eq!(s.gesture().winner(), Some(Kind::Brightness));
        s.motion([0.9, 0.45], t);
        assert_eq!(s.shade.position, 1.);
        assert!(s.light.value > 0.9);
        s.cancel(t);
        assert_eq!(s.gesture().phase(), "cancelled");
        assert!(!s.sliding());
    }

    #[test]
    fn back_claim_consumes_remaining_fingers_and_cancels_the_client_once() {
        use crate::input::ClientEvent::*;
        let t = Instant::now();
        let mut s = ShellState::new(false);
        s.wm.lift.reconcile(1, 0.);
        let first = Some(0).into();
        let second = Some(1).into();
        for event in [
            Touch::Down(first, [0.01, 0.5]),
            Touch::Motion(first, [0.3, 0.5]),
            Touch::Down(second, [0.4, 0.4]),
            Touch::Up(first),
            Touch::Motion(second, [0.8, 0.9]),
            Touch::Up(second),
        ] {
            s.touch(event, 0, t);
        }
        assert!(matches!(
            s.router.client_events.as_slice(),
            [TouchDown(..), CaptureBack, TouchBack(_)]
        ));
        assert!(!s.router.touching());
        assert_eq!(s.gesture().winner(), Some(Kind::Back));
        assert_eq!(s.gesture().phase(), "completed");
    }
}
