//! Each mapped root has at most one launch association. The client's
//! mutable app_id is kept separate and can only influence a catalog hint.
use super::{AppKey, Process, Run, RunId, WindowId, scope};
use crate::{server::ApplicationPeer, services::Services};
use std::{collections::HashMap, sync::mpsc::Receiver, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Child,
    Scope,
    Service,
    Token,
    Connection,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Self::Child => "child",
            Self::Scope => "scope",
            Self::Service => "dbus",
            Self::Token => "activation",
            Self::Connection => "connection",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    pub run: RunId,
    pub origin: Origin,
}

#[derive(Debug)]
pub(super) struct Root {
    pub id: WindowId,
    pub peer: Option<ApplicationPeer>,
    /// The package of an Android window.
    pub package: Option<String>,
    pub reported: Option<AppKey>,
    pub binding: Option<Binding>,
    pub close: Option<Instant>,
    pub last_used: u64,
}

impl Root {
    pub fn new(id: WindowId, peer: Option<ApplicationPeer>, reported: Option<AppKey>) -> Self {
        Self {
            id,
            peer,
            package: None,
            reported,
            binding: None,
            close: None,
            last_used: 0,
        }
    }

    pub fn belongs_to(&self, run: RunId) -> bool {
        self.binding.is_some_and(|b| b.run == run)
    }

    pub fn app(&self, runs: &[Run]) -> Option<AppKey> {
        match self.binding {
            Some(b) => runs.iter().find(|r| r.id == b.run).map(|r| r.app),
            None => self.reported,
        }
    }

    fn evidence(&self, runs: &[Run]) -> Option<Binding> {
        let peer = self.peer.as_ref()?;
        // A desktop wrapper that hands off to an existing service can
        // have a different PID from the GUI. Never promote its name to PID
        // authority. A bus reply pins the unique responder with a pidfd.
        runs.iter().rev().find_map(|run| {
            if !run.goal.accepts(self.id) {
                return None;
            }
            let origin = match &run.process {
                Process::Running { pid, .. }
                    if peer.pid == *pid && peer.connected >= run.started =>
                {
                    Origin::Child
                }
                Process::Activated(Some(service)) if service.matches(peer.pid) => Origin::Service,
                _ => return None,
            };
            Some(Binding {
                run: run.id,
                origin,
            })
        })
    }

    pub fn refresh(&mut self, old: Option<&Root>, runs: &[Run]) {
        if let Some(old) = old {
            self.close = old.close;
            self.last_used = old.last_used;
            self.binding = old.binding;
        }
        // Delivery of the token can beat the spawn or D-Bus reply.
        if let Some(b) = self.evidence(runs)
            && self.binding.is_none_or(|known| known.run == b.run)
        {
            self.binding = Some(b);
        }
    }
}

#[derive(Default)]
pub(super) struct Windows {
    pub roots: Vec<Root>,
    pub(super) clock: u64,
}

impl Windows {
    pub fn get(&self, id: WindowId) -> Option<&Root> {
        self.roots.iter().find(|w| w.id == id)
    }

    pub fn owned(&self, run: RunId) -> impl Iterator<Item = &Root> {
        self.roots.iter().filter(move |w| w.belongs_to(run))
    }

    pub fn has(&self, run: RunId) -> bool {
        self.owned(run).next().is_some()
    }

    /// A rejected frame, an overview thumbnail or a keyboard grab must
    /// not rewrite the order in which the user visited application windows.
    pub fn presented(&mut self, id: WindowId) -> bool {
        let Some(root) = self.roots.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if root.last_used != 0 && root.last_used == self.clock {
            return false;
        }
        self.clock = self
            .clock
            .checked_add(1)
            .expect("exhausted presentation order");
        root.last_used = self.clock;
        true
    }

    pub fn choose(&self, mut accepts: impl FnMut(&Root) -> bool) -> Option<WindowId> {
        // Preserve the first mapping for ties until either has been shown.
        self.roots
            .iter()
            .rev()
            .filter(|root| accepts(root))
            .max_by_key(|root| (root.binding.is_some(), root.last_used))
            .map(|root| root.id)
    }

    /// A launch token can select a window of a delegated program, even
    /// when its .desktop file and Wayland app_id have different names.
    /// It cannot transfer an existing mapping between unrelated launches.
    pub fn activated(&mut self, window: WindowId, run: RunId) -> bool {
        let Some(root) = self.roots.iter_mut().find(|w| w.id == window) else {
            return false;
        };
        if let Some(binding) = root.binding {
            return binding.run == run;
        }
        root.binding = Some(Binding {
            run,
            origin: Origin::Token,
        });
        self.link_siblings();
        true
    }

    /// A token can arrive on just one window of a browser. Propagate it
    /// only on that exact live Wayland connection, never by PID or title.
    /// All Android applications share one connection, so it tells nothing.
    pub fn link_siblings(&mut self) {
        let mut known = HashMap::new();
        for root in &self.roots {
            if let (Some(peer), Some(b), None) = (&root.peer, root.binding, &root.package) {
                known
                    .entry(peer.client.clone())
                    .and_modify(|id| {
                        if *id != Some(b.run) {
                            *id = None
                        }
                    })
                    .or_insert(Some(b.run));
            }
        }
        for root in &mut self.roots {
            if root.binding.is_none()
                && root.package.is_none()
                && let Some(peer) = &root.peer
                && let Some(&Some(run)) = known.get(&peer.client)
            {
                root.binding = Some(Binding {
                    run,
                    origin: Origin::Connection,
                });
            }
        }
    }
}

/// Resolve forked processes on a worker only when the set of windows or
/// launch scopes changes. The result names exact mapping IDs, not PIDs.
type Candidates = (RunId, scope::Group, Vec<(WindowId, u32)>);
pub(super) type Matches = Vec<(WindowId, RunId)>;

pub(super) fn match_scopes(
    runs: &[Run],
    windows: &Windows,
    services: &Services,
) -> Option<Receiver<Matches>> {
    let candidates: Vec<Candidates> = runs
        .iter()
        .filter_map(|run| {
            let group = run.group.as_ref()?;
            let pending: Vec<_> = windows
                .roots
                .iter()
                .filter_map(|window| {
                    let peer = window.peer.as_ref()?;
                    (window.binding.is_none()
                        && run.goal.accepts(window.id)
                        && peer.connected >= run.started)
                        .then_some((window.id, peer.pid))
                })
                .collect();
            (!pending.is_empty()).then(|| (run.id, group.clone(), pending))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    Some(services.request(move |_| async move {
        tokio::task::spawn_blocking(move || {
            let mut matches = Vec::new();
            for (run, group, pending) in candidates {
                if let Ok(members) = group.members() {
                    matches.extend(
                        pending
                            .into_iter()
                            .filter(|(_, pid)| members.contains(pid))
                            .map(|(id, _)| (id, run)),
                    );
                }
            }
            matches
        })
        .await
        .unwrap_or_default()
    }))
}
