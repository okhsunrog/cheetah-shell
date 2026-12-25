//! The warnings at 20 and 5 percent. They go over the bus like the
//! notifications of any other program, so they look and behave like them.
use crate::shell_ui::{PowerUi, ShellUi};
use slint::ComponentHandle as _;
use std::collections::HashMap;
use tokio::sync::mpsc;
use zbus::{Connection, zvariant::Value};

const LEVELS: [i32; 2] = [5, 20];

#[derive(Debug, PartialEq)]
enum Step {
    Warn(i32),
    TakeBack,
}

/// Each level is told once until a charger was connected.
#[derive(Default)]
struct Levels(Option<i32>);

impl Levels {
    /// `percent` is negative when nothing is known of a battery.
    fn step(&mut self, percent: i32, plugged: bool) -> Option<Step> {
        if plugged {
            return self.0.take().map(|_| Step::TakeBack);
        }
        let level = LEVELS
            .into_iter()
            .find(|&l| (0..=l).contains(&percent))
            .filter(|&l| self.0.is_none_or(|told| l < told))?;
        self.0 = Some(level);
        Some(Step::Warn(level))
    }
}

struct Warning {
    app: String,
    title: String,
    body: String,
    urgency: u8,
}

/// The server only lets a sender replace and close its own notifications, so
/// the connection stays.
#[derive(Default)]
struct Sender {
    bus: Option<Connection>,
    shown: u32,
}

impl Sender {
    async fn send(&mut self, warning: Option<Warning>) -> zbus::Result<()> {
        const BUS: &str = "org.freedesktop.Notifications";
        const PATH: &str = "/org/freedesktop/Notifications";
        let bus = match &self.bus {
            Some(bus) if !bus.is_closed() => bus,
            _ => {
                self.shown = 0;
                self.bus.insert(Connection::session().await?)
            }
        };
        let Some(Warning {
            app,
            title,
            body,
            urgency,
        }) = warning
        else {
            let id = std::mem::take(&mut self.shown);
            if id != 0 {
                bus.call_method(Some(BUS), PATH, Some(BUS), "CloseNotification", &(id,))
                    .await?;
            }
            return Ok(());
        };
        let hints = HashMap::from([("urgency", Value::U8(urgency))]);
        let (icon, actions, expire) = ("battery-caution", Vec::<&str>::new(), 0i32);
        let call = (app, self.shown, icon, title, body, actions, hints, expire);
        self.shown = bus
            .call_method(Some(BUS), PATH, Some(BUS), "Notify", &call)
            .await?
            .body()
            .deserialize()?;
        Ok(())
    }
}

pub struct LowBattery {
    levels: Levels,
    out: Option<mpsc::UnboundedSender<Option<Warning>>>,
}

impl LowBattery {
    /// Without `enable` the warnings of a nested shell would go to its host.
    pub fn new(services: &crate::services::Services, enable: bool) -> Self {
        let out = enable.then(|| {
            let (out, mut warnings) = mpsc::unbounded_channel();
            services.spawn(async move {
                let mut sender = Sender::default();
                while let Some(warning) = warnings.recv().await {
                    if let Err(e) = sender.send(warning).await {
                        tracing::warn!(%e, "battery warning");
                    }
                }
            });
            out
        });
        Self {
            levels: Levels::default(),
            out,
        }
    }

    pub fn update(&mut self, ui: &ShellUi) {
        let Some(out) = &self.out else { return };
        let status = ui.status();
        let warning = match self.levels.step(status.battery, status.plugged) {
            None => return,
            Some(Step::TakeBack) => None,
            Some(Step::Warn(level)) => {
                let words = ui.bar.global::<PowerUi>();
                Some(Warning {
                    app: words.invoke_battery().into(),
                    title: words.invoke_low_title(level).into(),
                    body: words.invoke_low_body(level).into(),
                    urgency: if level == LEVELS[0] { 2 } else { 1 },
                })
            }
        };
        let _ = out.send(warning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_level_is_told_once_until_a_charger_comes() {
        let mut levels = Levels::default();
        for percent in [100, 21, -1] {
            assert_eq!(levels.step(percent, false), None);
        }
        assert_eq!(levels.step(20, false), Some(Step::Warn(20)));
        for percent in [20, 19, 21, 20, 6] {
            assert_eq!(levels.step(percent, false), None);
        }
        assert_eq!(levels.step(5, false), Some(Step::Warn(5)));
        assert_eq!(levels.step(4, false), None);
        assert_eq!(levels.step(4, true), Some(Step::TakeBack));
        assert_eq!(levels.step(12, true), None);
        assert_eq!(levels.step(12, false), Some(Step::Warn(20)));
    }

    struct Server(mpsc::UnboundedSender<(u32, String, u8)>);
    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Server {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            _app: &str,
            replaces: u32,
            _icon: &str,
            title: &str,
            _body: &str,
            _actions: Vec<String>,
            hints: HashMap<String, zbus::zvariant::OwnedValue>,
            _expire: i32,
        ) -> u32 {
            let urgency = u8::try_from(&hints["urgency"]).unwrap();
            self.0.send((replaces, title.to_owned(), urgency)).unwrap();
            7
        }
        fn close_notification(&self, id: u32) {
            self.0.send((id, "closed".to_owned(), 0)).unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires an isolated session bus"]
    async fn private_server_gets_one_notification_that_changes_and_goes() -> anyhow::Result<()> {
        anyhow::ensure!(std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref() == Ok("1"));
        let (tx, mut seen) = mpsc::unbounded_channel();
        let _server = zbus::connection::Builder::session()?
            .name("org.freedesktop.Notifications")?
            .serve_at("/org/freedesktop/Notifications", Server(tx))?
            .build()
            .await?;
        let warning = |title: &str, urgency| {
            Some(Warning {
                app: "Battery".into(),
                title: title.into(),
                body: String::new(),
                urgency,
            })
        };
        let mut sender = Sender::default();
        for step in [warning("low", 1), warning("empty", 2), None, None] {
            sender.send(step).await?;
        }
        for expected in [(0, "low", 1), (7, "empty", 2), (7, "closed", 0)] {
            let (id, title, urgency) = seen.recv().await.unwrap();
            assert_eq!((id, title.as_str(), urgency), expected);
        }
        assert!(seen.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn a_start_at_three_percent_tells_the_worse_level_only() {
        let mut levels = Levels::default();
        assert_eq!(levels.step(3, false), Some(Step::Warn(5)));
        assert_eq!(levels.step(3, false), None);
    }
}
