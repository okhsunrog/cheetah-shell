//! One scheduler per output. All times are monotonic. A request to inspect
//! the scene is cheap and does not by itself authorize a KMS submission.
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub enum Reason {
    Client,
    Layout,
    Shell,
    Animation,
    Output,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requests(u8);

impl Requests {
    pub fn merge(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub fn request(&mut self, reason: Reason) {
        self.0 |= 1 << reason as u8;
    }

    pub fn has(self, reason: Reason) -> bool {
        self.0 & (1 << reason as u8) != 0
    }

    pub fn needs_frame(self, locked: bool, same_scene: bool) -> bool {
        !same_scene
            || self.has(Reason::Output)
            || (!locked && (self.has(Reason::Shell) || self.has(Reason::Animation)))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Work {
    Idle,
    Callbacks,
    Prepare(Requests),
}

#[derive(Default)]
pub struct FrameScheduler {
    pending: Requests,
    presented: Option<Instant>,
    preparation: Duration,
    sampled: Option<Instant>,
    callbacks: Option<Instant>,
    last_callbacks: Option<Instant>,
    boost_until: Option<Instant>,
    #[cfg(feature = "phone")]
    client_changes: [Option<Instant>; 3],
}

fn period(millihertz: i32) -> Duration {
    Duration::from_secs_f64(1000. / f64::from(if millihertz > 0 { millihertz } else { 60_000 }))
}

impl FrameScheduler {
    pub fn collect(&mut self, requests: &mut Requests) {
        self.pending.0 |= std::mem::take(requests).0;
    }

    pub fn request(&mut self, reason: Reason) {
        self.pending.request(reason);
    }

    pub fn invalidate(&mut self) {
        self.presented = None;
        #[cfg(feature = "phone")]
        {
            self.client_changes = [None; 3];
        }
        self.sampled = None;
        self.callbacks = None;
        self.last_callbacks = None;
        self.request(Reason::Output);
    }

    /// Both protected and ordinary scenes pass this gate before acquiring
    /// a target, testing direct scanout, or taking presentation feedback.
    pub fn begin(
        &mut self,
        frames: &crate::presentation::DisplayedScene,
        snapshot: &std::rc::Rc<crate::snapshot::SceneSnapshot>,
        requests: Requests,
        locked: bool,
        refresh: i32,
    ) -> Option<crate::presentation::FrameId> {
        let mut frames = frames.borrow_mut();
        let same = frames
            .shown()
            .is_some_and(|shown| shown.same_pixels(snapshot));
        #[cfg(feature = "phone")]
        if !same && requests.has(Reason::Client) && frames.shown().is_some() {
            self.client_changed(Instant::now());
        }
        if requests.needs_frame(locked, same) {
            return Some(frames.begin(snapshot.clone()));
        }
        self.unchanged(snapshot.skip_frame(), refresh);
        frames.update_metadata(snapshot.clone());
        None
    }

    pub fn submitted(&mut self, start: Instant, now: Instant, nested: bool) {
        self.callbacks = None;
        self.last_callbacks = Some(now);
        if nested {
            // A host swap is only an estimate. It can itself block on vsync.
            self.presented(now);
        } else {
            let cost = now.saturating_duration_since(start);
            self.preparation = self.preparation.mul_f64(0.75) + cost / 4;
        }
    }

    pub fn presented(&mut self, timestamp: Instant) {
        self.presented = Some(timestamp);
    }

    fn animation_wait(&self, now: Instant, refresh: i32) -> Duration {
        let Some(last) = self.presented else {
            return Duration::ZERO;
        };
        let interval = period(refresh);
        // Keep some margin for the GPU. Never wait for a speculative future
        // vblank when the last presentation is already more than a period old.
        let lead = (self.preparation + Duration::from_millis(1)).min(interval);
        let target = last + (interval - lead);
        // A live client can submit on every flip before the animation timer
        // fires. Its completions must not keep pushing the sample forward.
        self.sampled
            .map_or(target, |s| target.min(s + interval))
            .saturating_duration_since(now)
    }

    pub fn timeout(
        &self,
        now: Instant,
        ready: bool,
        refresh: i32,
        animating: bool,
    ) -> Option<Duration> {
        if !ready {
            return None;
        }
        [
            (self.pending.0 != 0).then_some(Duration::ZERO),
            animating.then(|| self.animation_wait(now, refresh)),
            self.callbacks.map(|t| t.saturating_duration_since(now)),
            self.boost_until.map(|t| t.saturating_duration_since(now)),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn sample_animation(&mut self, now: Instant, refresh: i32) -> bool {
        self.sampled.get_or_insert(now);
        if !self.animation_wait(now, refresh).is_zero() {
            return false;
        }
        self.sampled = Some(now);
        self.request(Reason::Animation);
        true
    }

    // Only the visible, unchanged scene needs a fallback. Each client
    // request can arm one wakeup and cannot postpone an earlier deadline.
    fn unchanged(&mut self, callbacks: bool, refresh: i32) {
        self.callbacks = callbacks.then(|| {
            let last = self
                .last_callbacks
                .max(self.presented)
                .expect("an unchanged scene was previously submitted");
            last + period(refresh)
        });
    }

    pub fn work(&mut self, now: Instant, ready: bool) -> Work {
        if !ready {
            return Work::Idle;
        }
        if self.pending.0 != 0 {
            return Work::Prepare(std::mem::take(&mut self.pending));
        }
        if self.take_callbacks(now) {
            Work::Callbacks
        } else {
            Work::Idle
        }
    }

    pub fn take_callbacks(&mut self, now: Instant) -> bool {
        if self.callbacks.is_some_and(|t| t <= now) {
            self.callbacks = None;
            self.last_callbacks = Some(now);
            return true;
        }
        false
    }

    #[cfg(feature = "phone")]
    fn client_changed(&mut self, now: Instant) {
        self.client_changes.rotate_left(1);
        self.client_changes[2] = Some(now);
    }

    // ScreenPrefs uses 0 for automatic and 1/2 for fixed 60/120 Hz.
    #[cfg(any(feature = "phone", test))]
    pub fn refresh_target(&mut self, now: Instant, policy: i32, active: bool) -> i32 {
        if policy != 0 {
            self.boost_until = None;
            return if policy == 2 { 120 } else { 60 };
        }
        // Until clients supply content hints, treat three visible changes
        // in 50 ms as motion. A 30 fps stream or a lone cursor blink stays slow.
        #[cfg(feature = "phone")]
        let active = active
            || self.client_changes[0].is_some_and(|first| {
                now.saturating_duration_since(first) <= Duration::from_millis(50)
            });
        if active {
            self.boost_until = Some(now + Duration::from_secs(2));
        }
        if self.boost_until.is_some_and(|until| now < until) {
            120
        } else {
            self.boost_until = None;
            60
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HZ: i32 = 120_000;

    #[test]
    fn idle_has_no_display_deadline_and_busy_coalesces() {
        let t = Instant::now();
        let mut s = FrameScheduler::default();
        s.submitted(t, t, false);
        s.presented(t);
        assert_eq!(s.timeout(t, true, HZ, false), None);
        let later = t + Duration::from_secs(30);
        assert_eq!(s.work(later, true), Work::Idle);
        let mut events = Requests::default();
        events.request(Reason::Client);
        s.collect(&mut events);
        s.request(Reason::Layout);
        s.request(Reason::Client);
        assert_eq!(s.timeout(later, false, HZ, true), None);
        assert_eq!(s.work(later, false), Work::Idle);
        assert_eq!(s.timeout(later, true, HZ, false), Some(Duration::ZERO));
        let Work::Prepare(reasons) = s.work(later, true) else {
            panic!()
        };
        assert!(reasons.has(Reason::Client) && reasons.has(Reason::Layout));
        assert!(!reasons.needs_frame(false, true));
        assert!(reasons.needs_frame(false, false));
        assert_eq!(s.work(later, true), Work::Idle);
    }

    #[test]
    fn protected_scene_ignores_shell_work_but_not_output_changes() {
        let mut r = Requests::default();
        r.request(Reason::Shell);
        r.request(Reason::Animation);
        assert!(r.needs_frame(false, true));
        assert!(!r.needs_frame(true, true));
        assert!(r.needs_frame(true, false));
        r.request(Reason::Output);
        assert!(r.needs_frame(true, true));
    }

    #[test]
    fn callback_only_wakes_once_and_never_advances_presentation() {
        let t = Instant::now();
        let mut s = FrameScheduler::default();
        s.submitted(t, t, false);
        let flip = t + Duration::from_millis(5);
        s.presented(flip);
        s.unchanged(true, HZ);
        let due = flip + period(HZ);
        assert_eq!(s.work(due - Duration::from_nanos(1), true), Work::Idle);
        assert_eq!(s.work(due, false), Work::Idle);
        assert_eq!(s.work(due, true), Work::Callbacks);
        assert_eq!(s.timeout(due, true, HZ, false), None);
        assert_eq!(s.presented, Some(flip));
        s.unchanged(true, HZ);
        assert_eq!(s.timeout(due, true, HZ, false), Some(period(HZ)));
        s.unchanged(false, HZ);
        assert_eq!(s.timeout(due, true, HZ, false), None);
        s.unchanged(true, HZ);
        s.invalidate();
        assert!(matches!(s.work(due, true), Work::Prepare(_)));
        assert_eq!(s.work(due + period(HZ), true), Work::Idle);
    }

    #[test]
    fn pacing_follows_completion_and_live_clients_cannot_starve_animation() {
        let t = Instant::now();
        let mut s = FrameScheduler::default();
        s.submitted(t, t + Duration::from_millis(4), false);
        let flip = t + Duration::from_millis(20);
        s.presented(flip);
        let wait = s.timeout(flip, true, HZ, true).unwrap();
        assert!(wait > Duration::ZERO && wait < period(HZ));
        assert!(!s.sample_animation(flip, HZ));
        assert!(s.sample_animation(flip + wait, HZ));
        s.presented(flip + period(HZ));
        assert!(s.sample_animation(flip + wait + period(HZ), HZ));
        assert!(s.sample_animation(flip + Duration::from_secs(5), HZ));
    }

    #[cfg(feature = "phone")]
    #[test]
    fn sustained_client_motion_boosts_but_slow_updates_do_not() {
        let start = Instant::now();
        let mut s = FrameScheduler::default();
        for ms in [0, 33, 66, 99] {
            let time = start + Duration::from_millis(ms);
            s.client_changed(time);
            assert_eq!(s.refresh_target(time, 0, false), 60);
        }
        for ms in [116, 133, 150] {
            s.client_changed(start + Duration::from_millis(ms));
        }
        assert_eq!(
            s.refresh_target(start + Duration::from_millis(160), 0, false),
            120
        );
        assert_eq!(
            s.refresh_target(start + Duration::from_secs(3), 0, false),
            60
        );
    }

    #[test]
    fn refresh_grace_expires_once_and_manual_mode_cancels_it() {
        let t = Instant::now();
        let mut s = FrameScheduler::default();
        assert_eq!(s.refresh_target(t, 0, false), 60);
        assert_eq!(s.refresh_target(t, 0, true), 120);
        let end = t + Duration::from_secs(2);
        assert_eq!(s.timeout(t, true, HZ, false), Some(end - t));
        assert_eq!(s.timeout(end, true, HZ, false), Some(Duration::ZERO));
        assert_eq!(s.refresh_target(end, 0, false), 60);
        assert_eq!(s.timeout(end, true, HZ, false), None);
        assert_eq!(s.refresh_target(end, 0, true), 120);
        assert_eq!(s.refresh_target(end, 1, true), 60);
        assert_eq!(s.refresh_target(end, 2, false), 120);
        assert_eq!(s.timeout(end, true, HZ, false), None);
    }
}
