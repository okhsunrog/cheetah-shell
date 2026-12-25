//! droidloom's Android for Settings: does it run, and does it start with the
//! session. It is a service of the user's systemd, so ask that. Nothing here
//! runs while nobody looks at the page.
use crate::shell_ui::{AndroidState, Preferences, Section, ShellUi};
use anyhow::Result;
use slint::ComponentHandle;
use std::{
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use zbus::zvariant::OwnedObjectPath;

const UNIT: &str = "droidloom.service";

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1",
    gen_blocking = false
)]
trait Manager {
    fn load_unit(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn enable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
        force: bool,
    ) -> zbus::Result<(bool, Vec<(String, String, String)>)>;
    fn disable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
    ) -> zbus::Result<Vec<(String, String, String)>>;
    fn reload(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Unit",
    default_service = "org.freedesktop.systemd1",
    gen_blocking = false
)]
trait Unit {
    #[zbus(property)]
    fn load_state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn active_state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn unit_file_state(&self) -> zbus::Result<String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Look,
    Run(bool),
    AtStart(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    state: AndroidState,
    at_start: bool,
}

fn state(load: &str, active: &str) -> AndroidState {
    match (load, active) {
        ("loaded", "active" | "reloading") => AndroidState::Running,
        ("loaded", "activating") => AndroidState::Starting,
        ("loaded", "deactivating") => AndroidState::Stopping,
        ("loaded", "failed") => AndroidState::Failed,
        ("loaded", _) => AndroidState::Stopped,
        _ => AndroidState::Missing,
    }
}

async fn ask(request: Request) -> Result<Seen> {
    let bus = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(5))
        .build()
        .await?;
    let manager = ManagerProxy::new(&bus).await?;
    match request {
        Request::Look => {}
        // It takes Android half a minute. The page follows the state.
        Request::Run(true) => drop(manager.start_unit(UNIT, "replace").await?),
        Request::Run(false) => drop(manager.stop_unit(UNIT, "replace").await?),
        Request::AtStart(on) => {
            if on {
                manager.enable_unit_files(&[UNIT], false, false).await?;
            } else {
                manager.disable_unit_files(&[UNIT], false).await?;
            }
            manager.reload().await?;
        }
    }
    let unit = UnitProxy::builder(&bus)
        .path(manager.load_unit(UNIT).await?)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    Ok(Seen {
        state: state(&unit.load_state().await?, &unit.active_state().await?),
        at_start: unit.unit_file_state().await? == "enabled",
    })
}

#[derive(Default)]
pub struct Controller {
    reply: Option<Receiver<Result<Seen>>>,
    /// The last wish that waits for an answer on its way.
    next: Option<Request>,
    again: Option<Instant>,
}

impl Controller {
    pub fn push(&mut self, request: Request) {
        self.next = Some(request);
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.again
            .filter(|_| self.reply.is_none())
            .map(|t| t.saturating_duration_since(now))
    }

    /// Whether the page has to be painted again.
    pub fn update(
        &mut self,
        services: &crate::services::Services,
        ui: &ShellUi,
        visible: bool,
    ) -> bool {
        let prefs = ui.bar.global::<Preferences>();
        let looking = visible && matches!(prefs.get_section(), Section::Main | Section::Android);
        let now = Instant::now();
        let mut dirty = false;
        match self.reply.as_ref().map(Receiver::try_recv) {
            Some(Ok(Ok(seen))) => {
                self.reply = None;
                dirty = prefs.get_android() != seen.state
                    || prefs.get_android_at_start() != seen.at_start;
                prefs.set_android(seen.state);
                prefs.set_android_at_start(seen.at_start);
            }
            Some(Ok(Err(e))) => {
                self.reply = None;
                tracing::warn!(%e, "Android's service");
            }
            Some(Err(TryRecvError::Disconnected)) => self.reply = None,
            None | Some(Err(TryRecvError::Empty)) => {}
        }
        if !looking {
            self.again = None;
        }
        let due = looking && self.again.is_none_or(|t| t <= now);
        if self.reply.is_none() && (self.next.is_some() || due) {
            let request = self.next.take().unwrap_or(Request::Look);
            self.reply = Some(services.request(move |_| ask(request)));
            self.again = looking.then_some(now + Duration::from_secs(2));
        }
        dirty
    }
}

#[test]
fn the_states_of_systemd_in_the_words_of_the_page() {
    assert_eq!(state("not-found", "inactive"), AndroidState::Missing);
    assert_eq!(state("loaded", "inactive"), AndroidState::Stopped);
    assert_eq!(state("loaded", "activating"), AndroidState::Starting);
    assert_eq!(state("loaded", "active"), AndroidState::Running);
    assert_eq!(state("loaded", "failed"), AndroidState::Failed);
}
