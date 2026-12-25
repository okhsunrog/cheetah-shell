//! A phone with two systems, for their page in Settings. A service of the
//! host does the switch and the restart. The shell knows its name and waits
//! for what comes of it.
use crate::shell_ui::{OtherStep, Preferences, ShellUi};
use anyhow::{Result, ensure};
use slint::ComponentHandle;
use std::{
    sync::mpsc::{Receiver, TryRecvError},
    time::Duration,
};
use zbus::{Connection, Proxy, proxy::CacheProperties, zvariant::OwnedObjectPath};

const SYSTEMD: &str = "org.freedesktop.systemd1";

/// `CHEETAH_OTHER_SYSTEM` is "UNIT NAME": the service and what to call the
/// system that it starts.
fn parse(setting: &str) -> Option<(String, String)> {
    let (unit, name) = setting.split_once(' ')?;
    (unit.ends_with(".service") && !name.trim().is_empty())
        .then(|| (unit.into(), name.trim().into()))
}

async fn run(bus: &Connection, unit: &str) -> Result<()> {
    let proxy = async |path: OwnedObjectPath, interface: &'static str| {
        zbus::proxy::Builder::<Proxy>::new(bus)
            .destination(SYSTEMD)?
            .path(path)?
            .interface(interface)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
    };
    let manager = "/org/freedesktop/systemd1".try_into()?;
    let manager = proxy(manager, "org.freedesktop.systemd1.Manager").await?;
    let path: OwnedObjectPath = manager.call("LoadUnit", &(unit,)).await?;
    // Not interactive: there is nobody to ask on this display.
    let _: OwnedObjectPath = manager.call("StartUnit", &(unit, "replace")).await?;
    let state = proxy(path.clone(), "org.freedesktop.systemd1.Unit").await?;
    let service = proxy(path, "org.freedesktop.systemd1.Service").await?;
    // It ends with the restart already on its way.
    let end = async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let state: String = state.get_property("ActiveState").await?;
            if state != "activating" {
                return zbus::Result::Ok(());
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), end).await??;
    let result: String = service.get_property("Result").await?;
    ensure!(result == "success", "{unit} ended with {result}");
    Ok(())
}

pub struct Controller {
    unit: Option<(String, String)>,
    named: bool,
    wanted: bool,
    reply: Option<Receiver<Result<()>>>,
}

impl Default for Controller {
    fn default() -> Self {
        let setting = std::env::var("CHEETAH_OTHER_SYSTEM");
        Self {
            unit: setting.ok().and_then(|s| parse(&s)),
            named: false,
            wanted: false,
            reply: None,
        }
    }
}

impl Controller {
    pub fn restart(&mut self) {
        self.wanted = true;
    }

    /// Whether the page has to be painted again.
    pub fn update(&mut self, services: &crate::services::Services, ui: &ShellUi) -> bool {
        let Some((unit, name)) = &self.unit else {
            return false;
        };
        let prefs = ui.bar.global::<Preferences>();
        let mut dirty = false;
        if !std::mem::replace(&mut self.named, true) {
            prefs.set_other_system(name.into());
            dirty = true;
        }
        let step = match self.reply.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => None,
            // The restart comes now. The page stays as it is.
            Some(Ok(Ok(()))) => {
                self.reply = None;
                None
            }
            Some(Ok(Err(e))) => {
                tracing::warn!(%e, "the other system");
                Some(OtherStep::Failed)
            }
            Some(Err(TryRecvError::Disconnected)) => Some(OtherStep::Failed),
        };
        if let Some(step) = step {
            self.reply = None;
            prefs.set_other_step(step);
            dirty = true;
        }
        if std::mem::take(&mut self.wanted) && prefs.get_other_step() != OtherStep::Restarting {
            let unit = unit.clone();
            self.reply = Some(
                services.request(move |bus| async move { run(&bus.get().await?, &unit).await }),
            );
            prefs.set_other_step(OtherStep::Restarting);
            dirty = true;
        }
        dirty
    }
}

#[test]
fn a_setting_names_the_service_and_the_system() {
    let parsed = parse("cheetah-other-system.service Android 17");
    assert_eq!(
        parsed,
        Some(("cheetah-other-system.service".into(), "Android 17".into()))
    );
    for bad in ["", "x.service", "x.service ", "sh Android"] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}
