//! Geometry only. Recognizers never send input, change focus or start animations.
pub(super) fn at_edge(p: [f64; 2]) -> bool {
    !(0.045..=0.955).contains(&p[0])
}

pub(super) fn inward(start: [f64; 2], p: [f64; 2]) -> bool {
    (p[0] - start[0]) * if start[0] < 0.5 { 1. } else { -1. } > 0.15
}

pub(super) struct Back([f64; 2]);
impl Back {
    pub fn begin(p: [f64; 2], suppress_back: bool) -> Option<Self> {
        (!suppress_back && at_edge(p)).then_some(Self(p))
    }

    /// A vertical scroll permanently gives the sequence to the client.
    pub fn claim(candidate: &mut Option<Self>, p: [f64; 2]) -> bool {
        let Some(Self(start)) = *candidate else {
            return false;
        };
        if (p[1] - start[1]).abs() > 0.04 {
            *candidate = None;
            return false;
        }
        inward(start, p)
    }
}

#[derive(Default, PartialEq, Debug)]
pub(super) enum Axis {
    #[default]
    Pending,
    Horizontal,
    Vertical,
}

#[derive(Default)]
pub(super) struct Movement {
    pub moved: bool,
    pub axis: Axis,
}

impl Movement {
    pub fn observe(&mut self, contact: &super::Contact, p: [f64; 2]) {
        use super::Contact::*;
        match *contact {
            Card { start, .. }
            | Navigation {
                tap_at: Some(start),
            } => self.track(start, p, true),
            SideBar(start)
            | SettingsEdge(start)
            | Launcher { start, .. }
            | Shade { start, .. }
            | HomeEdge { start, .. } => self.track(start, p, false),
            Cover(_)
            | Audio(_)
            | Banner(..)
            | Light { .. }
            | Settings
            | Client
            | Navigation { tap_at: None } => {}
        }
    }

    fn track(&mut self, start: [f64; 2], p: [f64; 2], precise: bool) {
        let dx = (p[0] - start[0]).abs();
        let dy = (p[1] - start[1]).abs();
        if self.axis == Axis::Pending && dx.max(dy) > 0.012 {
            self.axis = if dy > dx {
                Axis::Vertical
            } else {
                Axis::Horizontal
            };
        }
        self.moved |= if precise {
            self.axis != Axis::Pending
        } else {
            dx > 0.025 || dy > 0.016
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scroll_rejects_back_even_after_returning_to_the_edge() {
        for x in [0.01, 0.99] {
            let mut back = Back::begin([x, 0.5], false);
            assert!(!Back::claim(&mut back, [0.5, 0.6]));
            assert!(!Back::claim(&mut back, [0.5, 0.5]));
            assert!(Back::claim(&mut Back::begin([x, 0.5], false), [0.5, 0.5]));
            assert!(Back::begin([x, 0.5], true).is_none());
        }
    }

    #[test]
    fn launcher_axis_and_tap_rejection_are_sticky() {
        let mut movement = Movement::default();
        for p in [[0.4, 0.5], [0.5, 0.1], [0.5, 0.5]] {
            movement.track([0.5, 0.5], p, false);
            assert_eq!(movement.axis, Axis::Horizontal);
            assert!(movement.moved);
        }
    }
}
