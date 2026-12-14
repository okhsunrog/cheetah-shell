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
            .map(|(_, label)| label.as_str());
        Notice {
            id: self.id as i32,
            app: self.app.as_str().into(),
            title: self.title.as_str().into(),
            body: self.body.as_str().into(),
            urgent: self.urgent,
            primary: labels.next().unwrap_or_default().into(),
            secondary: labels.next().unwrap_or_default().into(),
        }
    }
}
enum Signal {
    Closed(u32, u32),
    Action(u32, String),
}
struct Inbox {
    next: u32,
    entries: Vec<Entry>,
    banner: Option<(u32, Instant)>,
    dirty: bool,
    out: mpsc::UnboundedSender<Signal>,
}
impl Inbox {
    fn remove(&mut self, id: u32, reason: u32) {
        if let Some(i) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(i);
            if self.banner.is_some_and(|(b, _)| b == id) {
                self.banner = None;
            }
            self.dirty = true;
            let _ = self.out.send(Signal::Closed(id, reason));
        }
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
    fn act(&mut self, id: u32, index: i32) -> bool {
        if index == -1 {
            if id == 0 {
                while let Some(e) = self.entries.last() {
                    self.remove(e.id, 2);
                }
            } else {
                self.remove(id, 2);
            }
            return false;
        }
        if self.banner.is_some_and(|(b, _)| b == id) {
            self.banner = None;
            self.dirty = true;
        }
        let Some(e) = self.entries.iter().find(|e| e.id == id) else {
            return false;
        };
        if index < 0 {
            return index == -2;
        }
        let action = if index == 0 {
            e.actions.iter().find(|(k, _)| k == "default")
        } else {
            e.actions
                .iter()
                .filter(|(k, _)| k != "default")
                .nth(index as usize - 1)
        };
        if let Some((key, _)) = action {
            let _ = self.out.send(Signal::Action(id, key.clone()));
            if !e.resident {
                self.remove(id, 2);
            }
            return false;
        }
        true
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
        let quiet = crate::shell_ui::config_file("quiet")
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
    pub fn update(&mut self, input: &mut ShellState, ui: &mut ShellUi) {
        let mut inbox = self.inbox.lock().unwrap();
        let now = Instant::now();
        inbox.expire(now);
        for (id, index) in input.notice_actions.drain(..) {
            if input.covered || input.locked {
                continue;
            }
            if id == 0 && index == 1 {
                self.quiet = !self.quiet;
                if let Err(e) =
                    crate::settings::save_option("quiet", if self.quiet { "1" } else { "0" })
                {
                    tracing::warn!(%e,"save quiet setting");
                }
                inbox.dirty = true;
            } else if inbox.act(id as u32, index) {
                input.shade.open(now);
            } else if index >= 0 {
                input.shade.close(now);
            }
            input.requests.request(crate::scheduler::Reason::Shell);
        }
        if (input.covered || input.locked || self.quiet || input.shade.position > 0.)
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
        input.banner = banner.id;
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
        i.act(id, 1);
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
        i.act(id, 0);
        assert!(matches!(rx.try_recv().unwrap(),Signal::Action(n,key) if n==id && key=="default"));
        assert_eq!(i.entries.len(), 1);
        i.expire(Instant::now());
        assert!(matches!(rx.try_recv().unwrap(),Signal::Closed(n,1) if n==id));
        assert!(i.entries.is_empty());
    }
    #[test]
    fn bounded_and_clearable() {
        let (mut i, _) = inbox();
        for _ in 0..LIMIT + 3 {
            i.put(entry("a"), 0, true);
        }
        assert_eq!(i.entries.len(), LIMIT);
        i.act(0, -1);
        assert!(i.entries.is_empty() && i.banner.is_none());
    }
}
