use crate::{
    shell_ui::{Notice, ShellUi, SystemUi},
    state::ShellState,
};
use slint::ComponentHandle;
use smithay::reexports::calloop::{
    LoopHandle,
    ping::{self, Ping},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use zbus::{connection::Builder, message::Header, zvariant::OwnedValue};

const BUS: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const LIMIT: usize = 64;

/// Incremented under the inbox lock, including replacements with the same
/// public D-Bus id. The displayed list is a capability for this revision only.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Revision(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeId(pub u32);

#[derive(Clone, Copy, Default)]
pub struct Model {
    pub revision: Revision,
    pub banner: Option<NoticeId>,
}

impl Model {
    pub fn contains(self, banner: crate::system::Banner) -> bool {
        self.banner == Some(banner.id) && self.revision == banner.revision
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Clear,
    Dismiss(NoticeId),
    Expand(NoticeId),
    Hide(NoticeId),
    Invoke(NoticeId, String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    ToggleQuiet,
    At(Revision, Action),
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Ignore,
    Stay,
    Open,
    Close,
}

struct Entry {
    id: u32,
    owner: String,
    app: String,
    title: String,
    body: String,
    urgent: bool,
    actions: Vec<(String, String)>,
    resident: bool,
    transient: bool,
    expires: Option<Instant>,
}
impl Entry {
    fn row(&self) -> Notice {
        let mut labels = self
            .actions
            .iter()
            .filter(|(k, _)| k != "default")
            .map(|(key, label)| (key.as_str(), label.as_str()));
        let (primary_key, primary) = labels.next().unwrap_or_default();
        let (secondary_key, secondary) = labels.next().unwrap_or_default();
        Notice {
            id: self.id as i32,
            app: self.app.as_str().into(),
            title: self.title.as_str().into(),
            body: self.body.as_str().into(),
            urgent: self.urgent,
            primary: primary.into(),
            primary_key: primary_key.into(),
            secondary: secondary.into(),
            secondary_key: secondary_key.into(),
        }
    }
}
enum Signal {
    Closed(u32, u32),
    Action(u32, String),
}
struct Inbox {
    revision: Revision,
    next: u32,
    entries: Vec<Entry>,
    banner: Option<(u32, Instant)>,
    dirty: bool,
    out: mpsc::UnboundedSender<Signal>,
}
impl Inbox {
    fn remove(&mut self, id: u32, reason: u32) {
        if let Some(i) = self.entries.iter().position(|e| e.id == id) {
            self.revision.0 = self.revision.0.wrapping_add(1);
            self.entries.remove(i);
            if self.banner.is_some_and(|(b, _)| b == id) {
                self.banner = None;
            }
            self.dirty = true;
            let _ = self.out.send(Signal::Closed(id, reason));
        }
    }
    /// The answer to a notification that nobody will see.
    fn refuse(&mut self) -> u32 {
        self.next = self.next % (i32::MAX as u32) + 1;
        let _ = self.out.send(Signal::Closed(self.next, 4));
        self.next
    }
    fn put(&mut self, mut entry: Entry, replace: u32, popup: bool) -> u32 {
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.id == replace && e.owner == entry.owner)
        {
            entry.id = self.entries.remove(i).id;
            if self.banner.is_some_and(|(b, _)| b == replace) {
                self.banner = None;
            }
        } else {
            if self.entries.len() >= LIMIT {
                self.remove(self.entries.last().unwrap().id, 4);
            }
            loop {
                self.next = self.next % (i32::MAX as u32) + 1;
                if !self.entries.iter().any(|e| e.id == self.next) {
                    break;
                }
            }
            entry.id = self.next;
        }
        let id = entry.id;
        if popup {
            self.banner = Some((
                id,
                Instant::now() + Duration::from_secs(if entry.urgent { 8 } else { 5 }),
            ));
        }
        self.revision.0 = self.revision.0.wrapping_add(1);
        self.entries.insert(0, entry);
        self.dirty = true;
        id
    }
    fn expire(&mut self, now: Instant) {
        if self.banner.is_some_and(|(_, t)| now >= t) {
            self.banner = None;
            self.dirty = true;
        }
        while let Some(e) = self
            .entries
            .iter()
            .find(|e| e.expires.is_some_and(|t| now >= t))
        {
            self.remove(e.id, 1);
        }
    }
    fn act(&mut self, revision: Revision, action: Action) -> Effect {
        // A D-Bus message may already have changed the inbox even though
        // the Slint model has not been refreshed by the event loop yet.
        if revision != self.revision {
            return Effect::Ignore;
        }
        let id = match &action {
            Action::Clear => {
                while let Some(e) = self.entries.last() {
                    self.remove(e.id, 2);
                }
                return Effect::Stay;
            }
            Action::Dismiss(id) => {
                self.remove(id.0, 2);
                return Effect::Stay;
            }
            Action::Expand(id) | Action::Hide(id) | Action::Invoke(id, _) => id.0,
        };
        let Some(e) = self.entries.iter().find(|e| e.id == id) else {
            return Effect::Ignore;
        };
        if self.banner.is_some_and(|(b, _)| b == id) {
            self.banner = None;
            self.dirty = true;
        }
        match action {
            Action::Expand(_) => Effect::Open,
            Action::Hide(_) => Effect::Stay,
            Action::Invoke(_, key) if e.actions.iter().any(|(k, _)| *k == key) => {
                let _ = self.out.send(Signal::Action(id, key));
                if !e.resident {
                    self.remove(id, 2);
                }
                Effect::Close
            }
            Action::Invoke(_, key) if key == "default" => Effect::Open,
            _ => Effect::Ignore,
        }
    }
}

struct Service(Arc<Mutex<Inbox>>, Ping);
fn text(s: &str, limit: usize) -> String {
    s.chars()
        .take(limit)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
fn sender(h: &Header<'_>) -> String {
    h.sender().map(ToString::to_string).unwrap_or_default()
}
#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Service {
    fn get_capabilities(&self) -> Vec<&str> {
        vec!["body", "actions", "persistence"]
    }
    #[zbus(out_args("name", "vendor", "version", "spec_version"))]
    fn get_server_information(&self) -> (&str, &str, &str, &str) {
        ("Cheetah Shell", "Cheetah", env!("CARGO_PKG_VERSION"), "1.2")
    }
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        _app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> u32 {
        let entry = hints.get("desktop-entry");
        let entry = entry.and_then(|v| <&str>::try_from(v).ok());
        if crate::applications::silenced(app_name, entry.unwrap_or_default()) {
            return self.0.lock().unwrap().refuse();
        }
        let hint = |k: &str| {
            hints
                .get(k)
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
        };
        let urgency = hints
            .get("urgency")
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(1);
        let transient = hint("transient");
        let ttl = match expire_timeout {
            n if n > 0 => Some(Duration::from_millis(n as u64)),
            _ if transient => Some(Duration::from_secs(5)),
            _ => None,
        };
        let entry = Entry {
            id: 0,
            owner: sender(&header),
            app: text(app_name, 80),
            title: text(summary, 200),
            body: text(body, 1000),
            urgent: urgency == 2,
            actions: actions
                .as_chunks::<2>()
                .0
                .iter()
                .take(16)
                .filter(|a| a[0].len() <= 256)
                .map(|a| (a[0].clone(), text(&a[1], 80)))
                .collect(),
            resident: hint("resident"),
            transient,
            expires: ttl.map(|t| Instant::now() + t),
        };
        let id = self.0.lock().unwrap().put(entry, replaces_id, urgency != 0);
        self.1.ping();
        id
    }
    fn close_notification(&self, id: u32, #[zbus(header)] header: Header<'_>) {
        let mut inbox = self.0.lock().unwrap();
        if inbox
            .entries
            .iter()
            .any(|e| e.id == id && e.owner == sender(&header))
        {
            inbox.remove(id, 3);
            self.1.ping();
        }
    }
    #[zbus(signal)]
    async fn notification_closed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn action_invoked(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

pub struct Hub {
    inbox: Arc<Mutex<Inbox>>,
    quiet: bool,
    deadline: Option<Instant>,
}
impl Hub {
    pub fn new(
        handle: &LoopHandle<'_, ShellState>,
        services: &crate::services::Services,
        enable: bool,
    ) -> anyhow::Result<Self> {
        let (out, mut rx) = mpsc::unbounded_channel();
        let inbox = Arc::new(Mutex::new(Inbox {
            revision: Revision::default(),
            next: 0,
            entries: vec![],
            banner: None,
            dirty: true,
            out,
        }));
        if enable {
            let (ping, source) = ping::make_ping()?;
            handle
                .insert_source(source, |_, _, _| ())
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            let service = Service(inbox.clone(), ping);
            services.spawn(async move {
                let result = async {
                    Builder::session()?
                        .serve_at(PATH, service)?
                        .name(BUS)?
                        .build()
                        .await
                }
                .await;
                let conn = match result {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(%e,"notification service unavailable");
                        return;
                    }
                };
                while let Some(signal) = rx.recv().await {
                    let sent = match signal {
                        Signal::Closed(id, reason) => {
                            conn.emit_signal(
                                None::<&str>,
                                PATH,
                                BUS,
                                "NotificationClosed",
                                &(id, reason),
                            )
                            .await
                        }
                        Signal::Action(id, key) => {
                            conn.emit_signal(None::<&str>, PATH, BUS, "ActionInvoked", &(id, key))
                                .await
                        }
                    };
                    if let Err(e) = sent {
                        tracing::warn!(%e,"notification signal");
                    }
                }
            });
        }
        let quiet = crate::services::preferences::config_file("quiet")
            .and_then(|p| std::fs::read_to_string(p).ok())
            .is_some_and(|s| s.trim() == "1");
        Ok(Self {
            inbox,
            quiet,
            deadline: None,
        })
    }
    pub fn timeout(&self) -> Option<Duration> {
        self.deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    }
    pub fn update(
        &mut self,
        input: &mut ShellState,
        ui: &mut ShellUi,
        services: &crate::services::Services,
    ) {
        let mut inbox = self.inbox.lock().unwrap();
        let now = Instant::now();
        inbox.expire(now);
        let policy = input.policy();
        for request in input.notice_actions.drain(..) {
            if !policy.accepts_notices() {
                continue;
            }
            match request {
                Request::ToggleQuiet => {
                    self.quiet = !self.quiet;
                    services.save(crate::services::preferences::Edit::Quiet(self.quiet));
                    inbox.dirty = true;
                }
                Request::At(revision, action) => match inbox.act(revision, action) {
                    Effect::Ignore => continue,
                    Effect::Open => input.shade.open(now),
                    Effect::Close => input.shade.close(now),
                    Effect::Stay => {}
                },
            }
            input.requests.request(crate::scheduler::Reason::Shell);
        }
        if (input.covered() || input.lock.held() || self.quiet || input.shade.position > 0.)
            && inbox.banner.take().is_some()
        {
            inbox.dirty = true;
        }
        if !std::mem::take(&mut inbox.dirty) {
            return;
        }
        self.deadline = inbox
            .entries
            .iter()
            .filter_map(|e| e.expires)
            .chain(inbox.banner.map(|(_, d)| d))
            .min();
        let sys = ui.bar.global::<SystemUi>();
        let rows: Vec<_> = inbox
            .entries
            .iter()
            .filter(|e| !e.transient)
            .map(Entry::row)
            .collect();
        sys.set_notices(rows.as_slice().into());
        let changed = sys.get_quiet() != self.quiet;
        sys.set_quiet(self.quiet);
        let banner = inbox
            .entries
            .iter()
            .find(|e| Some(e.id) == inbox.banner.map(|b| b.0))
            .map(Entry::row)
            .unwrap_or_default();
        input.notices = Model {
            revision: inbox.revision,
            banner: inbox.banner.map(|(id, _)| NoticeId(id)),
        };
        sys.set_banner(banner);
        if changed {
            ui.invalidate_settings();
        }
        ui.invalidate_notices();
        input.requests.request(crate::scheduler::Reason::Shell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inbox() -> (Inbox, mpsc::UnboundedReceiver<Signal>) {
        let (out, rx) = mpsc::unbounded_channel();
        (
            Inbox {
                revision: Revision::default(),
                next: 0,
                entries: vec![],
                banner: None,
                dirty: false,
                out,
            },
            rx,
        )
    }
    fn entry(owner: &str) -> Entry {
        Entry {
            id: 0,
            owner: owner.into(),
            app: "Test".into(),
            title: "Hello".into(),
            body: String::new(),
            urgent: false,
            actions: vec![
                ("default".into(), "Open".into()),
                ("reply".into(), "Reply".into()),
            ],
            resident: false,
            transient: false,
            expires: None,
        }
    }
    #[test]
    fn replace_then_invoke() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0, true);
        assert_eq!(i.put(entry("a"), id, true), id);
        assert_ne!(i.put(entry("b"), id, false), id);
        assert_eq!(i.entries.len(), 2);
        i.act(i.revision, Action::Invoke(NoticeId(id), "reply".into()));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Action(n,key) if n==id && key=="reply"));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,2) if n==id));
        assert!(i.banner.is_none());
    }
    #[test]
    fn expiry_and_resident_action() {
        let (mut i, mut rx) = inbox();
        let mut item = entry("a");
        item.resident = true;
        item.expires = Some(Instant::now());
        let id = i.put(item, 0, true);
        i.act(i.revision, Action::Invoke(NoticeId(id), "default".into()));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Action(n,key) if n==id && key=="default"));
        assert_eq!(i.entries.len(), 1);
        i.expire(Instant::now());
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,1) if n==id));
        assert!(i.entries.is_empty());
    }
    #[test]
    fn a_refused_notification_is_over_at_once() {
        let (mut i, mut rx) = inbox();
        let first = i.put(entry("a"), 0, false);
        let id = i.refuse();
        assert_ne!(id, first);
        assert_eq!(i.entries.len(), 1);
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,4) if n==id));
    }
    #[test]
    fn bounded_and_clearable() {
        let (mut i, _) = inbox();
        for _ in 0..LIMIT + 3 {
            i.put(entry("a"), 0, true);
        }
        assert_eq!(i.entries.len(), LIMIT);
        i.act(i.revision, Action::Clear);
        assert!(i.entries.is_empty() && i.banner.is_none());
    }

    #[test]
    fn no_action_on_a_replaced_or_expired_row_before_the_ui_refreshes() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0, true);
        let displayed = i.revision;
        let mut next = entry("a");
        next.actions = vec![("delete".into(), "Delete".into())];
        assert_eq!(i.put(next, id, true), id);
        for action in [
            Action::Clear,
            Action::Dismiss(NoticeId(id)),
            Action::Invoke(NoticeId(id), "delete".into()),
        ] {
            assert_eq!(i.act(displayed, action), Effect::Ignore);
        }
        assert!(rx.try_recv().is_err());
        let displayed = i.revision;
        assert_eq!(
            i.act(displayed, Action::Invoke(NoticeId(id), "reply".into())),
            Effect::Ignore
        );
        assert!(rx.try_recv().is_err());
        i.entries[0].expires = Some(Instant::now());
        i.expire(Instant::now());
        assert_eq!(
            i.act(displayed, Action::Invoke(NoticeId(id), "delete".into())),
            Effect::Ignore
        );
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,1) if n==id));
        assert!(rx.try_recv().is_err());
    }
}
