//! Pressure is a request for work, not permission to kill or stop a client.
//! Shell caches go first. Only an idle, directly launched scope may receive a
//! bounded kernel reclaim request, on a worker, at most once per interval.
use super::{Applications, Origin, Process, RunId, scope::Group};
use crate::{server::Server, services::Services, wm::WindowManager};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    High,
    Critical,
}

const COOLDOWN: Duration = Duration::from_secs(30);

struct Job {
    run: RunId,
    topology: u64,
    cancelled: Arc<AtomicBool>,
    reply: Receiver<anyhow::Result<u64>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub struct Memory {
    pending: Option<Pressure>,
    events: u64,
    trimmed: u64,
    requested: u64,
    previous: Option<(RunId, Instant)>,
    job: Option<Job>,
}

impl Memory {
    pub fn notify(&mut self, level: Pressure) {
        self.pending = Some(self.pending.map_or(level, |old| old.max(level)));
        self.events += 1;
    }

    pub fn take(&mut self) -> Option<Pressure> {
        self.pending.take()
    }
    pub fn trimmed(&mut self, bytes: u64) {
        self.trimmed += bytes;
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({"events":self.events,"evicted_texture_bytes":self.trimmed,
            "reclaim_requested_bytes":self.requested,"reclaim_pending":self.job.is_some()})
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        match job.reply.try_recv() {
            Ok(Ok(bytes)) => {
                self.requested += bytes;
                tracing::info!(run = job.run.0, bytes, "file cache reclaim request");
            }
            Ok(Err(e)) => tracing::warn!(run=job.run.0,%e,"file cache reclaim unavailable"),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => tracing::warn!("reclaim worker stopped"),
        }
        self.job = None;
    }
}

impl Applications {
    fn idle_group(
        &self,
        run: &super::Run,
        wm: &WindowManager<WlSurface>,
        server: &Server,
        now: Instant,
    ) -> Option<(Instant, u32, Group)> {
        let Process::Running { pid, .. } = &run.process else {
            return None;
        };
        let group = run.group.as_ref()?;
        // An active sibling or another pending window protects the whole
        // application, even if it is spread over several process groups.
        let since = self.activity(run.app)?.idle_since(now)?;
        if self
            .runs
            .iter()
            .any(|r| r.app == run.app && r.pending(&self.windows, now))
        {
            return None;
        }
        let mut direct = false;
        for window in self.confirmed(run.app) {
            if window.belongs_to(run.id) {
                if window.binding?.origin != Origin::Child {
                    return None;
                }
                direct = true;
            }
            let root = wm
                .tasks()
                .iter()
                .find(|t| t.window_id() == Some(window.id))?
                .surface()?;
            if server.inhibits_reclaim(root) {
                return None;
            }
        }
        direct.then(|| (since, *pid, group.clone()))
    }

    pub fn memory_work(
        &mut self,
        wm: &WindowManager<WlSurface>,
        server: &Server,
        services: &Services,
        now: Instant,
        pressure: Option<Pressure>,
    ) {
        if let Some(job) = &self.memory.job {
            if job.topology != self.topology
                || self
                    .runs
                    .iter()
                    .find(|r| r.id == job.run)
                    .and_then(|r| self.idle_group(r, wm, server, now))
                    .is_none()
            {
                job.cancelled.store(true, Ordering::Release);
            }
            self.memory.poll();
        }
        if pressure != Some(Pressure::Critical)
            || self.memory.job.is_some()
            || self
                .memory
                .previous
                .is_some_and(|(_, t)| now.saturating_duration_since(t) < COOLDOWN)
        {
            return;
        }
        let Some((_, _, id, pid, group)) = self
            .runs
            .iter()
            .filter_map(|r| {
                let (since, pid, group) = self.idle_group(r, wm, server, now)?;
                let last = self.memory.previous.is_some_and(|(id, _)| r.id == id);
                Some((last, since, r.id, pid, group))
            })
            .min_by_key(|(last, since, ..)| (*last, *since))
        else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let guard = cancelled.clone();
        let protected = server.other_window_processes(pid);
        let reply = services.request(move |_| async move {
            tokio::task::spawn_blocking(move || group.reclaim(pid, &protected, &guard)).await?
        });
        self.memory.previous = Some((id, now));
        self.memory.job = Some(Job {
            run: id,
            topology: self.topology,
            cancelled,
            reply,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn critical_pressure_cannot_be_downgraded_by_another_event() {
        let mut memory = Memory::default();
        for p in [Pressure::High, Pressure::Critical, Pressure::High] {
            memory.notify(p);
        }
        assert_eq!(memory.take(), Some(Pressure::Critical));
        assert_eq!(memory.take(), None);
        assert_eq!(memory.events, 3);
    }
}
