//! The application registry owns launch attempts, the evidence connecting
//! them to mapped roots, and the user's last displayed window per app.
//! WindowManager alone owns live cards, their order and navigation.
mod activity;
mod catalog;
pub(crate) mod history;
mod memory;
pub(crate) mod scope;
mod windows;

pub use activity::Visibility;
pub use catalog::Catalog;
pub use memory::Pressure;
use windows::{Binding, Matches, Origin, Root, Windows};

use crate::{
    launcher::{App, Intent, Launcher, Opening, Service, Start, Started},
    server::{Server, android, app_id},
    services::Services,
    wm::{AppKey, Recovery, Reopen, TaskId, WindowId, WindowManager},
};
use smithay::reexports::{
    rustix::process::{Pid, Signal, kill_process},
    wayland_server::protocol::wl_surface::WlSurface,
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    process::ExitStatus,
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RunId(u64);

enum Process {
    Starting(Start),
    Running {
        pid: u32,
        exit: Receiver<std::io::Result<ExitStatus>>,
    },
    Activated(Option<Service>),
    Exited {
        success: bool,
    },
    Failed,
}

const EXIT_GRACE: Duration = Duration::from_secs(3);
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(8);

/// The child exit and last unmap can arrive in either order. Only a
/// directly supervised GUI process has a meaningful crash status.
enum Detached {
    Closed,
    Forwarded,
    Lost(Instant),
}

/// The current process can serve another new-window request. Exclude
/// every mapping that predated it, independently of deck positions.
enum Goal {
    Activate,
    NewWindow(Vec<WindowId>),
}

impl Goal {
    fn new(intent: Intent, windows: &Windows) -> Self {
        match intent {
            Intent::Activate => Self::Activate,
            Intent::NewWindow => Self::NewWindow(windows.roots.iter().map(|w| w.id).collect()),
        }
    }

    fn intent(&self) -> Intent {
        match self {
            Self::Activate => Intent::Activate,
            Self::NewWindow(_) => Intent::NewWindow,
        }
    }

    fn accepts(&self, window: WindowId) -> bool {
        match self {
            Self::Activate => true,
            Self::NewWindow(previous) => !previous.contains(&window),
        }
    }
}

struct Run {
    id: RunId,
    app: AppKey,
    /// Of an Android application. Its windows come from droidloom's one
    /// program, which was there before.
    package: Option<String>,
    started: Instant,
    /// Since when a window is due.
    due: Instant,
    goal: Goal,
    process: Process,
    group: Option<scope::Group>,
    detached: Option<Detached>,
}

impl Run {
    fn failed(&self) -> bool {
        matches!(
            self.process,
            Process::Failed | Process::Exited { success: false }
        )
    }

    fn pending(&self, windows: &Windows, now: Instant) -> bool {
        if self.detached.is_some() || windows.has(self.id) {
            return false;
        }
        // The tile's visual deadline cannot prove that a live process
        // failed. Only a completed handoff needs a bounded grace period.
        match self.process {
            Process::Starting(_) | Process::Running { .. } => true,
            Process::Activated(_) | Process::Exited { success: true } => {
                now.saturating_duration_since(self.due) < LAUNCH_TIMEOUT
            }
            Process::Exited { success: false } | Process::Failed => false,
        }
    }

    fn keep(&self, windows: &Windows, opening: Option<RunId>, now: Instant) -> bool {
        matches!(self.process, Process::Starting(_) | Process::Running { .. })
            || Some(self.id) == opening
            || windows.has(self.id)
            || self.pending(windows, now)
    }

    fn poll(&mut self, services: &Services) -> bool {
        self.process = match &self.process {
            Process::Starting(start) => match start.poll() {
                Ok(None) => return false,
                Ok(Some(Started::Child {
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
                    // Pin the group independently of the leader's exit status.
                    self.group = group;
                    Process::Running { pid, exit }
                }
                Ok(Some(Started::Activated(peer))) => {
                    tracing::info!(
                        run = self.id.0,
                        identified = peer.is_some(),
                        "application activated over D-Bus"
                    );
                    Process::Activated(peer)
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
                    // droidloom's command ends when Android has taken the
                    // launch. It may have had to start Android before that.
                    if self.package.is_some() {
                        self.due = Instant::now();
                    }
                    Process::Exited {
                        success: status.success(),
                    }
                }
                other => {
                    tracing::warn!(run = self.id.0, ?other, "lost application wait result");
                    Process::Failed
                }
            },
            Process::Activated(_) | Process::Exited { .. } | Process::Failed => return false,
        };
        true
    }

    fn observe(&mut self, old: &Windows, next: &Windows, now: Instant) {
        if next.has(self.id) {
            self.detached = None;
        } else if old.has(self.id) {
            let mut last = old.owned(self.id);
            let intentional = last.any(|w| {
                w.close
                    .is_some_and(|t| now.saturating_duration_since(t) < EXIT_GRACE)
            });
            let direct = old
                .owned(self.id)
                .any(|w| w.binding.is_some_and(|b| b.origin == Origin::Child));
            self.detached = Some(if direct && !intentional {
                Detached::Lost(now)
            } else {
                Detached::Closed
            });
        }
    }

    fn should_reopen(&self, now: Instant) -> bool {
        matches!(self.detached, Some(Detached::Lost(at)) if now.saturating_duration_since(at)<EXIT_GRACE)
            && matches!(self.process, Process::Exited { success: false })
    }
}

#[derive(Default)]
pub struct Applications {
    next: u64,
    runs: Vec<Run>,
    windows: Windows,
    catalog: Rc<Catalog>,
    topology: u64,
    dirty: bool,
    membership: Option<Receiver<Matches>>,
    history: history::History,
    launcher: Launcher,
    pub visibility: Visibility,
    pub memory: memory::Memory,
}

/// One decision for an icon, search result, suggestion or saved card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Activate(TaskId),
    Await(RunId),
    Start,
}

pub struct Changes {
    pub deck: bool,
    pub topology: bool,
    pub association: bool,
}

impl Applications {
    pub fn init(
        &mut self,
        wm: &mut WindowManager<WlSurface>,
        catalog: Rc<Catalog>,
        native: bool,
        preview: bool,
    ) {
        self.catalog = catalog;
        if preview {
            return;
        }
        self.launcher = Launcher::new(native);
        let restore = std::env::var_os("CHEETAH_RESTORE_TASKS").map_or(native, |s| s == "1");
        if restore {
            let saved = self.history.init(&self.catalog);
            wm.set_reopen(&saved);
        }
    }

    pub fn set_catalog(&mut self, catalog: Rc<Catalog>) {
        self.catalog = catalog;
        self.dirty = true;
    }

    pub fn history_changed(&mut self) {
        self.dirty = true;
    }

    pub fn poll(&mut self, services: &Services) -> bool {
        let mut changed = false;
        for run in &mut self.runs {
            changed |= run.poll(services);
        }
        self.dirty |= changed;
        changed
    }

    /// Before the first launcher request an initial command (e.g. the
    /// nested demo) can supply the first active window. Once navigation
    /// belongs to the launcher, an empty deck never grants focus by itself.
    /// This also covers dismissed starts long past their mapping deadline.
    pub fn requires_activation(&self) -> bool {
        self.next != 0
    }

    pub fn close_requested(&mut self, window: WindowId, now: Instant) {
        if let Some(w) = self.windows.roots.iter_mut().find(|w| w.id == window) {
            w.close = Some(now);
        }
    }

    /// It has a window, or a program that the shell has started.
    pub fn running(&self, key: AppKey) -> bool {
        let started = |r: &Run| {
            r.app == key && r.package.is_none() && matches!(r.process, Process::Running { .. })
        };
        self.windows
            .roots
            .iter()
            .any(|w| w.app(&self.runs) == Some(key))
            || self.runs.iter().any(started)
    }

    /// Ends an application without asking it. One program has the windows of
    /// all Android applications, so those are only named, to be closed.
    pub fn stop(&mut self, key: AppKey, now: Instant) -> Vec<WindowId> {
        let mut android = Vec::new();
        let mut programs = HashSet::new();
        for w in &mut self.windows.roots {
            if w.app(&self.runs) != Some(key) {
                continue;
            }
            // Its card must not come back as a crash.
            w.close = Some(now);
            if w.package.is_some() {
                android.push(w.id);
            } else {
                programs.extend(w.peer.as_ref().map(|peer| peer.pid));
            }
        }
        for run in &self.runs {
            if run.app != key || run.package.is_some() {
                continue;
            }
            if let Some(Err(e)) = run.group.as_ref().map(scope::Group::kill) {
                tracing::warn!(%e, "end the scope of an application");
            }
            if let Process::Running { pid, .. } = run.process {
                programs.insert(pid);
            }
        }
        for pid in programs {
            tracing::info!(pid, "stopping an application");
            let pid = i32::try_from(pid).ok().and_then(Pid::from_raw);
            // The scope may have ended it already.
            let _ = pid.map(|pid| kill_process(pid, Signal::KILL));
        }
        android
    }

    fn pending(&self, key: AppKey, intent: Intent, now: Instant) -> Option<RunId> {
        self.runs
            .iter()
            .rev()
            .find(|r| r.app == key && r.goal.intent() == intent && r.pending(&self.windows, now))
            .map(|r| r.id)
    }

    pub fn select<W>(
        &self,
        wm: &WindowManager<W>,
        key: AppKey,
        intent: Intent,
        now: Instant,
    ) -> Selection {
        if intent == Intent::Activate
            && let Some(task) = self.confirmed_task(wm, key)
        {
            return Selection::Activate(task);
        }
        if let Some(id) = self.pending(key, intent, now) {
            return Selection::Await(id);
        }
        if intent == Intent::Activate
            && let Some(task) = self.reported_task(wm, key)
        {
            return Selection::Activate(task);
        }
        Selection::Start
    }

    /// With a file the application has to come with a window for it.
    pub fn start(
        &mut self,
        key: AppKey,
        intent: Intent,
        file: Option<std::path::PathBuf>,
        services: &Services,
        socket: &OsStr,
        token: &str,
    ) -> RunId {
        let app = &self.catalog[key.0];
        self.next = self
            .next
            .checked_add(1)
            .expect("exhausted application runs");
        let id = RunId(self.next);
        let now = Instant::now();
        self.runs.push(Run {
            id,
            app: key,
            package: app.package.clone(),
            started: now,
            due: now,
            goal: Goal::new(
                if file.is_some() {
                    Intent::NewWindow
                } else {
                    intent
                },
                &self.windows,
            ),
            process: Process::Starting(app.launch(
                intent,
                file,
                services,
                socket,
                token,
                self.launcher.clone(),
            )),
            group: None,
            detached: None,
        });
        id
    }

    pub fn key(&self, id: RunId) -> Option<AppKey> {
        self.runs.iter().find(|r| r.id == id).map(|r| r.app)
    }

    pub fn owner(&self, id: WindowId) -> Option<AppKey> {
        self.windows.get(id)?.app(&self.runs)
    }

    pub fn failed(&self, id: RunId) -> bool {
        self.runs
            .iter()
            .find(|r| r.id == id)
            .is_none_or(|r| r.failed() && !self.windows.has(id))
    }

    /// When a tile without a window gives up. Not while Android starts: that
    /// takes half a minute, and droidloom's command waits for it.
    pub fn deadline(&self, opening: &Opening) -> Option<Instant> {
        let mut from = opening.start;
        if let Some(run) = self.runs.iter().find(|r| r.id == opening.run)
            && run.package.is_some()
        {
            if matches!(run.process, Process::Starting(_) | Process::Running { .. }) {
                return None;
            }
            from = from.max(run.due);
        }
        Some(from + LAUNCH_TIMEOUT)
    }

    /// Android names the window of each launch, also of one whose tile the
    /// user has dismissed meanwhile.
    pub fn answered<W>(&mut self, wm: &WindowManager<W>, task: TaskId, now: Instant) {
        let window = wm.index(task).and_then(|i| wm.tasks()[i].window_id());
        let Some(root) = window.and_then(|w| self.windows.get(w)) else {
            return;
        };
        let (window, package) = (root.id, root.package.clone());
        let windows = &self.windows;
        if package.is_some()
            && let Some(run) = self
                .runs
                .iter()
                .rposition(|r| r.package == package && r.pending(windows, now))
        {
            if !self.windows.activated(window, self.runs[run].id) {
                // The window of another icon of this package.
                self.runs[run].detached = Some(Detached::Forwarded);
            }
            self.dirty = true;
        }
    }

    /// The application view is derived from the current bindings on
    /// demand. There is no second mutable list of windows per desktop ID.
    fn confirmed(&self, key: AppKey) -> impl Iterator<Item = &Root> {
        self.windows
            .roots
            .iter()
            .filter(move |w| w.binding.is_some() && w.app(&self.runs) == Some(key))
    }

    fn activity(&self, key: AppKey) -> Option<activity::Activity> {
        let mut windows = self.confirmed(key).map(|w| self.visibility.get(w.id));
        let mut result = windows.next()??;
        for state in windows {
            result = result.combined(state?);
        }
        Some(result)
    }

    fn confirmed_task<W>(&self, wm: &WindowManager<W>, key: AppKey) -> Option<TaskId> {
        let window = self
            .windows
            .choose(|w| w.binding.is_some() && w.app(&self.runs) == Some(key))?;
        wm.task_for_window(window)
    }

    fn reported_task<W>(&self, wm: &WindowManager<W>, key: AppKey) -> Option<TaskId> {
        // A saved card is a request for its installed entry. A matching
        // client string cannot erase the card or intercept a restore.
        if wm
            .tasks()
            .iter()
            .any(|t| t.reopen().is_some_and(|c| c.app == key))
        {
            return None;
        }
        // Which of a package's icons a window belongs to only Android knows.
        if let Some(package) = self.catalog.get(key.0).and_then(|a| a.package.as_deref())
            && self.catalog.package(package).nth(1).is_some()
        {
            return None;
        }
        let window = self
            .windows
            .choose(|w| w.binding.is_none() && w.reported == Some(key))?;
        wm.task_for_window(window)
    }

    pub fn launch_target<W>(
        &mut self,
        wm: &WindowManager<W>,
        run: RunId,
        activated: Option<TaskId>,
    ) -> Option<TaskId> {
        let index = self.runs.iter().position(|r| r.id == run)?;
        let request = &self.runs[index];
        let key = request.app;
        if let Some(task) = activated
            && let Some(window) = wm.tasks().get(wm.index(task)?)?.window_id()
            && request.goal.accepts(window)
            && self.windows.get(window)?.package == request.package
        {
            let android = request.package.is_some();
            if self.windows.activated(window, run) {
                self.dirty = true;
                return Some(task);
            }
            if android || self.owner(window) == Some(key) {
                self.runs[index].detached = Some(Detached::Forwarded);
                return Some(task);
            }
        }
        // Mere app_id similarity never authorizes a pending focus change.
        // A browser can create a new root on the original process even
        // though the command that requested it has already returned.
        let window = self.windows.choose(|w| {
            request.goal.accepts(w.id)
                && (w.belongs_to(run)
                    || matches!(request.goal, Goal::NewWindow(_))
                        && w.binding.is_some()
                        && w.app(&self.runs) == Some(key))
        })?;
        if !self.windows.get(window)?.belongs_to(run) {
            self.runs[index].detached = Some(Detached::Forwarded);
        }
        wm.task_for_window(window)
    }

    fn refresh_windows(&mut self, mut next: Vec<Root>, now: Instant) {
        for root in &mut next {
            root.refresh(self.windows.get(root.id), &self.runs);
        }
        let old = Windows {
            roots: std::mem::replace(&mut self.windows.roots, next),
            ..Default::default()
        };
        self.windows.link_siblings();
        for run in &mut self.runs {
            run.observe(&old, &self.windows, now);
        }
    }

    fn poll_membership(&mut self) -> bool {
        let Some(wait) = &self.membership else {
            return false;
        };
        let matches = match wait.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Vec::new(),
            Ok(result) => result,
        };
        self.membership = None;
        let mut changed = false;
        for root in self
            .windows
            .roots
            .iter_mut()
            .filter(|w| w.binding.is_none())
        {
            let mut sources = matches.iter().filter(|(id, _)| *id == root.id);
            if let Some(&(_, id)) = sources.next()
                && sources.next().is_none()
                && let Some(run) = self.runs.iter_mut().find(|r| r.id == id)
            {
                root.binding = Some(Binding {
                    run: id,
                    origin: Origin::Scope,
                });
                run.detached = None;
                changed = true;
            }
        }
        if changed {
            self.windows.link_siblings();
        }
        changed
    }

    pub fn reconcile(
        &mut self,
        wm: &mut WindowManager<WlSurface>,
        server: &Server,
        services: &Services,
        opening: Option<RunId>,
        now: Instant,
    ) -> Changes {
        let topology = self.topology != server.topology_revision();
        self.topology = server.topology_revision();
        let dirty = std::mem::take(&mut self.dirty);
        if dirty || topology {
            // Replacing the receiver discards obsolete membership results.
            let next = wm
                .tasks()
                .iter()
                .filter_map(|t| {
                    let surface = t.surface()?;
                    let id = app_id(surface);
                    let package = id.clone().filter(|_| android(surface));
                    let hint = match &package {
                        Some(name) => self.catalog.package(name).next(),
                        None => id.and_then(|id| self.catalog.resolve(&id)),
                    };
                    Some(Root {
                        package,
                        ..Root::new(t.window_id()?, server.application_peer(surface), hint)
                    })
                })
                .collect();
            self.refresh_windows(next, now);
            self.membership = windows::match_scopes(&self.runs, &self.windows, services);
        } else if !self.poll_membership() {
            self.runs.retain(|r| r.keep(&self.windows, opening, now));
            return Changes {
                deck: false,
                topology,
                association: false,
            };
        }

        let mut saved: Vec<_> = wm.tasks().iter().filter_map(|t| t.reopen()).collect();
        for run in &self.runs {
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
            self.catalog.has(entry.app) && self.confirmed_task(wm, entry.app).is_none()
        });
        saved.truncate(history::LIMIT);
        let deck = wm.set_reopen(&saved);
        self.runs.retain(|r| r.keep(&self.windows, opening, now));
        self.publish(wm, services);
        Changes {
            deck,
            topology,
            association: true,
        }
    }

    fn history_order(&self) -> Vec<AppKey> {
        let mut live: Vec<_> = self
            .windows
            .roots
            .iter()
            .filter_map(|w| {
                let binding = w.binding?;
                Some((w.last_used, binding.run.0, self.key(binding.run)?))
            })
            .collect();
        live.sort_by_key(|&(used, run, _)| std::cmp::Reverse((used, run)));
        live.into_iter().map(|(_, _, app)| app).collect()
    }

    fn publish(&mut self, wm: &WindowManager<WlSurface>, services: &Services) {
        let saved = wm.tasks().iter().filter_map(|t| t.reopen().map(|r| r.app));
        self.history.publish(
            self.history_order().into_iter().chain(saved),
            &self.catalog,
            services,
        );
    }

    pub fn presented(&mut self, wm: &WindowManager<WlSurface>, services: &Services) {
        if let Some(id) = self.visibility.foreground()
            && self.windows.presented(id)
        {
            self.publish(wm, services);
        }
    }

    pub fn inspect(&self, wm: &WindowManager<WlSurface>, now: Instant) -> serde_json::Value {
        use crate::wm::Content;
        let tasks: Vec<_> = wm
            .tasks()
            .iter()
            .map(|t| {
                let root = t.window_id().and_then(|id| self.windows.get(id));
                let binding = root.and_then(|w| w.binding);
                let app = root
                    .and_then(|w| w.app(&self.runs))
                    .or_else(|| t.reopen().map(|r| r.app));
                let state = match t.content {
                    Content::Settings => "builtin",
                    Content::Reopen(_) => "reopen",
                    Content::Window(id, _) => {
                        self.visibility.get(id).map_or("mapping", |a| a.name(now))
                    }
                };
                let origin = binding
                    .map(|b| b.origin.name())
                    .or_else(|| root?.reported.map(|_| "reported"));
                let scoped = binding.is_some_and(|b| {
                    matches!(b.origin, Origin::Child | Origin::Scope)
                        && self.runs.iter().any(|r| r.id == b.run && r.group.is_some())
                });
                serde_json::json!({
                    "id":t.id.0,"state":state,"run":binding.map(|b|b.run.0),
                    "desktop_id":app.map(|a|&self.catalog[a.0].id),"origin":origin,"scoped":scoped,
                    "preferred":app.is_some_and(|key|self.select(wm,key,Intent::Activate,now)==Selection::Activate(t.id)),
                    "application_state":binding.and(app).and_then(|key|self.activity(key)).map(|state|state.name(now))
                })
            })
            .collect();
        serde_json::json!({"tasks":tasks,"runs":self.runs.len(),"memory":self.memory.report()})
    }
}

#[cfg(test)]
mod tests;
