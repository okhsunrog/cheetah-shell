//! Navigation recognizers own thresholds, time and the release decision.
//! Lift applies those decisions to card positions and springs.
use super::{
    Destination, Lift,
    arena::{Arena, Kind},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const VELOCITY_WINDOW: Duration = Duration::from_millis(60);
pub(super) const HOLD: Duration = Duration::from_millis(110);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub travel_dp: f64,
    pub hold: Duration,
    pub fling_dp_s: f64,
    pub switch_bias: f64,
    pub spring_rate: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            travel_dp: 36.,
            hold: HOLD,
            fling_dp_s: 1100.,
            switch_bias: 1.2,
            spring_rate: 22.,
        }
    }
}

impl Tuning {
    pub const PARAMETERS: [&'static str; 5] = [
        "hold-ms",
        "travel-dp",
        "fling-dp-s",
        "switch-bias",
        "spring-rate",
    ];

    pub fn value(self, name: &str) -> Option<f64> {
        match name {
            "hold-ms" => Some(self.hold.as_secs_f64() * 1000.),
            "travel-dp" => Some(self.travel_dp),
            "fling-dp-s" => Some(self.fling_dp_s),
            "switch-bias" => Some(self.switch_bias),
            "spring-rate" => Some(self.spring_rate),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, value: f64) -> Result<(), &'static str> {
        match name {
            "hold-ms" if (20. ..=1000.).contains(&value) => {
                self.hold = Duration::from_secs_f64(value / 1000.)
            }
            "travel-dp" if (4. ..=180.).contains(&value) => self.travel_dp = value,
            "fling-dp-s" if (100. ..=8000.).contains(&value) => self.fling_dp_s = value,
            "switch-bias" if (0.25..=4.).contains(&value) => self.switch_bias = value,
            "spring-rate" if (2. ..=80.).contains(&value) => self.spring_rate = value,
            _ => return Err("unknown tuning parameter or value out of range"),
        }
        Ok(())
    }
}

pub(super) struct Grab {
    origin: [f64; 2],
    height_dp: f64,
    last: [f64; 2],
    anchor: [f64; 2],
    still: Instant,
    samples: VecDeque<(Instant, [f64; 2])>,
    pub open: f64,
    pub row: f64,
    pub card: Option<usize>,
    pub overview_edge: bool,
    armed: bool,
    pub held: bool,
    pub arena: Arena,
    tuning: Tuning,
}

pub(super) enum Drag {
    Pending,
    Carousel(f64),
    Dismiss(usize, f64),
    Lift(f64),
}

pub(super) struct Resolution {
    pub destination: Destination,
    pub row: f64,
    pub velocity: [f64; 2],
    pub dismissal: Option<(bool, f64)>,
}

impl Grab {
    pub fn new(
        deck: &Lift,
        origin: [f64; 2],
        height_dp: f64,
        now: Instant,
        overview_edge: bool,
        card: Option<usize>,
    ) -> Self {
        Self {
            origin,
            height_dp,
            last: origin,
            anchor: origin,
            still: now,
            samples: VecDeque::from([(now, origin)]),
            open: deck.progress,
            row: deck.row,
            card,
            overview_edge,
            armed: false,
            held: false,
            arena: Self::contest(card),
            tuning: deck.tuning,
        }
    }

    fn contest(card: Option<usize>) -> Arena {
        if card.is_some() {
            Arena::new(&[Kind::Tap, Kind::Switch, Kind::Lift, Kind::Dismiss])
        } else {
            Arena::new(&[Kind::Tap, Kind::Switch, Kind::Lift])
        }
    }

    pub fn bind(&mut self, card: Option<usize>) {
        if !self.overview_edge && self.arena.pending() {
            self.card = card;
            self.arena = Self::contest(card);
        }
    }

    fn record(&mut self, now: Instant, p: [f64; 2]) {
        self.last = p;
        self.samples.push_back((now, p));
        // Retain the sample spanning the start of the window on sparse input.
        while self
            .samples
            .get(1)
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= VELOCITY_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    pub fn motion(&mut self, p: [f64; 2], row: f64, now: Instant) -> Drag {
        let dx = p[0] - self.origin[0];
        let dy = p[1] - self.origin[1];
        if self.arena.winner() == Some(Kind::Hold) && dx.abs() > 0.012 && dx.abs() > dy.abs() {
            self.arena.handoff(Kind::Switch);
            self.row = row;
        }
        if self.arena.pending() && dx.abs().max(dy.abs()) > 0.012 {
            let winner = if dx.abs() > dy.abs() * self.tuning.switch_bias {
                Kind::Switch
            } else if dy < 0. && self.arena.accepts(Kind::Dismiss) {
                Kind::Dismiss
            } else {
                Kind::Lift
            };
            self.arena.claim(winner);
        }
        self.record(now, p);
        if (p[0] - self.anchor[0])
            .abs()
            .max((p[1] - self.anchor[1]).abs())
            > 0.008
        {
            self.still = now;
            self.anchor = p;
        }
        match self.arena.winner() {
            Some(Kind::Switch) => Drag::Carousel(dx),
            Some(Kind::Dismiss) => self
                .card
                .map_or(Drag::Pending, |i| Drag::Dismiss(i, dy.clamp(-1., 0.))),
            Some(Kind::Lift) => {
                let threshold = self.tuning.travel_dp * if self.armed { 0.75 } else { 1. };
                self.armed = -dy * self.height_dp >= threshold;
                Drag::Lift(dy)
            }
            _ => Drag::Pending,
        }
    }

    pub fn hold_timeout(&self, now: Instant) -> Option<Duration> {
        (self.arena.winner() == Some(Kind::Lift) && self.armed)
            .then(|| (self.still + self.tuning.hold).saturating_duration_since(now))
    }

    pub fn hold(&mut self, now: Instant) -> bool {
        if self.hold_timeout(now) != Some(Duration::ZERO) || !self.arena.handoff(Kind::Hold) {
            return false;
        }
        self.held = true;
        self.origin = self.last;
        // A subsequent carousel fling starts here, with no inherited velocity.
        self.samples.clear();
        self.record(now, self.last);
        true
    }

    pub fn release(mut self, deck: &Lift, now: Instant) -> Resolution {
        self.record(now, self.last);
        let &(t, point) = self.samples.front().unwrap();
        let dt = now.saturating_duration_since(t).as_secs_f64().max(0.008);
        let speed: [f64; 2] = std::array::from_fn(|i| (self.last[i] - point[i]) / dt);
        self.arena.complete(Kind::Tap);
        let mut row = deck.row.round();
        let mut velocity = [0., 0.];
        let mut dismissal = None;
        let destination = match self.arena.winner() {
            Some(Kind::Tap) if deck.mode == Destination::Overview => {
                if let Some(index) = self.card {
                    row = index as f64;
                    Destination::App
                } else {
                    Destination::Home
                }
            }
            Some(Kind::Switch) => {
                let distance = deck.row - self.row;
                let rate = (-speed[0] / deck.stride()).clamp(-8., 8.);
                velocity[0] = rate;
                row = (deck.row + 0.24 * rate).round();
                if deck.mode == Destination::App {
                    row = self.row.round()
                        + if rate.abs() > 0.9 {
                            rate.signum()
                        } else if distance.abs() > 0.2 {
                            distance.signum()
                        } else {
                            0.
                        };
                }
                deck.mode
            }
            Some(Kind::Dismiss) => {
                if let Some(d) = &deck.dismissal {
                    let close = d.offset < -0.18 || (d.offset < -0.045 && speed[1] < -0.85);
                    dismissal = Some((close, speed[1].clamp(-5., 5.)));
                }
                Destination::Overview
            }
            Some(Kind::Hold) => Destination::Overview,
            Some(Kind::Lift) => {
                velocity[1] = if deck.mode == Destination::Home {
                    speed[1]
                } else {
                    -speed[1]
                } / deck.travel();
                self.lift_destination(deck, speed[1])
            }
            _ => deck.mode,
        };
        Resolution {
            destination,
            row,
            velocity,
            dismissal,
        }
    }

    fn lift_destination(&self, deck: &Lift, vy: f64) -> Destination {
        if deck.mode == Destination::Overview {
            if self.armed && self.overview_edge {
                return Destination::Home;
            }
            if self.last[1] - self.origin[1] > 0.05 {
                return if deck.is_empty() {
                    Destination::Home
                } else {
                    Destination::App
                };
            }
            return Destination::Overview;
        }
        if !self.armed {
            return deck.mode;
        }
        if deck.mode == Destination::App && vy * self.height_dp < -self.tuning.fling_dp_s {
            Destination::Home
        } else {
            Destination::Overview
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismiss_and_switch_are_exclusive_and_never_reclassified_by_reversal() {
        let t = Instant::now();
        let mut d = Lift::default();
        d.reconcile(3, 0.);
        d.center_card(1, t);
        d.animate(t + Duration::from_secs(1));
        for (p, expected) in [([0.5, 0.38], Kind::Dismiss), ([0.2, 0.5], Kind::Switch)] {
            let mut grab = Grab::new(&d, [0.5, 0.5], 800., t, false, Some(1));
            grab.motion(p, 1., t);
            assert_eq!(grab.arena.winner(), Some(expected));
            grab.motion([0.95, 0.2], 1., t);
            assert_eq!(grab.arena.winner(), Some(expected));
            assert!(!grab.hold(t + Duration::from_secs(1)));
        }
    }

    #[test]
    fn only_a_recognized_hold_can_transfer_a_lift_to_the_carousel() {
        let t = Instant::now();
        let mut g = Grab::new(&Lift::default(), [0.5, 0.98], 800., t, false, None);
        g.motion([0.5, 0.7], 0., t);
        assert_eq!(g.arena.winner(), Some(Kind::Lift));
        assert!(!g.arena.handoff(Kind::Switch));
        assert!(!g.hold(t + HOLD - Duration::from_millis(1)));
        assert!(g.hold(t + HOLD));
        assert_eq!(g.arena.winner(), Some(Kind::Hold));
        g.motion([0.8, 0.7], 1., t + HOLD);
        assert_eq!(g.arena.winner(), Some(Kind::Switch));
        assert!(!g.arena.handoff(Kind::Hold));
    }
}
