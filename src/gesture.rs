use std::time::{Duration, Instant};

const CARD_SCALE: f64 = 0.56;
const EDGE_TRAVEL: f64 = (1. - CARD_SCALE) / 2.;

/// Coordinates are fractions of the output, independent of host-window DPI.
#[derive(Default)]
pub struct Lift {
    pub progress: f64,
    grab: Option<(f64, f64)>,
    settle: Option<(Instant, f64, f64)>,
}
impl Lift {
    pub fn down(&mut self, y: f64) {
        let bottom = (1. + self.scale()) / 2.;
        if y >= 0.90 || (y - bottom).abs() < 0.06 {
            self.settle = None;
            self.grab = Some((y, self.progress));
        }
    }
    pub fn motion(&mut self, y: f64) {
        if let Some((origin, start)) = self.grab {
            self.progress = (start + (origin - y) / EDGE_TRAVEL).clamp(0., 1.);
        }
    }
    pub fn up(&mut self, now: Instant) {
        if self.grab.take().is_some() {
            self.settle = Some((now, self.progress, self.progress.round()));
        }
    }
    pub fn animate(&mut self, now: Instant) -> bool {
        let Some((start, from, to)) = self.settle else {
            return false;
        };
        let t = (now.duration_since(start).as_secs_f64()
            / Duration::from_millis(180).as_secs_f64())
        .min(1.);
        self.progress = to + (from - to) * (1. - t).powi(3);
        if t == 1. {
            self.settle = None;
        }
        true
    }
    pub fn settling(&self) -> bool {
        self.settle.is_some()
    }
    pub fn cancel(&mut self) {
        if let Some((_, start)) = self.grab.take() {
            self.progress = start;
        }
    }
    pub fn scale(&self) -> f64 {
        1. - (1. - CARD_SCALE) * self.progress
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lower_edge_follows_finger_and_cancel_restores() {
        let mut lift = Lift::default();
        lift.down(0.98);
        lift.motion(0.87);
        assert!(((1. + lift.scale()) / 2. - 0.89).abs() < 1e-9);
        lift.cancel();
        assert_eq!(lift.progress, 0.);
    }
    #[test]
    fn regrab_continues_at_displayed_position_and_closes_card() {
        let now = Instant::now();
        let mut lift = Lift::default();
        lift.down(1.);
        lift.motion(0.82);
        lift.up(now);
        lift.animate(now + Duration::from_millis(40));
        let displayed = lift.progress;
        let edge = (1. + lift.scale()) / 2.;
        lift.down(edge);
        lift.motion(edge);
        assert_eq!(lift.progress, displayed);
        lift.motion(1.);
        lift.up(now);
        lift.animate(now + Duration::from_millis(200));
        assert_eq!(lift.progress, 0.);
    }
    #[test]
    fn touch_outside_handle_does_not_move_card() {
        let mut lift = Lift::default();
        lift.down(0.5);
        lift.motion(0.2);
        lift.up(Instant::now());
        assert_eq!(lift.progress, 0.);
    }
}
