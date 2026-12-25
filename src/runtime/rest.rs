//! The display goes dark when nobody is there.
use super::Compositor;
use crate::idle::{self, Light};
use std::time::{Duration, Instant};

impl Compositor {
    /// A nested shell leaves the window of its host alone. Tests ask for it.
    pub(super) fn rests(native: bool) -> bool {
        native || std::env::var_os("CHEETAH_IDLE").is_some()
    }

    fn display_limit(&self) -> Option<Duration> {
        if !self.resting {
            return None;
        }
        self.shell.display_limit(self.output.screen.timeout)
    }

    /// Something other than a touch says that the display is needed.
    fn display_needed(&mut self) -> bool {
        std::mem::take(&mut self.shell.noticed)
            || self.shell.router.activity
            || self.shell.router.held()
            || self.server.display_inhibited()
            || self.sleep.waiting()
            || self.shutdown.busy().is_some()
    }

    pub(super) fn rest_timeout(&self, now: Instant) -> Option<Duration> {
        let display = self
            .shell
            .motion_running()
            .then(|| {
                self.idle
                    .timeout(self.shell.motion_time(now), self.display_limit())
            })
            .flatten();
        display
            .into_iter()
            .chain(self.shell.return_timeout(idle::boot_time()))
            .min()
    }

    /// Nobody looks at a dark display, and a locked angle does not change.
    pub(super) fn rest_accelerometer(&self) {
        if let Some(needed) = &self.accelerometer {
            let now = !self.shell.dark()
                && self.shell.rotation_mode == crate::display::RotationMode::Sensor;
            needed.send_if_modified(|n| std::mem::replace(n, now) != now);
        }
    }

    pub(super) fn sleep_when_idle(&mut self, now: Instant) {
        let minutes = self.output.screen.sleep as u64;
        let wanted = self.output.native
            && minutes > 0
            && self.shell.dark()
            && !self.shell.plugged
            && self.sleep.idle()
            && self.shutdown.busy().is_none();
        self.idle_sleep.step(
            now,
            wanted.then(|| Duration::from_secs(minutes * 60)),
            |operation| operation.request(&self.services),
        );
    }

    /// Returns whether the display goes dark now.
    pub(super) fn rest(&mut self, now: Instant) -> bool {
        self.shell.close_late(idle::boot_time());
        let (limit, needed) = (self.display_limit(), self.display_needed());
        let light = self.idle.step(self.shell.motion_time(now), limit, needed);
        self.shell.dimmed = light == Light::Dim;
        light == Light::Dark
    }
}
