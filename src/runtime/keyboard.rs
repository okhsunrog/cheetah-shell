//! The process of the on-screen keyboard. It shows itself when a text field
//! activates it, and only its bus interface can ask for it without one.
mod layouts;

use super::{Compositor, helpers::Helper};
use crate::{osk::Request, scheduler::Reason};
use std::{
    ffi::OsString,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

/// The keyboard draws within a few frames. One that needs longer waits for a
/// setting that says there is a real keyboard.
const PATIENCE: Duration = Duration::from_millis(400);
/// A run this long was not a failure to start.
const SETTLED: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(250);

pub(super) struct Keyboard {
    program: OsString,
    running: Option<(Helper, Instant)>,
    retry: Option<Instant>,
    delay: Duration,
    /// When the shell began to miss it, until it has asked over the bus.
    missing: Option<Instant>,
    asked: bool,
    /// Whether there is a second layout, once dconf has said so.
    layouts: Option<Receiver<bool>>,
}

impl Keyboard {
    /// A nested shell leaves typing to its host. The test output takes a
    /// keyboard to run against real ones.
    pub fn new(native: bool, test_mode: bool) -> Option<Self> {
        let program = if native {
            "squeekboard".into()
        } else {
            std::env::var_os("CHEETAH_TEST_OSK").filter(|_| test_mode)?
        };
        Some(Self {
            program,
            running: None,
            retry: None,
            delay: RETRY,
            missing: None,
            asked: false,
            layouts: None,
        })
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.retry
            .into_iter()
            .chain(self.missing.map(|since| since + PATIENCE))
            .min()
            .map(|at| at.saturating_duration_since(now))
    }

    fn failed(&mut self, now: Instant) {
        // The next one has not been asked.
        self.missing = None;
        self.asked = false;
        self.retry = Some(now + self.delay);
        self.delay = (self.delay * 2).min(Duration::from_secs(15));
        tracing::warn!(retry = ?self.delay, "no on-screen keyboard");
    }

    /// True if it is time to start one.
    fn due(&mut self, now: Instant) -> bool {
        if let Some((_, started)) = self.running.take_if(|(child, _)| child.exited()) {
            if now.saturating_duration_since(started) >= SETTLED {
                self.delay = RETRY;
            }
            self.failed(now);
        }
        self.running.is_none() && self.retry.is_none_or(|at| now >= at)
    }

    /// `missing` is true inside if no text field will wake the keyboard. True
    /// once if the bus has to.
    fn ask(&mut self, missing: Option<bool>, now: Instant) -> bool {
        let Some(without_field) = missing else {
            self.missing = None;
            self.asked = false;
            return false;
        };
        if self.asked || self.retry.is_some() {
            return false;
        }
        let since = *self.missing.get_or_insert(now);
        self.asked = without_field || now >= since + PATIENCE;
        if self.asked {
            self.missing = None;
        }
        self.asked
    }
}

async fn set_visible() -> zbus::Result<()> {
    let name = "sm.puri.OSK0";
    zbus::Connection::session()
        .await?
        .call_method(Some(name), "/sm/puri/OSK0", Some(name), "SetVisible", &true)
        .await?;
    Ok(())
}

impl Compositor {
    pub(super) fn sync_keyboard(&mut self) {
        let now = Instant::now();
        let mut turn = false;
        match self.shell.keyboard_request.take() {
            Some(Request::Toggle) => self.server.toggle_keyboard(),
            Some(Request::Dismiss) => {
                self.server.dismiss_keyboard();
            }
            Some(Request::Turn) => turn = true,
            None => {}
        }
        self.server
            .hardware_keyboard(self.shell.hardware_keyboards > 0);
        self.server.refresh_keyboard(now);
        let up = self.server.keyboard_up();
        let running = self.keyboard.as_ref().is_some_and(|k| k.running.is_some());
        let offered = running && self.server.keyboard_offered();
        let opened = up && !self.shell.keyboard_up;
        if (self.shell.keyboard_up, self.shell.keyboard_offered) != (up, offered) {
            (self.shell.keyboard_up, self.shell.keyboard_offered) = (up, offered);
            self.scheduler.request(Reason::Shell);
        }
        let Some(keyboard) = &mut self.keyboard else {
            return;
        };
        if opened || turn {
            keyboard.layouts = Some(self.services.request(move |_| layouts::another(turn)));
        }
        if let Some(several) = keyboard.layouts.as_ref().and_then(|rx| rx.try_recv().ok()) {
            keyboard.layouts = None;
            if std::mem::replace(&mut self.shell.keyboard_layouts, several) != several {
                self.scheduler.request(Reason::Shell);
            }
        }
        if keyboard.due(now) {
            keyboard.retry = None;
            match self.server.spawn_keyboard(&keyboard.program, &self.socket) {
                Ok(child) => {
                    let helper = Helper::watch(child, &self.events.handle());
                    keyboard.running = Some((helper, now));
                }
                Err(e) => {
                    tracing::warn!(%e, program = ?keyboard.program, "start on-screen keyboard");
                    keyboard.failed(now);
                }
            }
        }
        if keyboard.ask(self.server.keyboard_missing(), now) {
            self.services.spawn(async {
                if let Err(e) = set_visible().await {
                    tracing::warn!(%e, "ask the on-screen keyboard to appear");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard() -> Keyboard {
        Keyboard {
            program: "/unused".into(),
            running: None,
            retry: None,
            delay: RETRY,
            missing: None,
            asked: false,
            layouts: None,
        }
    }

    #[test]
    fn a_keyboard_that_does_not_start_is_tried_less_and_less_often() {
        let mut keyboard = keyboard();
        let now = Instant::now();
        assert!(keyboard.due(now));
        for ms in [250, 500, 1000, 2000, 4000, 8000, 15000, 15000] {
            keyboard.failed(now);
            assert_eq!(keyboard.timeout(now), Some(Duration::from_millis(ms)));
            assert!(!keyboard.due(now));
            assert!(keyboard.due(now + Duration::from_millis(ms)));
        }
    }

    #[test]
    fn the_bus_is_asked_once_and_only_when_no_field_does_it() {
        let mut keyboard = keyboard();
        let now = Instant::now();
        assert!(keyboard.ask(Some(true), now));
        assert!(!keyboard.ask(Some(true), now + PATIENCE));
        assert!(!keyboard.ask(None, now));
        assert!(!keyboard.ask(Some(false), now));
        assert_eq!(keyboard.timeout(now), Some(PATIENCE));
        assert!(keyboard.ask(Some(false), now + PATIENCE));
        assert!(!keyboard.ask(Some(false), now + 2 * PATIENCE));
        assert_eq!(keyboard.timeout(now), None);
        // Nobody is there to ask.
        keyboard.failed(now);
        assert!(!keyboard.ask(Some(true), now));
        keyboard.retry = None;
        assert!(keyboard.ask(Some(true), now));
    }
}
