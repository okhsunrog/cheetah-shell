use cheetah_look::Spring;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const CARD: f64 = 0.56;
const LIFT: f64 = (1. - CARD) / 2.;
// Launcher3 quickstep/res/values/dimens.xml uses dp and dp/ms.
const PAUSE_TRAVEL_DP: f64 = 36.;
const FLING_DP_PER_SECOND: f64 = 500.;
const HOLD: Duration = Duration::from_millis(220);

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    Pending,
    Vertical,
    Horizontal,
    Dismiss,
}

struct Grab {
    origin: [f64; 2],
    height_dp: f64,
    last: [f64; 2],
    anchor: [f64; 2],
    still: Instant,
    sample: Instant,
    samples: VecDeque<(Instant, [f64; 2])>,
    open: f64,
    row: f64,
    card: Option<usize>,
    axis: Axis,
    held: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Destination {
    #[default]
    App,
    Overview,
    Home,
}
impl Destination {
    fn progress(self) -> f64 {
        match self {
            Self::App => 0.,
            Self::Overview => 1.,
            Self::Home => 2.,
        }
    }
}

struct Dismissal {
    index: usize,
    offset: f64,
    spring: Spring,
}

/// Positions are measured in app work-area widths and heights. Open goes from
/// fullscreen (0) through overview (1) to the home screen (2).
#[derive(Default)]
pub struct Lift {
    pub progress: f64,
    pub row: f64,
    count: usize,
    dismissal: Option<Dismissal>,
    pub close_request: Option<usize>,
    grab: Option<Grab>,
    open_spring: Spring,
    row_spring: Spring,
    tick: Option<Instant>,
    /// Stable mode to return to when a drag is cancelled.
    mode: Destination,
}

impl Lift {
    pub fn reconcile(&mut self, count: usize, shift: f64) {
        // Card indices are only valid for the mapped list used for hit testing.
        if self.dismissal.take().is_some() {
            self.grab = None;
        }
        if let Some(g) = &mut self.grab {
            g.card = None;
        }
        self.count = count;
        let adjust = |x: f64| (x + shift).clamp(0., count.saturating_sub(1) as f64);
        self.row = adjust(self.row);
        self.row_spring.target = adjust(self.row_spring.target);
        if let Some(grab) = &mut self.grab {
            grab.row = adjust(grab.row);
        }
    }

    pub fn scale(&self) -> f64 {
        (1. - (1. - CARD) * self.progress.min(1.)) * (2. - self.progress).clamp(0., 1.)
    }
    fn stride(&self) -> f64 {
        self.scale().max(CARD) + 0.04
    }
    pub fn center_x(&self, index: usize) -> f64 {
        0.5 + (index as f64 - self.row) * self.stride()
    }
    pub fn active_index(&self) -> Option<usize> {
        (self.mode == Destination::App
            && self.count > 0
            && self.progress == 0.
            && self.row.fract() == 0.)
            .then_some(self.row as usize)
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn in_overview(&self) -> bool {
        self.mode == Destination::Overview && self.count > 0
    }
    pub fn home_visible(&self) -> bool {
        self.count == 0 || self.mode == Destination::Home && self.progress > 1.5
    }
    pub fn open_app(&mut self, index: usize, now: Instant) {
        self.row = index as f64;
        self.grab = None;
        self.settle(Destination::App, self.row, [0.; 2], now);
    }
    fn card_at(&self, x: f64, y: f64) -> Option<usize> {
        let index = (self.row + (x - 0.5) / self.stride()).round();
        (index >= 0.
            && index < self.count as f64
            && (x - self.center_x(index as usize)).abs() <= self.scale() / 2.
            && (y - 0.5).abs() <= self.scale() / 2.)
            .then_some(index as usize)
    }
    pub fn card_offset(&self, index: usize) -> f64 {
        self.dismissal
            .as_ref()
            .filter(|d| d.index == index)
            .map_or(0., |d| d.offset)
    }
    pub fn down(&mut self, x: f64, y: f64, height_dp: f64, now: Instant) {
        let bottom = (1. + self.scale()) / 2.;
        if self.grab.is_some()
            || self.dismissal.is_some()
            || !(0. ..=1.).contains(&x)
            || !(0. ..=1.).contains(&y)
            || !(y >= 0.90 || (y - bottom).abs() < 0.06 || self.mode == Destination::Overview)
        {
            return;
        }
        self.tick = None;
        self.grab = Some(Grab {
            origin: [x, y],
            height_dp,
            last: [x, y],
            anchor: [x, y],
            still: now,
            sample: now,
            samples: VecDeque::from([(now, [x, y])]),
            open: self.progress,
            row: self.row,
            card: if self.mode == Destination::Overview {
                self.card_at(x, y)
            } else {
                None
            },
            axis: Axis::Pending,
            held: false,
        });
    }
    pub fn motion(&mut self, x: f64, y: f64, now: Instant) {
        let stride = self.stride();
        let Some(g) = &mut self.grab else { return };
        let dx = x - g.origin[0];
        let dy = y - g.origin[1];
        if g.held && g.axis == Axis::Vertical && dx.abs() > 0.012 && dx.abs() > dy.abs() {
            g.axis = Axis::Horizontal;
            g.row = self.row;
        }
        if g.axis == Axis::Pending && dx.abs().max(dy.abs()) > 0.012 {
            g.axis = if dx.abs() > dy.abs() * 1.2 {
                Axis::Horizontal
            } else if dy < 0.
                && let Some(index) = g.card
            {
                self.dismissal = Some(Dismissal {
                    index,
                    offset: 0.,
                    spring: Spring::default(),
                });
                Axis::Dismiss
            } else {
                Axis::Vertical
            };
        }
        while g
            .samples
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_millis(100))
        {
            g.samples.pop_front();
        }
        g.samples.push_back((now, [x, y]));
        g.last = [x, y];
        g.sample = now;
        if (x - g.anchor[0]).abs().max((y - g.anchor[1]).abs()) > 0.008 {
            g.still = now;
            g.anchor = [x, y];
        }
        match g.axis {
            Axis::Dismiss => {
                if let Some(d) = &mut self.dismissal {
                    d.offset = dy.clamp(-1., 0.);
                }
            }
            Axis::Vertical if !g.held => {
                self.progress = if self.mode == Destination::Home && g.open >= 1. {
                    (g.open + dy / LIFT).clamp(1., 2.)
                } else {
                    (g.open - dy / LIFT).clamp(0., 1.)
                };
            }
            Axis::Horizontal => {
                let position = g.row - dx / stride;
                let edge = position.clamp(0., self.count.saturating_sub(1) as f64);
                let past = position - edge;
                self.row = edge + past / (2. + past.abs() * 6.);
            }
            _ => {}
        }
    }
    pub fn up(&mut self, now: Instant) {
        self.animate(now);
        let Some(g) = self.grab.take() else { return };
        let mut speed = [0.; 2];
        if now.duration_since(g.sample) <= Duration::from_millis(90)
            && let Some(&(t, point)) = g.samples.front()
        {
            let dt = now.duration_since(t).as_secs_f64().max(0.008);
            for (i, v) in speed.iter_mut().enumerate() {
                *v = (g.last[i] - point[i]) / dt;
            }
        }
        let vx = if g.axis == Axis::Horizontal {
            speed[0]
        } else {
            0.
        };
        let vy = if g.axis == Axis::Vertical && !g.held {
            speed[1]
        } else {
            0.
        };
        let mut row = self.row.round();
        let mode = match g.axis {
            Axis::Pending if self.mode == Destination::Overview => {
                if let Some(index) = self.card_at(g.last[0], g.last[1]) {
                    row = index as f64;
                    Destination::App
                } else {
                    Destination::Home
                }
            }
            Axis::Horizontal => {
                let distance = self.row - g.row;
                let rate = (-vx / self.stride()).clamp(-8., 8.);
                row = (self.row + 0.24 * rate).round();
                if self.mode == Destination::App {
                    row = g.row.round()
                        + if distance.abs() > 0.2 || rate.abs() > 0.9 {
                            if rate.abs() > 0.9 {
                                rate.signum()
                            } else {
                                distance.signum()
                            }
                        } else {
                            0.
                        };
                }
                self.mode
            }
            Axis::Dismiss => {
                if let Some(d) = &mut self.dismissal {
                    let close = d.offset < -0.18 || (d.offset < -0.045 && speed[1] < -0.85);
                    d.spring.target = if close { -1. } else { 0. };
                    d.spring.velocity = speed[1].clamp(-5., 5.);
                }
                Destination::Overview
            }
            Axis::Vertical if g.held => Destination::Overview,
            Axis::Vertical if self.mode == Destination::Home => {
                if self.progress < 1.8 {
                    Destination::Overview
                } else {
                    Destination::Home
                }
            }
            Axis::Vertical if self.mode == Destination::Overview => {
                if g.last[1] - g.origin[1] > 0.05 {
                    Destination::App
                } else {
                    Destination::Overview
                }
            }
            Axis::Vertical
                if self.progress >= 0.5
                    || (self.progress > 0.15 && vy * g.height_dp < -FLING_DP_PER_SECOND) =>
            {
                Destination::Home
            }
            _ => self.mode,
        };
        self.settle(
            mode,
            row,
            [
                -vx / self.stride(),
                if self.mode == Destination::Home {
                    vy / LIFT
                } else {
                    -vy / LIFT
                },
            ],
            now,
        );
    }
    fn settle(&mut self, mode: Destination, row: f64, velocity: [f64; 2], now: Instant) {
        self.mode = mode;
        self.open_spring = Spring {
            target: mode.progress(),
            velocity: velocity[1].clamp(-7., 7.),
        };
        self.row_spring = Spring {
            target: row.clamp(0., self.count.saturating_sub(1) as f64),
            velocity: velocity[0].clamp(-8., 8.),
        };
        self.tick = Some(now);
    }
    pub fn animate(&mut self, now: Instant) -> bool {
        if let Some(g) = &mut self.grab
            && g.axis == Axis::Vertical
            && !g.held
            && self.mode == Destination::App
            && (g.origin[1] - g.last[1]) * g.height_dp >= PAUSE_TRAVEL_DP
            && now.duration_since(g.still) >= HOLD
        {
            g.held = true;
            g.origin = g.last;
            self.mode = Destination::Overview;
            self.settle_hold(now);
            return true;
        }
        let Some(previous) = self.tick else {
            return false;
        };
        let dt = now.duration_since(previous).as_secs_f64();
        let open = self.open_spring.step(&mut self.progress, dt);
        let row_held = self
            .grab
            .as_ref()
            .is_some_and(|g| g.axis == Axis::Horizontal);
        let row = !row_held && self.row_spring.step(&mut self.row, dt);
        self.progress = self.progress.clamp(0., 2.);
        let dismiss = if let Some(d) = &mut self.dismissal {
            let moving = d.spring.step(&mut d.offset, dt);
            if d.spring.target < 0. && d.offset <= -0.8 {
                self.close_request = Some(d.index);
                // The application can defer or refuse close, e.g. for unsaved work.
                d.spring = Spring::default();
                true
            } else if !moving {
                self.dismissal = None;
                false
            } else {
                true
            }
        } else {
            false
        };
        self.tick = (open || row || dismiss).then_some(now);
        true
    }
    fn settle_hold(&mut self, now: Instant) {
        self.open_spring = Spring {
            target: 1.,
            velocity: 0.,
        };
        self.row_spring = Spring {
            target: self.row.round(),
            velocity: 0.,
        };
        self.tick = Some(now);
    }
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.tick.is_some() {
            return Some(Duration::from_millis(8));
        }
        let g = self.grab.as_ref()?;
        (self.mode == Destination::App
            && g.axis == Axis::Vertical
            && !g.held
            && (g.origin[1] - g.last[1]) * g.height_dp >= PAUSE_TRAVEL_DP)
            .then(|| (g.still + HOLD).saturating_duration_since(now))
    }
    pub fn cancel(&mut self) {
        if let Some(g) = self.grab.take() {
            self.settle(self.mode, g.row.round(), [0.; 2], Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn deck() -> Lift {
        let mut d = Lift::default();
        d.reconcile(3, 0.);
        d
    }
    #[test]
    fn only_a_committed_upward_drag_closes_the_touched_card() {
        let t = Instant::now();
        for (dy, cancel, changed, expected) in [
            (-0.25, false, false, Some(1)),
            (-0.03, false, false, None),
            (-0.25, true, false, None),
            (-0.25, false, true, None),
        ] {
            let mut d = deck();
            d.mode = Destination::Overview;
            d.progress = 1.;
            d.down(0.94, 0.6, 850., t); // The visible part of the neighbouring card.
            let release = t + Duration::from_millis(300);
            d.motion(0.94, 0.6 + dy, release);
            assert!((d.card_offset(1) - dy).abs() < 1e-8);
            assert_eq!(d.card_offset(0), 0.);
            if cancel {
                d.cancel();
            } else {
                d.up(release);
            }
            if changed {
                d.reconcile(2, 0.);
            }
            d.animate(t + Duration::from_secs(2));
            assert_eq!(d.close_request.take(), expected);
            d.animate(t + Duration::from_secs(4));
            assert!(d.dismissal.is_none());
            assert!(d.close_request.is_none());
        }
    }
    #[test]
    fn overview_pause_has_the_same_travel_in_portrait_and_landscape() {
        let start = Instant::now();
        for height in [380., 850.] {
            for (travel, expected) in [(34., Destination::App), (38., Destination::Overview)] {
                let mut deck = deck();
                deck.down(0.5, 0.98, height, start);
                deck.motion(
                    0.5,
                    0.98 - travel / height,
                    start + Duration::from_millis(50),
                );
                deck.animate(start + Duration::from_millis(300));
                assert_eq!(deck.mode, expected);
            }
        }
    }
    #[test]
    fn held_lift_opens_without_another_input_event() {
        let mut d = deck();
        let t = Instant::now();
        d.down(0.5, 0.98, 850., t);
        d.motion(0.5, 0.87, t + Duration::from_millis(50));
        assert!(((1. + d.scale()) / 2. - 0.89).abs() < 1e-8);
        d.animate(t + Duration::from_millis(280));
        d.animate(t + Duration::from_secs(1));
        assert_eq!(d.progress, 1.);
        d.up(t + Duration::from_secs(1));
        assert_eq!(d.mode, Destination::Overview);
    }
    #[test]
    fn fling_goes_home_and_a_new_contact_catches_the_row() {
        let mut d = deck();
        let t = Instant::now();
        let end = t + Duration::from_millis(80);
        d.down(0.5, 0.98, 850., t);
        d.motion(0.5, 0.80, end);
        d.up(end);
        assert_eq!(d.mode, Destination::Home);
        let mut d = deck();
        d.down(0.9, 0.98, 850., t);
        d.motion(0.55, 0.98, end);
        d.up(end);
        d.animate(end + Duration::from_millis(30));
        let caught = d.row;
        d.down(0.5, 0.98, 850., end + Duration::from_millis(40));
        d.animate(end + Duration::from_secs(1));
        assert_eq!(d.row, caught);
    }
    #[test]
    fn continuous_lift_hold_and_scrub_keeps_the_row_under_the_finger() {
        let mut d = deck();
        let t = Instant::now();
        d.down(0.8, 0.98, 850., t);
        d.motion(0.8, 0.83, t + Duration::from_millis(40));
        d.animate(t + Duration::from_millis(270));
        d.motion(0.35, 0.83, t + Duration::from_millis(290));
        let caught = d.row;
        assert!(caught > 0.5);
        d.animate(t + Duration::from_millis(310));
        assert_eq!(d.row, caught);
        d.up(t + Duration::from_millis(450));
        d.animate(t + Duration::from_secs(2));
        assert_eq!((d.progress, d.row), (1., 1.));
    }
    #[test]
    fn cancelled_drag_returns_and_an_outside_touch_is_ignored() {
        let mut d = deck();
        let t = Instant::now();
        d.down(0.5, 0.4, 850., t);
        d.motion(0.5, 0.1, t);
        assert_eq!(d.progress, 0.);
        d.down(0.5, 0.98, 850., t);
        d.motion(0.5, 0.82, t);
        d.cancel();
        d.animate(t + Duration::from_secs(2));
        assert_eq!(d.progress, 0.);
    }
}
