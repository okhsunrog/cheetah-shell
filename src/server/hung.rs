//! A hung application answers the request to close with nothing, and its card
//! would come back for ever. So ask at the same time whether it is there: a
//! program that has not answered a ping after some seconds is ended. One that
//! answers may stay open for as long as it likes, to ask about unsaved work.
use super::{Server, clients};
use smithay::{
    reexports::{
        rustix::process::{Pid, Signal, kill_process},
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::SERIAL_COUNTER,
    wayland::shell::xdg::{ShellClient, ToplevelSurface},
};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(5);

struct Question {
    client: ShellClient,
    pid: u32,
    due: Instant,
}

#[derive(Default)]
pub(super) struct Questions(Vec<Question>);

impl Questions {
    pub(super) fn answered(&mut self, client: &ShellClient) {
        self.0.retain(|q| q.client != *client);
    }

    fn overdue(&mut self, now: Instant) -> Vec<u32> {
        self.0.retain(|q| q.client.alive());
        let hung = self.0.extract_if(.., |q| q.due <= now);
        hung.map(|q| q.pid).collect()
    }
}

impl Server {
    pub(super) fn ask_whether_alive(&mut self, top: &ToplevelSurface, now: Instant) {
        // One program shows all of Android's windows.
        let surface: &WlSurface = top.wl_surface();
        if clients::android(surface) {
            return;
        }
        let Some(peer) = self.application_peer(surface) else {
            return;
        };
        let client = top.client();
        if client.send_ping(SERIAL_COUNTER.next_serial()).is_ok() {
            self.questions.0.push(Question {
                client,
                pid: peer.pid,
                due: now + PATIENCE,
            });
        }
    }

    pub fn hung_timeout(&self, now: Instant) -> Option<Duration> {
        let due = self.questions.0.iter().map(|q| q.due).min();
        due.map(|t| t.saturating_duration_since(now))
    }

    pub fn end_hung(&mut self, now: Instant) {
        for pid in self.questions.overdue(now) {
            tracing::warn!(pid, "closed application does not answer, ending it");
            let pid = i32::try_from(pid).ok().and_then(Pid::from_raw);
            if let Some(Err(e)) = pid.map(|pid| kill_process(pid, Signal::KILL)) {
                tracing::warn!(%e, "end application");
            }
        }
    }
}

#[cfg(test)]
impl Server {
    /// The programs `end_hung` would end.
    pub(super) fn hung(&mut self, now: Instant) -> Vec<u32> {
        self.questions.overdue(now)
    }
}
