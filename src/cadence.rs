//! Which refresh rate the picture needs. Fed with the times of visible client
//! changes, asked before each frame decision. All times are monotonic.
use std::time::{Duration, Instant};

/// Keep 120 Hz this long after the last touch or animation.
const GRACE: Duration = Duration::from_secs(2);
/// Three client changes this close together are motion.
const MOTION: Duration = Duration::from_millis(50);
/// A longer pause ends a stream. A panel that lowers its own rate is cheaper
/// than fixed 60 Hz up to about six updates per second.
const PAUSE: Duration = Duration::from_millis(180);
/// A stream has to last this long before it gets the 60 Hz mode.
const SETTLE: Duration = Duration::from_secs(1);
/// A client that is given 120 Hz and delivers no more than this per second
/// loses nothing at 60 Hz.
const SLOW: u32 = 66;

#[derive(Default)]
pub struct Cadence {
    /// The panel lowers its own rate while it gets no frames in the 120 Hz mode.
    pub panel_idles: bool,
    boost_until: Option<Instant>,
    recent: [Option<Instant>; 3],
    stream: Option<Stream>,
}

struct Stream {
    since: Instant,
    last: Instant,
    /// Start of the running one second count, and the count.
    window: (Instant, u32),
    /// A whole second showed that this stream does not use 120 Hz.
    slow: bool,
}

impl Cadence {
    pub fn reset(&mut self) {
        self.recent = [None; 3];
        self.stream = None;
    }

    pub fn client_changed(&mut self, now: Instant) {
        self.recent.rotate_left(1);
        self.recent[2] = Some(now);
        let Some(s) = self.stream.as_mut().filter(|s| now - s.last <= PAUSE) else {
            self.stream = Some(Stream {
                since: now,
                last: now,
                window: (now, 0),
                slow: false,
            });
            return;
        };
        s.last = now;
        s.window.1 += 1;
        if now - s.window.0 >= Duration::from_secs(1) {
            s.slow = s.window.1 <= SLOW;
            s.window = (now, 0);
        }
    }

    /// `active` is input or shell animation. `policy` is ScreenPrefs::hz: 0 for
    /// automatic and 1 or 2 for fixed 60 or 120 Hz.
    pub fn target(&mut self, now: Instant, policy: i32, active: bool) -> i32 {
        if self
            .stream
            .as_ref()
            .is_some_and(|s| now.saturating_duration_since(s.last) > PAUSE)
        {
            self.stream = None;
        }
        if policy != 0 {
            self.boost_until = None;
            return if policy == 2 { 120 } else { 60 };
        }
        if active && let Some(s) = &mut self.stream {
            // Scrolling can replace a video. Measure again.
            s.slow = false;
            s.window = (now, 0);
        }
        let motion = self.recent[0]
            .is_some_and(|first| now.saturating_duration_since(first) <= MOTION)
            && !self.stream.as_ref().is_some_and(|s| s.slow);
        if active || motion {
            self.boost_until = Some(now + GRACE);
        }
        if self.boost_until.is_some_and(|until| now < until) {
            return 120;
        }
        self.boost_until = None;
        let steady = self
            .stream
            .as_ref()
            .is_some_and(|s| now - s.since >= SETTLE);
        if self.panel_idles && !steady { 120 } else { 60 }
    }

    /// When the answer can change without a new event.
    pub fn deadline(&self) -> Option<Instant> {
        // Only a panel that idles leaves 60 Hz when a stream ends.
        let end = self
            .stream
            .as_ref()
            .filter(|_| self.panel_idles)
            .map(|s| s.last + PAUSE + Duration::from_millis(1));
        self.boost_until.into_iter().chain(end).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Presents changes `every` ms from `from` to `to` and returns the last target.
    fn run(c: &mut Cadence, t: Instant, from: u64, to: u64, every: u64) -> i32 {
        let mut hz = 0;
        for ms in (from..=to).step_by(every as usize) {
            c.client_changed(t + MS(ms));
            hz = c.target(t + MS(ms), 0, false);
        }
        hz
    }

    fn cadence(panel_idles: bool) -> Cadence {
        Cadence {
            panel_idles,
            ..Default::default()
        }
    }

    #[test]
    fn a_still_picture_leaves_the_rate_to_a_panel_that_idles() {
        let t = Instant::now();
        for (idles, still) in [(false, 60), (true, 120)] {
            let mut c = cadence(idles);
            assert_eq!(c.target(t, 0, false), still);
            assert_eq!(c.deadline(), None);
            assert_eq!(c.target(t, 0, true), 120);
            assert_eq!(c.deadline(), Some(t + GRACE));
            assert_eq!(c.target(t + GRACE, 0, false), still);
            assert_eq!(c.deadline(), None);
        }
    }

    #[test]
    fn a_blinking_cursor_is_still() {
        let t = Instant::now();
        assert_eq!(run(&mut cadence(true), t, 0, 6000, 500), 120);
        assert_eq!(run(&mut cadence(false), t, 0, 6000, 500), 60);
    }

    #[test]
    fn slow_video_gets_60_hz_after_a_second_and_until_it_stops() {
        let t = Instant::now();
        for every in [33, 41, 100, 160] {
            let mut c = cadence(true);
            assert_eq!(run(&mut c, t, 0, 900, every), 120);
            assert_eq!(run(&mut c, t, 900 + every, 3000, every), 60);
            let last = c.stream.as_ref().unwrap().last;
            let end = c.deadline().unwrap();
            assert!(end > last + PAUSE);
            assert_eq!(c.target(end, 0, false), 120);
            assert_eq!(c.deadline(), None);
        }
    }

    #[test]
    fn video_at_60_fps_is_motion_only_until_it_is_measured() {
        let t = Instant::now();
        for idles in [false, true] {
            let mut c = cadence(idles);
            assert_eq!(run(&mut c, t, 0, 800, 16), 120);
            // One second to measure, then the grace period runs out.
            assert_eq!(run(&mut c, t, 816, 4000, 16), 60);
            assert_eq!(run(&mut c, t, 4016, 9000, 16), 60);
        }
    }

    #[test]
    fn motion_at_120_fps_keeps_its_rate() {
        let t = Instant::now();
        assert_eq!(run(&mut cadence(true), t, 0, 9000, 8), 120);
    }

    #[test]
    fn a_touch_during_video_measures_again() {
        let t = Instant::now();
        let mut c = cadence(true);
        assert_eq!(run(&mut c, t, 0, 5008, 16), 60);
        assert_eq!(c.target(t + MS(5010), 0, true), 120);
        // A fling after the touch really uses 120 Hz.
        assert_eq!(run(&mut c, t, 5016, 9000, 8), 120);
        // Back to the video.
        assert_eq!(run(&mut c, t, 9016, 13000, 16), 60);
    }

    #[test]
    fn fixed_modes_ignore_content_and_cancel_the_grace() {
        let t = Instant::now();
        let mut c = cadence(true);
        assert_eq!(c.target(t, 0, true), 120);
        assert_eq!(c.target(t, 1, true), 60);
        assert_eq!(c.deadline(), None);
        assert_eq!(c.target(t, 2, false), 120);
        assert_eq!(c.deadline(), None);
    }
}
