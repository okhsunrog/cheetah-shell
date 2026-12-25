//! Startup commands, the on-screen keyboard and trusted layer clients are
//! session helpers. They are never regular launcher runs. Reap short-lived
//! helpers on exit while retaining shutdown ownership of long-lived ones.
use super::ShellState;
use smithay::reexports::{
    calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic},
    rustix::process::{Pid, PidfdFlags, pidfd_open},
};
use std::{cell::Cell, process::Child, rc::Rc};

pub(super) struct Helper(Rc<Cell<Option<Child>>>);

impl Helper {
    pub fn watch(child: Child, handle: &LoopHandle<'_, ShellState>) -> Self {
        let pid = Pid::from_child(&child);
        let slot = Rc::new(Cell::new(Some(child)));
        let guard = Self(slot.clone());
        let Ok(fd) = pidfd_open(pid, PidfdFlags::empty()) else {
            // Retain shutdown ownership even without pidfd support.
            tracing::warn!(?pid, "cannot monitor session helper");
            return guard;
        };
        if let Err(err) = handle.insert_source(
            Generic::new(fd, Interest::READ, Mode::Level),
            move |_, _, _| {
                if let Some(mut child) = slot.take() {
                    match child.try_wait() {
                        Ok(None) => {
                            slot.set(Some(child));
                            return Ok(PostAction::Continue);
                        }
                        Ok(Some(status)) if !status.success() => {
                            tracing::warn!(?pid,%status,"session helper exited")
                        }
                        Err(error) => tracing::warn!(?pid,%error,"wait for session helper"),
                        _ => {}
                    }
                }
                Ok(PostAction::Remove)
            },
        ) {
            tracing::warn!(?pid,error=%err.error,"register session helper");
        }
        guard
    }

    pub fn exited(&self) -> bool {
        let child = self.0.take();
        let exited = child.is_none();
        self.0.set(child);
        exited
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use std::{process::Command, time::Duration};

    #[test]
    fn reap_completed_helpers_while_the_shell_is_still_running() {
        let mut events = EventLoop::try_new().unwrap();
        let mut shell = ShellState::new(false);
        let command = Command::new("true").spawn().unwrap();
        let helper = Helper::watch(command, &events.handle());
        events.dispatch(Duration::from_secs(3), &mut shell).unwrap();
        assert!(helper.0.take().is_none());
    }

    #[test]
    fn dropping_the_guard_stops_a_live_helper_before_the_event_loop() {
        let events = EventLoop::try_new().unwrap();
        let command = Command::new("sleep").arg("15").spawn().unwrap();
        let pid = Pid::from_child(&command);
        let helper = Helper::watch(command, &events.handle());
        drop(helper);
        assert!(matches!(
            pidfd_open(pid, PidfdFlags::empty()),
            Err(smithay::reexports::rustix::io::Errno::SRCH)
        ));
    }
}
