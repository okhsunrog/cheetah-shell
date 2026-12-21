//! One distance model for application touch, the Settings edge and the side strip.
//! Taking ownership and committing Back are separate decisions. After capture
//! a reversal cancels Back without resurrecting the client's cancelled stream.
use std::time::{Duration, Instant};

const EDGE: f64 = 20.;
const CLAIM: f64 = 16.;
const VERTICAL_LIMIT: f64 = 32.;
const ARM: f64 = 56.;
const DISARM: f64 = 40.;
const RETRACT: Duration = Duration::from_millis(145);

#[derive(Clone, Copy, Debug)]
pub struct Extent {
    pub width: f64,
    pub height: f64,
}
impl Default for Extent {
    fn default() -> Self {
        Self {
            width: 411.,
            height: 850.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Pending,
    Inward,
    Scroll,
}

impl Extent {
    pub fn at_edge(self, p: [f64; 2]) -> bool {
        p[0].min(1. - p[0]) * self.width < EDGE
    }

    fn travel(self, start: [f64; 2], p: [f64; 2]) -> f64 {
        (p[0] - start[0]) * self.width * if start[0] < 0.5 { 1. } else { -1. }
    }

    pub fn direction(self, start: [f64; 2], p: [f64; 2]) -> Direction {
        let dx = self.travel(start, p);
        let dy = (p[1] - start[1]).abs() * self.height;
        // Batched motion can jump straight past both thresholds. A large
        // vertical excursion already belongs to the scrolling client.
        if dy > VERTICAL_LIMIT {
            Direction::Scroll
        } else if dx >= CLAIM && dx > dy * 1.25 {
            Direction::Inward
        } else if dy >= CLAIM || dx <= -CLAIM {
            Direction::Scroll
        } else {
            Direction::Pending
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Indicator {
    pub right: bool,
    pub y: f64,
    pub progress: f64,
    pub armed: bool,
    pub opacity: f64,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Drag {
        indicator: Indicator,
        ticked: bool,
    },
    Retract {
        from: Indicator,
        start: Instant,
        remaining: f64,
    },
}

#[derive(Default)]
pub struct Back {
    pub extent: Extent,
    phase: Phase,
    /// Edge counter survives motion and release in one dispatch batch.
    pub pulses: u64,
}

impl Back {
    pub fn drag(&mut self, start: [f64; 2], p: [f64; 2]) {
        let distance = self.extent.travel(start, p);
        let (previous, ticked) = match self.phase {
            Phase::Drag { indicator, ticked } => (indicator.armed, ticked),
            _ => (false, false),
        };
        let armed = distance >= if previous { DISARM } else { ARM };
        if armed && !ticked {
            self.pulses = self.pulses.wrapping_add(1);
        }
        let indicator = Indicator {
            right: start[0] > 0.5,
            y: start[1] + (p[1] - start[1]) * 0.36,
            progress: (distance / ARM).clamp(0., 1.),
            armed,
            opacity: 1.,
        };
        self.phase = Phase::Drag {
            indicator,
            ticked: ticked || armed,
        };
    }
    pub fn armed(&self) -> bool {
        matches!(
            self.phase,
            Phase::Drag {
                indicator: Indicator { armed: true, .. },
                ..
            }
        )
    }
    pub fn finish(&mut self, now: Instant) {
        if let Phase::Drag { indicator, .. } = self.phase {
            self.phase = Phase::Retract {
                from: indicator,
                start: now,
                remaining: 1.,
            };
        }
    }
    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }
    pub fn animating(&self) -> bool {
        matches!(self.phase, Phase::Retract { .. })
    }
    pub fn tick(&mut self, now: Instant) {
        if let Phase::Retract {
            start, remaining, ..
        } = &mut self.phase
        {
            let t = now.saturating_duration_since(*start).as_secs_f64() / RETRACT.as_secs_f64();
            if t >= 1. {
                self.cancel();
            } else {
                *remaining = (1. - t).powi(2);
            }
        }
    }
    pub fn indicator(&self) -> Option<Indicator> {
        match self.phase {
            Phase::Idle => None,
            Phase::Drag { indicator, .. } => Some(indicator),
            Phase::Retract {
                from, remaining, ..
            } => Some(Indicator {
                progress: from.progress * remaining,
                opacity: remaining,
                ..from
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hysteresis_and_one_tick_survive_reversal_on_both_edges() {
        for width in [360., 411., 850.] {
            for right in [false, true] {
                let mut b = Back::default();
                b.extent.width = width;
                let pos = |d: f64| [if right { 1. - d / width } else { d / width }, 0.5];
                for (d, armed) in [
                    (22., false),
                    (59., true),
                    (49., true),
                    (30., false),
                    (61., true),
                ] {
                    b.drag(pos(1.), pos(d));
                    assert_eq!(b.armed(), armed);
                    assert_eq!(b.indicator().unwrap().right, right);
                }
                assert_eq!(b.pulses, 1);
                let now = Instant::now();
                b.finish(now);
                b.tick(now + RETRACT / 2);
                assert!(b.indicator().unwrap().opacity < 1.);
                b.tick(now + RETRACT);
                assert!(b.indicator().is_none() && !b.animating());
            }
        }
    }
}
