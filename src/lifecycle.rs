//! A run is one request to start an installed application. It may outlive
//! its tile, have no windows, or own several. The window manager is still
//! the sole owner of the deck and its task IDs.
mod activity;
pub(crate) mod history;
mod memory;
pub(crate) mod scope;

pub use activity::Visibility;
pub use memory::Pressure;

use crate::{
    launcher::{App, Start, Started},
    server::{Server, app_id},
    services::Services,
    wm::{AppKey, Content, Recovery, Reopen, TaskId, WindowId, WindowManager},
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::{
    ffi::OsStr,
    process::ExitStatus,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunId(u64);

enum Process {
    Starting(Start),
    Running {
        pid: u32,
        exit: Receiver<std::io::Result<ExitStatus>>,
        group: Option<scope::Group>,
    },
    Exited {
        success: bool,
    },
    Failed,
}

/// A disappearing window and a child's wait notification can be observed
/// in either order. Never create a card for a process that never mapped.
#[derive(Debug, Default)]
enum Mapping {
    #[default]
    Waiting,
    Mapped(Vec<WindowId>),
    Detached {
        at: Instant,
        user_closed: bool,
    },
}

const EXIT_GRACE: Duration = Duration::from_secs(3);
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(8);

struct Run {
    id: RunId,
    app: AppKey,
    started: Instant,
    process: Process,
    mapping: Mapping,
    close: Option<(WindowId, Instant)>,
}

impl Run {
    fn keep(&self, opening: Option<RunId>) -> bool {
        !self.finished() || Some(self.id) == opening || matches!(self.mapping, Mapping::Mapped(_))
    }
    fn poll(&mut self, services: &Services) -> bool {
        let next = match &self.process {
            Process::Starting(start) => match start.poll() {
                Ok(None) => return false,
                Ok(Some(Started {
                    pid,
                    mut child,
                    group,
                })) => {
                    let exit = services.request(move |_| async move { child.wait().await });
                    tracing::info!(
                        run = self.id.0,
                        pid,
                        scoped = group.is_some(),
                        "application started"
                    );
                    Process::Running { pid, exit, group }
                }
                Err(e) => {
                    tracing::warn!(run=self.id.0,error=%format_args!("{e:#}"),"application failed to start");
                    Process::Failed
                }
            },
            Process::Running { exit, .. } => match exit.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Ok(Ok(status)) => {
                    tracing::info!(run=self.id.0,%status,"application process exited");
                    Process::Exited {
                        success: status.success(),
                    }
                }
                other => {
                    tracing::warn!(run = self.id.0, ?other, "lost application wait result");
                    Process::Failed
                }
            },
            Process::Exited { .. } | Process::Failed => return false,
        };
        self.process = next;
        true
    }

    fn owns(&self, id: WindowId) -> bool {
        matches!(&self.mapping,Mapping::Mapped(ids) if ids.contains(&id))
    }

    fn link(&mut self, windows: &[Peer], now: Instant) {
        let matched: Vec<_> = windows
            .iter()
            .filter(|w| {
                self.owns(w.window)
                    || matches!((&self.process,w.credentials),
                        (Process::Running{pid,..},Some((peer,connected)))
                        if peer==*pid && connected>=self.started)
            })
            .map(|w| w.window)
            .collect();
        if !matched.is_empty() {
            self.mapping = Mapping::Mapped(matched);
        } else if let Mapping::Mapped(previous) = &self.mapping {
            let user_closed = self.close.is_some_and(|(id, t)| {
                previous.contains(&id) && now.saturating_duration_since(t) < EXIT_GRACE
            });
            self.mapping = Mapping::Detached {
                at: now,
                user_closed,
            };
        }
    }

    fn should_reopen(&self, now: Instant) -> bool {
        matches!(self.mapping,Mapping::Detached{at,user_closed:false} if now.saturating_duration_since(at)<EXIT_GRACE)
            && matches!(self.process, Process::Exited { success: false })
    }

    fn finished(&self) -> bool {
        matches!(self.process, Process::Failed | Process::Exited { .. })
    }
}

struct Peer {
    window: WindowId,
    credentials: Option<(u32, Instant)>,
}

#[derive(Default)]
pub struct Applications {
    next: u64,
    runs: Vec<Run>,
    topology: u64,
    dirty: bool,
    history: history::History,
    runner: scope::Runner,
    pub visibility: Visibility,
    pub memory: memory::Memory,
}

pub struct Changes {
    pub deck: bool,
    pub topology: bool,
}

impl Applications {
    pub fn init(&mut self, wm: &mut WindowManager<WlSurface>, catalog: &[App], native: bool) {
        self.runner = scope::Runner::new(std::env::var_os("CHEETAH_SYSTEMD_RUN").map(Into::into));
        let restore = std::env::var_os("CHEETAH_RESTORE_TASKS").map_or(native, |s| s == "1");
        if restore {
            let saved = self.history.init(catalog);
            wm.set_reopen(&saved);
        }
    }

    pub fn history_changed(&mut self) {
        self.dirty = true;
    }

    /// Poll before delivering UI actions so a failed exec wakes the user
    /// immediately, even after the opening animation has stopped ticking.
    pub fn poll(&mut self, services: &Services) -> bool {
        let mut changed = false;
        for run in &mut self.runs {
            changed |= run.poll(services);
        }
        self.dirty |= changed;
        changed
    }

    pub fn awaiting_window(&self) -> bool {
        self.runs
            .iter()
            .any(|r| matches!(r.mapping, Mapping::Waiting) && !r.finished())
    }

    pub fn close_requested(&mut self, window: WindowId, now: Instant) {
        if let Some(run) = self.runs.iter_mut().find(|r| r.owns(window)) {
            run.close = Some((window, now));
        }
    }

    pub fn pending(&self, app: AppKey, now: Instant) -> Option<RunId> {
        self.runs
            .iter()
            .rev()
            .find(|r| {
                r.app == app
                    && matches!(r.mapping, Mapping::Waiting)
                    && !r.finished()
                    && now.saturating_duration_since(r.started) < LAUNCH_TIMEOUT
            })
            .map(|r| r.id)
    }

    pub fn start(
        &mut self,
        key: AppKey,
        app: &App,
        services: &Services,
        socket: &OsStr,
        token: &str,
    ) -> RunId {
        self.next = self
            .next
            .checked_add(1)
            .expect("exhausted application runs");
        let id = RunId(self.next);
        let started = Instant::now();
        let request = app.launch(services, socket, token, self.runner.clone());
        self.runs.push(Run {
            id,
            app: key,
            started,
            process: Process::Starting(request),
            mapping: Mapping::Waiting,
            close: None,
        });
        id
    }

    pub fn key(&self, id: RunId) -> Option<AppKey> {
        self.runs.iter().find(|r| r.id == id).map(|r| r.app)
    }

    pub fn launch_target(
        &self,
        wm: &WindowManager<WlSurface>,
        id: RunId,
        app: &App,
    ) -> Option<TaskId> {
        let run = self.runs.iter().find(|r| r.id == id)?;
        if matches!(run.process, Process::Starting(_) | Process::Failed) {
            return None;
        }
        wm.tasks()
            .iter()
            .find(|t| t.window_id().is_some_and(|w| run.owns(w)))
            .map(|t| t.id)
            .or_else(|| {
                wm.tasks()
                    .iter()
                    .find(|t| {
                        t.window_id().is_some_and(|w| self.owner(w).is_none())
                            && t.surface().and_then(app_id).as_ref() == Some(&app.id)
                    })
                    .map(|t| t.id)
            })
    }

    pub fn failed(&self, id: RunId) -> bool {
        self.runs.iter().find(|r| r.id == id).is_none_or(|r| {
            matches!(
                r.process,
                Process::Failed | Process::Exited { success: false }
            ) && !matches!(r.mapping, Mapping::Mapped(_))
        })
    }

    pub fn owner(&self, id: WindowId) -> Option<AppKey> {
        self.runs.iter().find(|r| r.owns(id)).map(|r| r.app)
    }

    pub fn task_for(
        &self,
        wm: &WindowManager<WlSurface>,
        key: AppKey,
        app: &App,
    ) -> Option<TaskId> {
        // Prefer a verified peer to client-controlled metadata. The fallback
        // is for normal single-instance activation, never resource control.
        wm.tasks()
            .iter()
            .find(|t| t.window_id().and_then(|w| self.owner(w)) == Some(key))
            .map(|t| t.id)
            .or_else(|| wm.find_window(|s| app_id(s).as_ref() == Some(&app.id)))
    }

    pub fn reconcile(
        &mut self,
        wm: &mut WindowManager<WlSurface>,
        catalog: &[App],
        server: &Server,
        services: &Services,
        opening: Option<RunId>,
        now: Instant,
    ) -> Changes {
        let topology = self.topology != server.topology_revision();
        self.topology = server.topology_revision();
        let mut changes = Changes {
            deck: false,
            topology,
        };
        if !std::mem::take(&mut self.dirty) && !topology {
            self.runs.retain(|r| r.keep(opening));
            return changes;
        }
        let peers: Vec<_> = wm
            .tasks()
            .iter()
            .filter_map(|t| {
                let Content::Window(window, surface) = &t.content else {
                    return None;
                };
                Some(Peer {
                    window: *window,
                    credentials: server.application_peer(surface),
                })
            })
            .collect();

        let mut saved: Vec<_> = wm.tasks().iter().filter_map(|t| t.reopen()).collect();
        for run in &mut self.runs {
            run.link(&peers, now);
            if run.should_reopen(now) && !saved.iter().any(|c| c.app == run.app) {
                saved.insert(
                    0,
                    Reopen {
                        app: run.app,
                        reason: Recovery::UnexpectedExit,
                    },
                );
            }
        }
        saved.retain(|entry| {
            self.task_for(wm, entry.app, &catalog[entry.app.0])
                .is_none()
        });
        saved.truncate(history::LIMIT);
        changes.deck = wm.set_reopen(&saved);
        // While the launch tile exists it may still need the exit result.
        self.runs.retain(|r| r.keep(opening));
        let live = self
            .runs
            .iter()
            .rev()
            .filter(|r| matches!(r.mapping, Mapping::Mapped(_)))
            .map(|r| r.app);
        self.history
            .publish(live.chain(saved.iter().map(|c| c.app)), catalog, services);
        changes
    }

    pub fn inspect(
        &self,
        wm: &WindowManager<WlSurface>,
        catalog: &[App],
        now: Instant,
    ) -> serde_json::Value {
        let tasks:Vec<_>=wm.tasks().iter().map(|t|{
            let window=t.window_id();
            let run=window.and_then(|id|self.runs.iter().find(|r|r.owns(id)));
            let state=match t.content {
                Content::Settings=>"builtin",
                Content::Reopen(_)=>"reopen",
                Content::Window(id,_)=>self.visibility.get(id).map_or("mapping",|a|a.name(now)),
            };
            serde_json::json!({
                "id":t.id.0,"state":state,"run":run.map(|r|r.id.0),
                "desktop_id":run.map(|r|r.app).or_else(||t.reopen().map(|c|c.app)).map(|a|&catalog[a.0].id),
                "scoped":run.is_some_and(|r|matches!(r.process,Process::Running{group:Some(_),..}))
            })
        }).collect();
        serde_json::json!({"tasks":tasks,"runs":self.runs.len(),"memory":self.memory.report()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(t: Instant) -> Run {
        Run {
            id: RunId(1),
            app: AppKey(1),
            started: t,
            process: Process::Running {
                pid: 123,
                exit: std::sync::mpsc::channel().1,
                group: None,
            },
            mapping: Mapping::Waiting,
            close: None,
        }
    }
    fn peer(id: u64, pid: u32) -> Peer {
        Peer {
            window: WindowId(id),
            credentials: Some((pid, Instant::now())),
        }
    }

    #[test]
    fn exit_before_or_after_unmap_recovers_once_only_after_the_last_window() {
        let t = Instant::now();
        for exit_first in [false, true] {
            let mut app = run(t);
            app.link(&[peer(1, 123), peer(2, 123), peer(3, 321)], t);
            assert!(app.owns(WindowId(1)) && app.owns(WindowId(2)) && !app.owns(WindowId(3)));
            if exit_first {
                app.process = Process::Exited { success: false };
            }
            app.link(&[peer(2, 123), peer(3, 321)], t);
            assert!(!app.should_reopen(t));
            app.link(&[peer(3, 321)], t);
            if !exit_first {
                app.process = Process::Exited { success: false };
            }
            assert!(app.should_reopen(t));
        }
    }

    #[test]
    fn no_recovery_after_user_close_clean_exit_never_mapped_or_background_daemon() {
        let t = Instant::now();
        let mut never = run(t);
        never.process = Process::Exited { success: false };
        never.link(&[], t);
        assert!(!never.should_reopen(t));
        for (requested, success, delay) in [
            (true, false, Duration::ZERO),
            (false, true, Duration::ZERO),
            (false, false, EXIT_GRACE),
        ] {
            let mut app = run(t);
            app.link(&[peer(1, 123)], t);
            if requested {
                app.close = Some((WindowId(1), t));
            }
            app.link(&[], t);
            app.process = Process::Exited { success };
            assert!(!app.should_reopen(t + delay));
        }
    }

    #[test]
    fn matching_pid_on_an_older_connection_does_not_transfer_ownership() {
        let t = Instant::now();
        let mut app = run(t + Duration::from_millis(1));
        let old = Peer {
            window: WindowId(1),
            credentials: Some((123, t)),
        };
        app.link(&[old], t + Duration::from_secs(1));
        assert!(!app.owns(WindowId(1)));
    }

    #[test]
    fn revealing_a_window_consumes_launch_authority_before_the_fade_ends() {
        use crate::{
            launcher::{Opening, Origin},
            panel::{Panel, Rotation},
            shell_ui::Atlas,
        };
        let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let token = "one-shot".to_owned().into();
        let mut opening = Opening::new(
            Origin::Card([0.5, 0.5]),
            RunId(7),
            Some(token),
            Atlas::new(&panel),
            0.,
            0,
        );
        assert!(opening.expanding() && opening.waiting() && opening.animating());
        assert!(!opening.finish_expansion(opening.start));
        let now = opening.start + cheetah_look::LAUNCH_EXPAND;
        assert!(opening.finish_expansion(now));
        assert!(opening.waiting() && !opening.expanding() && !opening.animating());
        assert_eq!(opening.grant().unwrap().as_str(), "one-shot");
        opening.reveal(now);
        assert!(opening.animating() && !opening.waiting() && opening.grant().is_none());
        assert!(!opening.finish_expansion(now + cheetah_look::LAUNCH_FADE));
        assert_eq!(opening.revealed_at(), Some(now));
    }

    #[test]
    fn a_new_run_cannot_consume_an_old_launch_reply() {
        let t = Instant::now();
        let mut first = run(t);
        first.process = Process::Failed;
        let mut second = run(t);
        second.id = RunId(2);
        let mut apps = Applications::default();
        apps.runs.extend([first, second]);
        assert!(apps.failed(RunId(1)));
        assert!(!apps.failed(RunId(2)));
        assert_eq!(apps.pending(AppKey(1), t), Some(RunId(2)));
        assert_eq!(apps.pending(AppKey(1), t + LAUNCH_TIMEOUT), None);
    }
}
