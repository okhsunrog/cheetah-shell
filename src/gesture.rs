use cheetah_look::Spring;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const CARD: f64 = 0.70;
pub const NAVIGATION_HEIGHT_DP: f64 = 34.;
const OVERVIEW_TRAVEL_DP: f64 = 36.;
const OVERVIEW_CANCEL_DP: f64 = 27.;
const HOME_FLING_DP_PER_SECOND: f64 = 1100.;
const VELOCITY_WINDOW: Duration = Duration::from_millis(60);
const HOLD: Duration = Duration::from_millis(110);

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
    samples: VecDeque<(Instant, [f64; 2])>,
    open: f64,
    row: f64,
    card: Option<usize>,
    overview_edge: bool,
    axis: Axis,
    overview_armed: bool,
    held: bool,
}

impl Grab {
    fn record(&mut self, now: Instant, point: [f64; 2]) {
        self.last = point;
        self.samples.push_back((now, point));
        // Keep the sample spanning the start of the window, including on sparse input.
        while self
            .samples
            .get(1)
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= VELOCITY_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    fn release_velocity(&mut self, now: Instant) -> [f64; 2] {
        // Touch-up carries no coordinates. Time since the last motion is part of the stop.
        self.record(now, self.last);
        let &(t, point) = self.samples.front().unwrap();
        let dt = now.saturating_duration_since(t).as_secs_f64().max(0.008);
        std::array::from_fn(|i| (self.last[i] - point[i]) / dt)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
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
pub struct Lift {
    pub progress: f64,
    pub row: f64,
    count: usize,
    pub shelf: f64,
    pub rise: f64,
    dismissal: Option<Dismissal>,
    pub close_request: Option<usize>,
    grab: Option<Grab>,
    open_spring: Spring,
    row_spring: Spring,
    tick: Option<Instant>,
    /// Stable mode to return to when a drag is cancelled.
    mode: Destination,
}

impl Default for Lift {
    fn default() -> Self {
        Self {
            mode: Destination::Home,
            progress: Destination::Home.progress(),
            row: 0.,
            count: 0,
            shelf: 0.16,
            rise: 0.,
            dismissal: None,
            close_request: None,
            grab: None,
            open_spring: Spring::default(),
            row_spring: Spring::default(),
            tick: None,
        }
    }
}

impl Lift {
    #[cfg(test)]
    pub fn reconcile(&mut self, count: usize, shift: f64) {
        self.remap(count, shift, |_| None);
    }
    pub fn remap(&mut self, count: usize, shift: f64, locate: impl Fn(usize) -> Option<usize>) {
        if self.count != count && (count == 0 || self.count == 0) {
            *self = Self {
                shelf: self.shelf,
                rise: self.rise,
                ..Self::default()
            };
            if count > 0 {
                self.count = count;
                self.mode = Destination::App;
                self.progress = self.mode.progress();
            }
            return;
        }
        self.close_request = self.close_request.and_then(&locate);
        if let Some(d) = &mut self.dismissal {
            if let Some(index) = locate(d.index) {
                d.index = index;
            } else {
                self.dismissal = None;
                self.grab = None;
            }
        }
        if let Some(g) = &mut self.grab
            && let Some(card) = g.card
        {
            g.card = locate(card);
            // Do not turn a tap on a disappearing card into a tap on its replacement.
            if g.card.is_none() && g.axis == Axis::Pending {
                self.grab = None;
            }
        }
        self.count = count;
        let adjust = |x: f64| (x + shift).clamp(0., count.saturating_sub(1) as f64);
        self.row = adjust(self.row);
        self.row_spring.target = locate(self.row_spring.target as usize)
            .map_or_else(|| adjust(self.row_spring.target), |i| i as f64);
        if let Some(grab) = &mut self.grab {
            grab.row = adjust(grab.row);
        }
    }

    pub fn sheet_fraction(&self) -> f64 {
        self.shelf - if self.in_overview() { 0. } else { self.rise }
    }
    #[cfg(any(feature = "phone", test))]
    pub fn paused(&self) -> bool {
        self.grab.as_ref().is_some_and(|g| g.held)
    }
    // The shelf occupies the bottom of the work area. The remaining
    // rectangle is shared by hit testing, live surfaces and atlas sprites.
    pub fn card_scale(&self) -> f64 {
        CARD.min((1. - self.shelf) * 0.84)
    }
    fn travel(&self) -> f64 {
        (1. - self.card_scale() + self.shelf) / 2.
    }
    pub fn center_y(&self) -> f64 {
        0.5 - self.shelf * 0.5 * self.progress.min(1.)
    }
    pub fn card_top(&self, index: usize) -> f64 {
        self.center_y() - self.scale() / 2. + self.card_offset(index)
    }
    pub fn scale(&self) -> f64 {
        let home = (self.progress - 1.).clamp(0., 1.);
        (1. - (1. - self.card_scale()) * self.progress.min(1.)) * (1. - home * home)
    }
    fn stride(&self) -> f64 {
        self.scale().max(self.card_scale()) + 0.044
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
        self.mode == Destination::Overview
    }
    pub fn center_card(&mut self, index: usize, now: Instant) {
        self.settle(Destination::Overview, index as f64, [0.; 2], now);
    }
    pub fn below_cards(&self, y: f64) -> bool {
        y >= self.center_y() + self.scale() / 2.
    }
    pub fn home_visible(&self) -> bool {
        self.mode == Destination::Home && self.progress > 1.5
    }
    pub fn go_home(&mut self, now: Instant) {
        self.grab = None;
        self.settle(Destination::Home, self.row.round(), [0.; 2], now);
    }
    pub fn workspace_opacity(&self) -> f64 {
        let t = (self.progress / 0.85).clamp(0., 1.);
        t * t * (3. - 2. * t)
    }
    pub fn open_app(&mut self, index: usize, now: Instant) {
        self.row = index as f64;
        self.grab = None;
        self.settle(Destination::App, self.row, [0.; 2], now);
    }
    pub fn reveal_app(&mut self, index: usize) {
        self.open_app(index, Instant::now());
        self.progress = 0.;
        self.tick = None;
    }
    fn card_at(&self, x: f64, y: f64) -> Option<usize> {
        let index = (self.row + (x - 0.5) / self.stride()).round();
        (index >= 0.
            && index < self.count as f64
            && (x - self.center_x(index as usize)).abs() <= self.scale() / 2.
            && (y - self.center_y()).abs() <= self.scale() / 2.)
            .then_some(index as usize)
    }
    pub fn card_offset(&self, index: usize) -> f64 {
        self.dismissal
            .as_ref()
            .filter(|d| d.index == index)
            .map_or(0., |d| d.offset)
    }
    pub fn down(&mut self, x: f64, y: f64, height_dp: f64, now: Instant) {
        let bottom = self.center_y() + self.scale() / 2.;
        if self.grab.is_some()
            || self.dismissal.is_some()
            || !(0. ..=1.).contains(&x)
            || !(0. ..=1.).contains(&y)
            || !(y >= 0.90 || (y - bottom).abs() < 0.06 || self.mode == Destination::Overview)
        {
            return;
        }
        self.tick = None;
        let overview_edge = self.in_overview() && y >= 1. - NAVIGATION_HEIGHT_DP / height_dp;
        self.grab = Some(Grab {
            origin: [x, y],
            height_dp,
            last: [x, y],
            anchor: [x, y],
            still: now,
            samples: VecDeque::from([(now, [x, y])]),
            open: self.progress,
            row: self.row,
            overview_edge,
            card: if self.in_overview() && !overview_edge {
                self.card_at(x, y)
            } else {
                None
            },
            axis: Axis::Pending,
            overview_armed: false,
            held: false,
        });
    }
    /// The grab must follow the card that was visible at press time, even
    /// if the next frame already moved the carousel under the finger.
    pub fn bind_displayed_card(&mut self, index: Option<usize>) {
        if let Some(grab) = &mut self.grab
            && !grab.overview_edge
        {
            grab.card = index;
        }
    }
    pub fn motion(&mut self, x: f64, y: f64, now: Instant) {
        let stride = self.stride();
        let travel = self.travel();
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
        g.record(now, [x, y]);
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
                let threshold = if g.overview_armed {
                    OVERVIEW_CANCEL_DP
                } else {
                    OVERVIEW_TRAVEL_DP
                };
                g.overview_armed = -dy * g.height_dp >= threshold;
                self.progress = if self.mode == Destination::Home && g.open >= 1. {
                    (g.open + dy / travel).clamp(1., 2.)
                } else if g.overview_edge {
                    (g.open - dy / travel).clamp(1., 2.)
                } else {
                    (g.open - dy / travel).clamp(0., 1.)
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
        let Some(mut g) = self.grab.take() else {
            return;
        };
        let speed = g.release_velocity(now);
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
                if let Some(index) = g.card {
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
            Axis::Vertical if self.mode == Destination::Overview => {
                if g.overview_armed && g.overview_edge {
                    Destination::Home
                } else if g.last[1] - g.origin[1] > 0.05 {
                    if self.is_empty() {
                        Destination::Home
                    } else {
                        Destination::App
                    }
                } else {
                    Destination::Overview
                }
            }
            Axis::Vertical
                if g.overview_armed
                    && self.mode == Destination::App
                    && vy * g.height_dp < -HOME_FLING_DP_PER_SECOND =>
            {
                Destination::Home
            }
            Axis::Vertical if g.overview_armed => Destination::Overview,
            _ => self.mode,
        };
        self.settle(
            mode,
            row,
            [
                -vx / self.stride(),
                if self.mode == Destination::Home {
                    vy / self.travel()
                } else {
                    -vy / self.travel()
                },
            ],
            now,
        );
    }
    fn settle(&mut self, mode: Destination, row: f64, velocity: [f64; 2], now: Instant) {
        self.mode = mode;
        self.open_spring = Spring {
            target: mode.progress(),
            // An overview release settles to the card size without coasting into Home.
            velocity: if mode == Destination::Overview {
                0.
            } else {
                velocity[1].clamp(-7., 7.)
            },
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
            && self.mode != Destination::Overview
            && g.overview_armed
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
    pub fn animating(&self) -> bool {
        self.tick.is_some()
    }
    pub fn hold_timeout(&self, now: Instant) -> Option<Duration> {
        let g = self.grab.as_ref()?;
        (self.mode != Destination::Overview
            && g.axis == Axis::Vertical
            && !g.held
            && g.overview_armed)
            .then(|| (g.still + HOLD).saturating_duration_since(now))
    }
    pub fn cancel(&mut self, now: Instant) {
        if let Some(g) = self.grab.take() {
            self.settle(self.mode, g.row.round(), [0.; 2], now);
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
                d.cancel(t);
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
    fn only_a_pause_with_the_finger_down_triggers_feedback() {
        let start = Instant::now();
        for mut d in [deck(), Lift::default()] {
            d.down(0.5, 0.98, 850., start);
            d.motion(0.5, 0.76, start);
            assert!(!d.paused());
            d.animate(start + HOLD);
            assert!(d.paused());
            assert!(d.in_overview());
            d.up(start + HOLD);
            assert!(!d.paused());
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
    fn a_pull_to_the_middle_and_a_flick_end_differently_at_the_same_position() {
        let t = Instant::now();
        for height in [380., 850.] {
            let travel = height * 0.46;
            for (speed, brake, expected) in [
                (700., false, Destination::Overview),
                (1800., true, Destination::Overview),
                (2200., false, Destination::Home),
            ] {
                let mut d = deck();
                let duration = Duration::from_secs_f64(travel / speed);
                d.down(0.5, 0.98, height, t);
                for step in 1..=30 {
                    let f = f64::from(step) / 30.;
                    let distance = if brake { 1. - (1. - f).powi(3) } else { f };
                    d.motion(0.5, 0.98 - 0.46 * distance, t + duration.mul_f64(f));
                }
                d.up(t + duration);
                assert_eq!(
                    d.mode, expected,
                    "height {height}, speed {speed}, brake {brake}"
                );
                d.animate(t + duration + Duration::from_millis(16));
                if expected == Destination::Overview {
                    assert_eq!(d.progress, 1., "the settled card moved past overview");
                }
            }
        }
    }

    #[test]
    fn lifting_then_returning_to_the_edge_can_cancel_recents() {
        let t = Instant::now();
        for (end, expected) in [(31., Destination::Overview), (15., Destination::App)] {
            let mut d = deck();
            d.down(0.5, 0.98, 850., t);
            d.motion(0.5, 0.98 - 50. / 850., t + Duration::from_millis(75));
            d.motion(0.5, 0.98 - end / 850., t + Duration::from_millis(120));
            d.up(t + Duration::from_millis(125));
            assert_eq!(d.mode, expected);
        }
    }
    #[test]
    fn deck_is_centered_above_shelf_and_tracks_the_finger() {
        for shelf in [0.15, 0.21] {
            let mut d = deck();
            d.shelf = shelf;
            let now = Instant::now();
            d.down(0.5, 0.98, 850., now);
            d.motion(0.5, 0.87, now);
            assert!((d.card_top(0) + d.scale() - 0.89).abs() < 1e-8);
            d.animate(now + Duration::from_millis(300));
            d.animate(now + Duration::from_secs(1));
            let top = d.card_top(0);
            let bottom = top + d.scale();
            assert!((top - (1. - shelf - bottom)).abs() < 1e-8);
            assert_eq!(d.card_at(0.5, top + 0.01), Some(0));
            assert!(d.below_cards(bottom + 0.01));
        }
    }

    #[test]
    fn held_lift_opens_without_another_input_event() {
        let mut d = deck();
        let t = Instant::now();
        d.down(0.5, 0.98, 850., t);
        d.motion(0.5, 0.87, t + Duration::from_millis(50));
        assert!((d.card_top(0) + d.scale() - 0.89).abs() < 1e-8);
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
        d.cancel(t);
        d.animate(t + Duration::from_secs(2));
        assert_eq!(d.progress, 0.);
    }
}
