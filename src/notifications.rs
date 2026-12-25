use crate::{
    shell_ui::{ShellUi, SystemUi},
    state::ShellState,
};
use bell::{Bell, Ring};
use chrono::{DateTime, Local};
use picture::{Hints, Pixels};
use slint::ComponentHandle;
use smithay::reexports::calloop::{
    LoopHandle,
    ping::{self, Ping},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use zbus::{connection::Builder, message::Header};

mod bell;
pub mod list;
mod picture;

const BUS: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const LIMIT: usize = 64;
/// A card has room for this many.
const BUTTONS: usize = 3;
/// A new version of a notification is news if the last one is older than this.
/// Progress of a download is not.
const PAUSE: Duration = Duration::from_secs(10);

/// Incremented under the inbox lock, including replacements with the same
/// public D-Bus id. The displayed list is a capability for what it had then.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision(u64);

impl Revision {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NoticeId(pub u32);

#[derive(Clone, Copy, Default)]
pub struct Model {
    pub revision: Revision,
    /// With the revision that gave it its title and its actions.
    pub banner: Option<(NoticeId, Revision)>,
}

impl Model {
    pub fn contains(self, banner: crate::system::Banner) -> bool {
        self.banner == Some((banner.id, banner.revision))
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
    Toggle(Setting),
    At(Revision, Action),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    /// Do not disturb.
    Quiet,
    /// Light the cover up.
    Wake,
    /// Name the applications on the cover.
    Names,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    quiet: bool,
    wake: bool,
    names: bool,
}

impl Setting {
    /// In the configuration directory.
    pub fn file(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Wake => "notice-wake",
            Self::Names => "notice-names",
        }
    }
}

impl Settings {
    fn load() -> Self {
        let flag = |setting: Setting, default| {
            crate::services::preferences::config_file(setting.file())
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map_or(default, |s| s.trim() == "1")
        };
        Self {
            quiet: flag(Setting::Quiet, false),
            wake: flag(Setting::Wake, true),
            names: flag(Setting::Names, true),
        }
    }
    fn toggle(&mut self, setting: Setting) -> bool {
        let value = match setting {
            Setting::Quiet => &mut self.quiet,
            Setting::Wake => &mut self.wake,
            Setting::Names => &mut self.names,
        };
        *value = !*value;
        *value
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Ignore,
    Stay,
    Open,
    Close,
    /// Go to the application of this desktop entry, if there is one.
    Application(u32, String),
}

/// A notification as the shell shows it.
#[derive(Clone)]
pub struct Row {
    pub id: NoticeId,
    /// Notifications of one application belong together.
    pub group: String,
    pub app: String,
    /// The desktop entry, or nothing.
    pub desktop: String,
    pub icon: String,
    pub title: String,
    pub body: String,
    pub time: DateTime<Local>,
    pub urgent: bool,
    /// Keys and labels.
    pub actions: Vec<(String, String)>,
    pub picture: Option<Pixels>,
    /// Whether the user may take it away.
    pub clearable: bool,
}

#[derive(Clone)]
struct Entry {
    id: u32,
    owner: String,
    app: String,
    /// The desktop entry of the application, if it says so.
    desktop: Option<String>,
    ring: &'static str,
    /// Low urgency: it only waits in the list.
    low: bool,
    /// The sender knows itself whether it asks for attention.
    alert: Option<bool>,
    /// Whether the user may take it away. A call stays until it ends.
    clearable: bool,
    /// The application makes its own sound.
    silent: bool,
    title: String,
    body: String,
    urgent: bool,
    actions: Vec<(String, String)>,
    resident: bool,
    transient: bool,
    expires: Option<Instant>,
    /// Of this version.
    arrived: Instant,
    /// The user has put its banner away. It has been seen.
    seen: bool,
    /// The revision that brought its title and its actions. Somebody who saw
    /// an older list does not know what a tap would do.
    since: Revision,
    /// When it asked for attention the last time.
    time: DateTime<Local>,
    /// The name of an icon.
    icon: String,
    /// A file or an icon for the picture, if the message has no pixels.
    file: Option<String>,
    picture: Option<Pixels>,
}
impl Entry {
    fn ring(&self) -> Ring {
        Ring {
            app: self.desktop.clone().unwrap_or_else(|| self.app.clone()),
            event: self.ring,
            silent: self.silent,
        }
    }
    /// Whether it asks for attention after `old`, which it replaces.
    fn alerts_after(&self, old: &Self) -> bool {
        if self.urgent && !old.urgent {
            return true;
        }
        let changed = (&self.title, &self.body) != (&old.title, &old.body);
        !old.seen && changed && self.arrived.duration_since(old.arrived) >= PAUSE
    }
    fn row(&self) -> Row {
        let desktop = self.desktop.clone().unwrap_or_default();
        let group = [&desktop, &self.app, &self.owner];
        let group = group.into_iter().find(|s| !s.is_empty()).cloned();
        Row {
            id: NoticeId(self.id),
            group: group.unwrap_or_default(),
            app: self.app.clone(),
            desktop,
            icon: self.icon.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
            time: self.time,
            urgent: self.urgent,
            actions: self
                .actions
                .iter()
                .filter(|(key, _)| key != "default")
                .take(BUTTONS)
                .cloned()
                .collect(),
            picture: self.picture.clone(),
            clearable: self.clearable,
        }
    }
}
enum Signal {
    /// Goes before the action it belongs to.
    Token(u32, String),
    Closed(u32, u32),
    Action(u32, String),
}
struct Inbox {
    revision: Revision,
    next: u32,
    entries: Vec<Entry>,
    /// Those that the user has dealt with. Their application may go on
    /// replacing them.
    gone: VecDeque<Entry>,
    banner: Option<(u32, Instant)>,
    /// Those that ask for attention since the last update of the shell.
    news: Vec<u32>,
    dirty: bool,
    out: mpsc::UnboundedSender<Signal>,
}
impl Inbox {
    fn remove(&mut self, id: u32, reason: u32) {
        if let Some(i) = self.entries.iter().position(|e| e.id == id) {
            self.revision = self.revision.next();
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
    /// The user has answered it.
    fn finish(&mut self, id: u32) {
        let stays = |e: &Entry| e.resident || !e.clearable;
        if self.entries.iter().any(|e| e.id == id && !stays(e)) {
            self.put_away(id, false);
        }
    }
    /// The user has dealt with it. `seen` also makes later versions quiet.
    fn put_away(&mut self, id: u32, seen: bool) {
        if let Some(entry) = self.entries.iter().find(|e| e.id == id) {
            let entry = Entry {
                seen,
                picture: None,
                ..entry.clone()
            };
            self.gone.truncate(LIMIT - 1);
            self.gone.push_front(entry);
        }
        self.remove(id, 2);
    }
    fn put(&mut self, mut entry: Entry, replace: u32) -> u32 {
        self.revision = self.revision.next();
        entry.since = self.revision;
        // Scripts send each version from a new connection, under the same name.
        let same = |e: &Entry| {
            e.id == replace && (e.owner == entry.owner || !e.app.is_empty() && e.app == entry.app)
        };
        let mut place = 0;
        let old = if let Some(i) = self.entries.iter().position(same) {
            place = i;
            Some(self.entries.remove(i))
        } else {
            let i = self.gone.iter().position(same);
            i.and_then(|i| self.gone.remove(i))
        };
        let news = || old.as_ref().is_none_or(|old| entry.alerts_after(old));
        let alert = entry.alert.unwrap_or_else(news);
        if self.entries.len() >= LIMIT {
            self.remove(self.entries.last().unwrap().id, 4);
        }
        if let Some(old) = old {
            entry.id = old.id;
            entry.seen = old.seen && !alert;
            if (&entry.title, &entry.actions) == (&old.title, &old.actions) {
                entry.since = old.since;
            }
            if entry.file == old.file && entry.picture.is_none() {
                entry.picture = old.picture;
            }
            if alert {
                place = 0;
            } else {
                entry.time = old.time;
            }
        } else {
            loop {
                self.next = self.next % (i32::MAX as u32) + 1;
                if !self.entries.iter().any(|e| e.id == self.next) {
                    break;
                }
            }
            entry.id = self.next;
        }
        let id = entry.id;
        if alert && (entry.alert.is_some() || !entry.low) {
            self.news.push(id);
            self.banner = Some((
                id,
                entry.arrived + Duration::from_secs(if entry.urgent { 8 } else { 5 }),
            ));
        }
        self.entries.insert(place.min(self.entries.len()), entry);
        self.dirty = true;
        id
    }
    /// The picture has been read. The notification may have another one now.
    fn illustrate(&mut self, id: u32, file: &str, picture: Pixels) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id)
            && e.file.as_deref() == Some(file)
        {
            e.picture = Some(picture);
            self.revision = self.revision.next();
            self.dirty = true;
        }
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
    fn act(
        &mut self,
        revision: Revision,
        action: Action,
        token: impl FnOnce() -> String,
    ) -> Effect {
        // A D-Bus message may already have changed the inbox even though
        // the display has not been refreshed yet. What came later, or means
        // something else now, is not what the user has seen.
        let id = match &action {
            Action::Clear => {
                let known = |e: &&Entry| e.since <= revision && e.clearable;
                let known = self.entries.iter().filter(known);
                for id in known.map(|e| e.id).collect::<Vec<_>>() {
                    self.put_away(id, true);
                }
                return Effect::Stay;
            }
            Action::Dismiss(id) | Action::Expand(id) | Action::Hide(id) | Action::Invoke(id, _) => {
                id.0
            }
        };
        let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.id == id && e.since <= revision)
        else {
            return Effect::Ignore;
        };
        if matches!(action, Action::Dismiss(_)) && e.clearable {
            self.put_away(id, true);
            return Effect::Stay;
        }
        if matches!(action, Action::Hide(_) | Action::Dismiss(_)) {
            e.seen = true;
        }
        if self.banner.is_some_and(|(b, _)| b == id) {
            self.banner = None;
            self.dirty = true;
        }
        match action {
            Action::Expand(_) => Effect::Open,
            Action::Hide(_) | Action::Dismiss(_) => Effect::Stay,
            Action::Invoke(_, key) if e.actions.iter().any(|(k, _)| *k == key) => {
                let _ = self.out.send(Signal::Token(id, token()));
                let _ = self.out.send(Signal::Action(id, key));
                self.finish(id);
                Effect::Close
            }
            Action::Invoke(_, key) if key == "default" => match &e.desktop {
                Some(entry) => Effect::Application(id, entry.clone()),
                None => Effect::Open,
            },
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
/// The whole text, with its paragraphs. A card shows two lines of it until it
/// is asked for more.
fn lines(s: &str) -> String {
    let lines: Vec<_> = s.trim().lines().map(|l| text(l, 4000)).collect();
    lines.join("\n").chars().take(4000).collect()
}
fn sender(h: &Header<'_>) -> String {
    h.sender().map(ToString::to_string).unwrap_or_default()
}
#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Service {
    fn get_capabilities(&self) -> Vec<&str> {
        vec!["body", "actions", "icon-static", "persistence"]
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
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> u32 {
        if crate::applications::silenced(app_name, hints.text("desktop-entry")) {
            return self.0.lock().unwrap().refuse();
        }
        let urgency = hints
            .values
            .get("urgency")
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(1);
        // An icon given as a file is most often a picture for this message.
        let icon = picture::source(app_icon).unwrap_or_default();
        let file = ["image-path", "image_path"]
            .into_iter()
            .find_map(|key| picture::source(hints.text(key)))
            .or_else(|| icon.starts_with('/').then(|| icon.clone()))
            .filter(|_| hints.picture.is_none());
        let transient = hints.flag("transient");
        let arrived = Instant::now();
        let ttl = match expire_timeout {
            n if n > 0 => Some(Duration::from_millis(n as u64)),
            _ if transient => Some(Duration::from_secs(5)),
            _ => None,
        };
        let entry = Entry {
            id: 0,
            owner: sender(&header),
            app: text(app_name, 80),
            desktop: Some(text(hints.text("desktop-entry"), 200)).filter(|id| !id.is_empty()),
            ring: bell::event(hints.text("category")),
            low: urgency == 0,
            // Hints of Denial, which droidloom gives to what comes from Android.
            alert: hints.answer("x-denial-alert"),
            clearable: hints.answer("x-denial-clearable").unwrap_or(true),
            silent: hints.flag("suppress-sound"),
            title: text(summary, 200),
            body: lines(body),
            urgent: urgency == 2,
            actions: actions
                .as_chunks::<2>()
                .0
                .iter()
                .take(16)
                .filter(|a| a[0].len() <= 256)
                .map(|a| (a[0].clone(), text(&a[1], 80)))
                .collect(),
            resident: hints.flag("resident"),
            transient,
            expires: ttl.map(|t| arrived + t),
            arrived,
            seen: false,
            since: Revision::default(),
            time: Local::now(),
            icon: if icon.starts_with('/') {
                String::new()
            } else {
                icon
            },
            file: file.clone(),
            picture: hints.picture,
        };
        let id = self.0.lock().unwrap().put(entry, replaces_id);
        self.1.ping();
        if let Some(file) = file {
            let (inbox, ping) = (self.0.clone(), self.1.clone());
            tokio::spawn(async move {
                if let Some(picture) = picture::load(file.clone()).await {
                    inbox.lock().unwrap().illustrate(id, &file, picture);
                    ping.ping();
                }
            });
        }
        id
    }
    /// Whoever knows the number: a script closes what an earlier call of it
    /// has shown, from another connection.
    fn close_notification(&self, id: u32) {
        let mut inbox = self.0.lock().unwrap();
        if inbox.entries.iter().any(|e| e.id == id) {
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
    async fn activation_token(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        activation_token: &str,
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
    settings: Settings,
    deadline: Option<Instant>,
    bell: Bell,
    /// The question whether something covers the dark display.
    near: Option<Receiver<bool>>,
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
            gone: Default::default(),
            banner: None,
            news: vec![],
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
                        Signal::Token(id, token) => {
                            conn.emit_signal(
                                None::<&str>,
                                PATH,
                                BUS,
                                "ActivationToken",
                                &(id, token),
                            )
                            .await
                        }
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
        Ok(Self {
            inbox,
            settings: Settings::load(),
            deadline: None,
            bell: if enable {
                Bell::new(services)
            } else {
                Bell::default()
            },
            near: None,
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
        mut token: impl FnMut() -> String,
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
                Request::Toggle(setting) => {
                    let value = self.settings.toggle(setting);
                    services.save(crate::services::preferences::Edit::Notices(setting, value));
                    inbox.dirty = true;
                }
                Request::At(revision, action) => match inbox.act(revision, action, &mut token) {
                    Effect::Ignore => continue,
                    Effect::Open => input.shade.open(now),
                    Effect::Close => input.shade.close(now),
                    Effect::Application(id, entry) => match ui.apps.resolve(&entry) {
                        Some(app) => {
                            inbox.finish(id);
                            input.shade.close(now);
                            ui.open(app);
                        }
                        None => input.shade.open(now),
                    },
                    Effect::Stay => {}
                },
            }
            input.requests.request(crate::scheduler::Reason::Shell);
        }
        let quiet = self.settings.quiet;
        let mut wake = false;
        for id in std::mem::take(&mut inbox.news) {
            if let Some(entry) = inbox.entries.iter().find(|e| e.id == id)
                && (entry.urgent || !quiet)
            {
                self.bell.ring(entry.ring(), entry.urgent, now);
                wake = true;
            }
        }
        let wake = wake && self.settings.wake;
        light_up(&mut self.near, input, services, wake);
        let muted = quiet
            && !inbox
                .entries
                .iter()
                .any(|e| e.urgent && inbox.banner.is_some_and(|(id, _)| id == e.id));
        if (input.covered() || input.lock.held() || muted || input.shade.position > 0.)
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
        let shown = |sys: &SystemUi| Settings {
            quiet: sys.get_quiet(),
            wake: sys.get_wake_notices(),
            names: sys.get_cover_names(),
        };
        let changed = shown(&sys) != self.settings;
        sys.set_quiet(self.settings.quiet);
        sys.set_wake_notices(self.settings.wake);
        sys.set_cover_names(self.settings.names);
        let banner = inbox
            .entries
            .iter()
            .find(|e| inbox.banner.is_some_and(|(id, _)| id == e.id));
        input.notices = Model {
            revision: inbox.revision,
            banner: banner.map(|e| (NoticeId(e.id), e.since)),
        };
        ui.show_banner(banner.map(Entry::row).as_ref());
        ui.show_applications(&rows, self.settings.names);
        input.list.set(rows);
        if changed {
            ui.invalidate_settings();
        }
        input.requests.request(crate::scheduler::Reason::Shell);
    }
}

/// Lights the cover of a dark display, unless the phone is in a pocket or lies
/// on its face. `near` is the question for that, and the sensor runs only for it.
fn light_up(
    near: &mut Option<Receiver<bool>>,
    input: &mut ShellState,
    services: &crate::services::Services,
    wanted: bool,
) {
    if let Some(reply) = near {
        let covered = match reply.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(covered) => covered,
            Err(TryRecvError::Disconnected) => false,
        };
        *near = None;
        tracing::debug!(covered, "a notification on a dark display");
        input.light_up |= !covered;
    } else if wanted && input.dark() && !input.lock.held() {
        *near = Some(services.request(crate::sensor::near));
    } else if wanted {
        input.prolong_cover();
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
                gone: Default::default(),
                banner: None,
                news: vec![],
                dirty: false,
                out,
            },
            rx,
        )
    }
    fn stranger() -> Entry {
        Entry {
            app: "Other".into(),
            ..entry("c")
        }
    }
    fn entry(owner: &str) -> Entry {
        Entry {
            id: 0,
            owner: owner.into(),
            app: "Test".into(),
            desktop: None,
            ring: "message-new-instant",
            low: false,
            alert: None,
            clearable: true,
            silent: false,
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
            arrived: Instant::now(),
            seen: false,
            since: Revision::default(),
            time: Local::now(),
            icon: String::new(),
            file: None,
            picture: None,
        }
    }
    fn token() -> String {
        "token".into()
    }

    #[test]
    fn the_token_goes_before_the_action() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0);
        let open = Action::Invoke(NoticeId(id), "default".into());
        assert_eq!(i.act(i.revision, open, token), Effect::Close);
        assert!(matches!(rx.try_recv().unwrap(), Signal::Token(n, t) if n == id && t == "token"));
        assert!(matches!(rx.try_recv().unwrap(), Signal::Action(n, _) if n == id));
        assert!(matches!(rx.try_recv().unwrap(), Signal::Closed(n, 2) if n == id));
    }
    #[test]
    fn without_an_action_a_tap_goes_to_the_application() {
        let (mut i, mut rx) = inbox();
        let mut note = entry("a");
        note.actions.remove(0);
        let id = i.put(note, 0);
        let open = || Action::Invoke(NoticeId(id), "default".into());
        assert_eq!(i.act(i.revision, open(), token), Effect::Open);
        i.entries[0].desktop = Some("org.example.Mail".into());
        assert_eq!(
            i.act(i.revision, open(), token),
            Effect::Application(id, "org.example.Mail".into())
        );
        assert!(rx.try_recv().is_err());
        i.finish(id);
        assert!(matches!(rx.try_recv().unwrap(), Signal::Closed(n, 2) if n == id));
    }
    #[test]
    fn what_the_user_may_not_clear_stays_until_the_sender_closes_it() {
        let (mut i, mut rx) = inbox();
        let call = Entry {
            clearable: false,
            ..entry("a")
        };
        let id = i.put(call, 0);
        i.act(i.revision, Action::Dismiss(NoticeId(id)), token);
        assert!(i.banner.is_none() && i.entries[0].seen);
        i.put(entry("a"), 0);
        let answer = Action::Invoke(NoticeId(id), "reply".into());
        assert_eq!(i.act(i.revision, answer, token), Effect::Close);
        i.act(i.revision, Action::Clear, token);
        assert_eq!(i.entries.iter().map(|e| e.id).collect::<Vec<_>>(), [id]);
        while let Ok(signal) = rx.try_recv() {
            assert!(!matches!(signal, Signal::Closed(n, _) if n == id));
        }
        i.remove(id, 3);
        assert!(i.entries.is_empty());
    }
    /// Android has its own rules for what may disturb.
    #[test]
    fn the_sender_can_decide_whether_it_asks_for_attention() {
        let (mut i, _rx) = inbox();
        let with = |alert: bool, low: bool| Entry {
            alert: Some(alert),
            low,
            ..entry("a")
        };
        let id = i.put(with(false, false), 0);
        assert!(i.banner.is_none() && i.news.is_empty());
        i.put(entry("a"), 0);
        i.put(with(false, false), id);
        assert_eq!(i.entries[1].id, id);
        // At once, with the same words, and although it is not important.
        i.put(with(true, true), id);
        assert_eq!(i.banner.map(|(b, _)| b), Some(id));
        assert_eq!((i.entries[0].id, i.news.last()), (id, Some(&id)));
    }
    #[test]
    fn replace_then_invoke() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0);
        assert_eq!(i.put(entry("a"), id), id);
        assert_eq!(i.put(entry("b"), id), id);
        assert_ne!(i.put(stranger(), id), id);
        assert_eq!(i.entries.len(), 2);
        i.act(
            i.revision,
            Action::Invoke(NoticeId(id), "reply".into()),
            token,
        );
        assert!(matches!(rx.try_recv().unwrap(), Signal::Token(..)));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Action(n,key) if n==id && key=="reply"));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,2) if n==id));
        assert!(i.banner.is_some_and(|(b, _)| b != id));
    }
    /// A download replaces its notification several times a second.
    #[test]
    fn a_banner_put_away_does_not_come_back_with_the_next_version() {
        let start = Instant::now();
        let at = |ms: u64, body: &str| Entry {
            arrived: start + Duration::from_millis(ms),
            body: body.into(),
            ..entry("a")
        };
        for away in [Action::Hide, Action::Dismiss] {
            let (mut i, _rx) = inbox();
            let id = i.put(at(0, "1 %"), 0);
            i.act(i.revision, away(NoticeId(id)), token);
            assert!(i.banner.is_none());
            for (ms, body) in [(200, "2 %"), (400, "3 %"), (90_000, "Done")] {
                assert_eq!(i.put(at(ms, body), id), id);
                assert_eq!((i.entries.len(), i.banner), (1, None), "{body}");
            }
            let failed = Entry {
                urgent: true,
                ..at(90_200, "Failed")
            };
            assert_eq!(i.put(failed, id), id);
            assert_eq!(i.banner.map(|(b, _)| b), Some(id));
            // A stranger cannot take the number over.
            assert_ne!(i.put(stranger(), id), id);
        }
    }
    /// An answer to one message says nothing about the next one. Progress that
    /// goes on must not fill the list either.
    #[test]
    fn what_was_answered_keeps_its_number_and_is_news_again_after_a_pause() {
        let start = Instant::now();
        let at = |ms: u64, body: &str| Entry {
            arrived: start + Duration::from_millis(ms),
            body: body.into(),
            ..entry("a")
        };
        for (ms, news) in [(200, false), (60_000, true)] {
            let (mut i, _rx) = inbox();
            let id = i.put(at(0, "One"), 0);
            i.act(
                i.revision,
                Action::Invoke(NoticeId(id), "default".into()),
                token,
            );
            assert!(i.entries.is_empty());
            assert_eq!(i.put(at(ms, "Two"), id), id);
            assert_eq!((i.entries.len(), i.banner.is_some()), (1, news), "{ms}");
        }
    }
    #[test]
    fn progress_does_not_hold_the_banner_and_a_later_message_shows_it_again() {
        let (mut i, _rx) = inbox();
        let start = Instant::now();
        let at = |ms: u64, body: &str| Entry {
            arrived: start + Duration::from_millis(ms),
            body: body.into(),
            ..entry("a")
        };
        let id = i.put(at(0, "1 %"), 0);
        for step in 1..30 {
            i.put(at(step * 200, &format!("{step} %")), id);
            assert_eq!(
                i.banner,
                Some((id, start + Duration::from_secs(5))),
                "{step}"
            );
        }
        i.expire(start + Duration::from_secs(5));
        i.put(at(6_000, "30 %"), id);
        assert_eq!(i.banner, None);
        i.put(at(60_000, "30 %"), id);
        assert_eq!(i.banner, None, "the same words are no news");
        i.put(at(120_000, "Are you there?"), id);
        assert_eq!(i.banner.map(|(b, _)| b), Some(id));
    }
    #[test]
    fn only_what_asks_for_attention_is_news() {
        let (mut i, _rx) = inbox();
        let low = Entry {
            low: true,
            ..entry("a")
        };
        i.put(low, 0);
        assert!(i.news.is_empty() && i.banner.is_none());
        let id = i.put(entry("a"), 0);
        i.put(entry("a"), id);
        assert_eq!(i.news, [id]);
        let ring = i.entries[0].ring();
        assert_eq!((ring.app.as_str(), ring.silent), ("Test", false));
        let mail = Entry {
            desktop: Some("org.example.Mail".into()),
            silent: true,
            ..entry("a")
        };
        i.put(mail, 0);
        let ring = i.entries[0].ring();
        assert_eq!((ring.app.as_str(), ring.silent), ("org.example.Mail", true));
    }
    /// Progress changes the words many times during a tap.
    #[test]
    fn a_tap_holds_while_the_words_change_and_clear_leaves_what_came_later() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0);
        let displayed = i.revision;
        for step in 0..5 {
            let next = Entry {
                body: format!("{step} %"),
                ..entry("a")
            };
            i.put(next, id);
        }
        let later = i.put(entry("a"), 0);
        i.act(
            displayed,
            Action::Invoke(NoticeId(id), "reply".into()),
            token,
        );
        assert!(matches!(rx.try_recv().unwrap(), Signal::Token(..)));
        assert!(
            matches!(rx.try_recv().unwrap(), Signal::Action(n, key) if n == id && key == "reply")
        );
        let kept = i.put(entry("a"), 0);
        i.act(displayed.next(), Action::Clear, token);
        assert_eq!(
            i.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            [kept, later]
        );
        i.act(i.revision, Action::Clear, token);
        assert!(i.entries.is_empty());
    }
    /// Two downloads must not change places all the time.
    #[test]
    fn progress_keeps_its_place_and_its_time_and_news_go_to_the_top() {
        let (mut i, _rx) = inbox();
        let start = Instant::now();
        let at = |ms: u64, body: &str| Entry {
            arrived: start + Duration::from_millis(ms),
            body: body.into(),
            ..entry("a")
        };
        let first = i.put(at(0, "1 %"), 0);
        let second = i.put(at(10, "1 %"), 0);
        let time = i.entries[1].time;
        i.put(at(200, "2 %"), first);
        let order = |i: &Inbox| i.entries.iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(order(&i), [second, first]);
        assert_eq!(i.entries[1].time, time);
        i.put(at(60_000, "Done"), first);
        assert_eq!(order(&i), [first, second]);
        let row = i.entries[0].row();
        assert_eq!((row.group.as_str(), row.actions.len()), ("Test", 1));
    }
    #[test]
    fn a_picture_that_was_read_too_late_is_dropped() {
        let (mut i, _rx) = inbox();
        let with = |file: &str| Entry {
            file: Some(file.into()),
            ..entry("a")
        };
        let id = i.put(with("/a.png"), 0);
        i.put(with("/b.png"), id);
        i.illustrate(id, "/a.png", Pixels::new(1, 1));
        assert!(i.entries[0].picture.is_none());
        i.illustrate(id, "/b.png", Pixels::new(2, 1));
        // The same file again: it need not vanish until it is read once more.
        i.put(with("/b.png"), id);
        assert_eq!(i.entries[0].picture.as_ref().unwrap().width(), 2);
    }
    #[test]
    fn the_body_keeps_its_paragraphs() {
        assert_eq!(lines(" One\ttwo\r\n\nthree\n"), "One two\n\nthree");
        assert_eq!(lines(&"a".repeat(9000)).len(), 4000);
    }
    #[test]
    fn expiry_and_resident_action() {
        let (mut i, mut rx) = inbox();
        let mut item = entry("a");
        item.resident = true;
        item.expires = Some(Instant::now());
        let id = i.put(item, 0);
        i.act(
            i.revision,
            Action::Invoke(NoticeId(id), "default".into()),
            token,
        );
        assert!(matches!(rx.try_recv().unwrap(), Signal::Token(..)));
        assert!(matches!(rx.try_recv().unwrap(),Signal::Action(n,key) if n==id && key=="default"));
        assert_eq!(i.entries.len(), 1);
        i.expire(Instant::now());
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,1) if n==id));
        assert!(i.entries.is_empty());
    }
    #[test]
    fn a_refused_notification_is_over_at_once() {
        let (mut i, mut rx) = inbox();
        let first = i.put(entry("a"), 0);
        let id = i.refuse();
        assert_ne!(id, first);
        assert_eq!(i.entries.len(), 1);
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,4) if n==id));
    }
    #[test]
    fn bounded_and_clearable() {
        let (mut i, _) = inbox();
        for _ in 0..LIMIT + 3 {
            i.put(entry("a"), 0);
        }
        assert_eq!(i.entries.len(), LIMIT);
        i.act(i.revision, Action::Clear, token);
        assert!(i.entries.is_empty() && i.banner.is_none());
    }

    #[test]
    fn no_action_on_a_replaced_or_expired_row_before_the_ui_refreshes() {
        let (mut i, mut rx) = inbox();
        let id = i.put(entry("a"), 0);
        let displayed = i.revision;
        let mut next = entry("a");
        next.actions = vec![("delete".into(), "Delete".into())];
        assert_eq!(i.put(next, id), id);
        for action in [
            Action::Dismiss(NoticeId(id)),
            Action::Invoke(NoticeId(id), "delete".into()),
        ] {
            assert_eq!(i.act(displayed, action, token), Effect::Ignore);
        }
        i.act(displayed, Action::Clear, token);
        assert_eq!(i.entries.len(), 1);
        assert!(rx.try_recv().is_err());
        let displayed = i.revision;
        assert_eq!(
            i.act(
                displayed,
                Action::Invoke(NoticeId(id), "reply".into()),
                token
            ),
            Effect::Ignore
        );
        assert!(rx.try_recv().is_err());
        i.entries[0].expires = Some(Instant::now());
        i.expire(Instant::now());
        assert_eq!(
            i.act(
                displayed,
                Action::Invoke(NoticeId(id), "delete".into()),
                token
            ),
            Effect::Ignore
        );
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,1) if n==id));
        assert!(rx.try_recv().is_err());
    }
}
