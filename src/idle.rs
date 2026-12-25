//! What time does while nobody touches the phone. The display dims, then goes
//! dark. No clocks or devices in here: the event loop brings the time.
use std::time::{Duration, Instant};

/// A dark cover costs one press of a key, a lit one a battery.
const COVER: Duration = Duration::from_secs(10);

/// Whoever comes back this soon after the display went dark by itself need
/// not unlock.
pub const RETURN: Duration = Duration::from_secs(5);

/// Time that goes on while the system sleeps. `Instant` stands still then.
pub fn boot_time() -> Duration {
    use smithay::reexports::rustix::time::{ClockId, clock_gettime};
    let t = clock_gettime(ClockId::Boottime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// How long the display stays lit. `seconds` is the setting, 0 for never. The
/// cover is left for its own short time whatever the setting: nobody works on
/// it, and a pocket can light it.
pub fn limit(seconds: i32, covered: bool) -> Option<Duration> {
    let chosen = u64::try_from(seconds).ok().filter(|s| *s > 0);
    let chosen = chosen.map(Duration::from_secs);
    if covered {
        Some(chosen.map_or(COVER, |c| c.min(COVER)))
    } else {
        chosen
    }
}

/// The dimmed display is a question. Leave time to answer it.
fn warning(limit: Duration) -> Duration {
    (limit / 5).min(Duration::from_secs(7))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    Full,
    Dim,
    Dark,
}

#[derive(Default)]
pub struct Idle {
    /// None while something keeps the display on.
    since: Option<Instant>,
}

impl Idle {
    /// `busy` is anything that restarts the time: input since the last call,
    /// a resting finger, an application that shows a film.
    pub fn step(&mut self, now: Instant, limit: Option<Duration>, busy: bool) -> Light {
        let Some(limit) = limit.filter(|_| !busy) else {
            self.since = None;
            return Light::Full;
        };
        let idle = now.saturating_duration_since(*self.since.get_or_insert(now));
        if idle >= limit {
            Light::Dark
        } else if idle >= limit - warning(limit) {
            Light::Dim
        } else {
            Light::Full
        }
    }

    /// When the answer of `step` changes without an event.
    pub fn timeout(&self, now: Instant, limit: Option<Duration>) -> Option<Duration> {
        let (since, limit) = (self.since?, limit?);
        let idle = now.saturating_duration_since(since);
        let dim = limit - warning(limit);
        Some(if idle < dim { dim } else { limit }.saturating_sub(idle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn dims_before_it_goes_dark_and_starts_over_with_each_touch() {
        let start = Instant::now();
        let mut idle = Idle::default();
        let minute = limit(60, false);
        assert_eq!(idle.timeout(start, minute), None);
        assert_eq!(idle.step(start, minute, false), Light::Full);
        assert_eq!(idle.timeout(start, minute), Some(S(53)));
        assert_eq!(idle.step(start + S(52), minute, false), Light::Full);
        assert_eq!(idle.step(start + S(53), minute, false), Light::Dim);
        assert_eq!(idle.timeout(start + S(53), minute), Some(S(7)));
        assert_eq!(idle.step(start + S(54), minute, true), Light::Full);
        assert_eq!(idle.step(start + S(54), minute, false), Light::Full);
        assert_eq!(idle.step(start + S(106), minute, false), Light::Full);
        assert_eq!(idle.step(start + S(107), minute, false), Light::Dim);
        assert_eq!(idle.step(start + S(114), minute, false), Light::Dark);
    }

    #[test]
    fn a_film_that_ends_leaves_the_whole_time() {
        let start = Instant::now();
        let mut idle = Idle::default();
        assert_eq!(idle.step(start, limit(15, false), true), Light::Full);
        assert_eq!(idle.timeout(start, limit(15, false)), None);
        // Nothing woke the loop for two hours.
        let end = start + S(7200);
        assert_eq!(idle.step(end, limit(15, false), false), Light::Full);
        assert_eq!(idle.timeout(end, limit(15, false)), Some(S(12)));
    }

    #[test]
    fn the_cover_has_its_own_short_time() {
        assert_eq!(limit(0, false), None);
        assert_eq!(limit(0, true), Some(S(10)));
        assert_eq!(limit(600, true), Some(S(10)));
        assert_eq!(limit(15, true), Some(S(10)));
        assert_eq!(limit(-3, false), None);
        let start = Instant::now();
        let mut idle = Idle::default();
        idle.step(start, limit(0, true), false);
        assert_eq!(idle.step(start + S(8), limit(0, true), false), Light::Dim);
        assert_eq!(idle.step(start + S(10), limit(0, true), false), Light::Dark);
        // Never on the open desktop.
        let mut idle = Idle::default();
        assert_eq!(idle.step(start, limit(0, false), false), Light::Full);
        assert_eq!(
            idle.step(start + S(9999), limit(0, false), false),
            Light::Full
        );
        // A display that something else has lit gets its time from then on.
        idle.step(start, limit(15, false), false);
        idle.step(start + S(15), None, false);
        assert_eq!(
            idle.step(start + S(900), limit(15, true), false),
            Light::Full
        );
    }
}
