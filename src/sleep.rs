use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

pub const CHARGER: &str = "/sys/class/power_supply/max77759-charger";
const PANEL: &str = "/sys/bus/platform/devices/1c240000.display-controller/panel_asleep";

fn value(path: &str, expected: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|s| s.trim() == expected)
}

fn wireless_idle(state: &str, present: &str) -> bool {
    matches!(state.trim(), "off" | "waiting") && present.trim() == "0"
}

fn available() -> bool {
    !Path::new("/sys/class/typec/port0-partner").exists()
        && value("/sys/class/power_supply/max77759-charger/online", "0")
        && value("/sys/class/power_supply/pca9468-charger/online", "0")
        && wireless_idle(
            &fs::read_to_string("/sys/class/power_supply/max77759-charger/device/wcin_state")
                .unwrap_or_default(),
            &fs::read_to_string("/sys/class/power_supply/p9412-wireless/present")
                .unwrap_or_default(),
        )
}

/// Whether one of logind's locks, "shutdown:sleep:idle" for example, is about
/// a sleep that nobody asked for.
fn inhibited(blocked: &str) -> bool {
    blocked
        .split(':')
        .any(|what| matches!(what, "sleep" | "idle"))
}

async fn login(bus: &zbus::Connection) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::Proxy::new(
        bus,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
}

/// Sleep would end the work of whoever is logged in over the network.
async fn ensure_nobody_remote(
    bus: &zbus::Connection,
    manager: &zbus::Proxy<'_>,
) -> anyhow::Result<()> {
    use zbus::zvariant::OwnedObjectPath;
    type Session = (String, u32, String, String, OwnedObjectPath);
    let sessions: Vec<Session> = manager.call("ListSessions", &()).await?;
    for (id, .., path) in sessions {
        let service = "org.freedesktop.login1";
        let session =
            zbus::Proxy::new(bus, service, path, "org.freedesktop.login1.Session").await?;
        let remote: bool = session.get_property("Remote").await?;
        anyhow::ensure!(!remote, "session {id} comes over the network");
    }
    Ok(())
}

type Reply = std::sync::mpsc::Receiver<anyhow::Result<()>>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Operation {
    CheckPower,
    WaitForPanel,
    /// Before a sleep that nobody asked for: is the phone at rest?
    CheckRest,
    Suspend,
}

impl Operation {
    pub fn request(self, services: &crate::services::Services) -> Reply {
        services.request(move |bus| async move {
            match self {
                Self::CheckPower => {
                    anyhow::ensure!(
                        tokio::task::spawn_blocking(available).await?,
                        "external power or unknown power state"
                    );
                }
                Self::WaitForPanel => {
                    // A worker can check the asynchronous DRM transition. Only
                    // the main loop can advance from a successful reply to Suspend.
                    tokio::time::timeout(Duration::from_secs(3), async {
                        loop {
                            let (ready, safe) =
                                tokio::task::spawn_blocking(|| (value(PANEL, "1"), available()))
                                    .await?;
                            anyhow::ensure!(safe, "external power changed during blank");
                            if ready {
                                return Ok::<(), anyhow::Error>(());
                            }
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                    })
                    .await??;
                }
                Self::CheckRest => {
                    let bus = bus.get().await?;
                    let manager = login(&bus).await?;
                    let blocked: String = manager.get_property("BlockInhibited").await?;
                    anyhow::ensure!(!inhibited(&blocked), "inhibited: {blocked}");
                    ensure_nobody_remote(&bus, &manager).await?;
                    tokio::task::spawn_blocking(|| {
                        anyhow::ensure!(available(), "external power or unknown power state");
                        let sound = crate::pulse::Server::connect()?.busy()?;
                        anyhow::ensure!(!sound, "sound is played or recorded");
                        Ok(())
                    })
                    .await??;
                }
                Self::Suspend => {
                    let manager = login(&bus.get().await?).await?;
                    // Revalidate after the asynchronous connection setup. No
                    // automatic retry of this request, even on loss of the bus.
                    anyhow::ensure!(
                        tokio::task::spawn_blocking(|| value(PANEL, "1") && available()).await?,
                        "panel or power state changed"
                    );
                    manager
                        .call::<_, _, ()>("SuspendWithFlags", &(1u64,))
                        .await?;
                }
            }
            Ok(())
        })
    }
}

#[derive(Default)]
pub enum ManualSleep {
    #[default]
    Idle,
    Waiting(Operation, Reply),
    Failed(Instant),
}

impl ManualSleep {
    pub fn timeout(&self, now: Instant, requested: bool) -> Option<Duration> {
        if requested {
            return Some(Duration::ZERO);
        }
        match self {
            Self::Idle | Self::Waiting(..) => None,
            Self::Failed(until) => Some(until.saturating_duration_since(now)),
        }
    }

    pub fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// From the tap on the menu until the panel is dark.
    pub fn waiting(&self) -> bool {
        matches!(self, Self::Waiting(Operation::CheckPower, _))
    }

    /// Return true to toggle the panel. Only the power menu can arm a request.
    pub fn step(
        &mut self,
        now: Instant,
        request: bool,
        power: bool,
        dark: bool,
        send: impl FnOnce(Operation) -> Reply,
    ) -> bool {
        use Operation::*;
        use std::sync::mpsc::TryRecvError;
        if power {
            if !matches!(self, Self::Waiting(Suspend, _)) {
                *self = Self::Idle;
            }
            return true;
        }
        let Self::Waiting(stage, reply) = self else {
            if request && !dark {
                *self = Self::Waiting(CheckPower, send(CheckPower));
            } else if matches!(self, Self::Failed(until) if now >= *until) {
                *self = Self::Idle;
            }
            return false;
        };
        if matches!((*stage, dark), (CheckPower, true) | (WaitForPanel, false)) {
            *self = Self::Idle;
            return false;
        }
        match reply.try_recv() {
            Err(TryRecvError::Empty) => false,
            Ok(Ok(())) => {
                let toggle = *stage == CheckPower;
                *self = match stage {
                    CheckPower => Self::Waiting(WaitForPanel, send(WaitForPanel)),
                    WaitForPanel => Self::Waiting(Suspend, send(Suspend)),
                    CheckRest | Suspend => Self::Idle,
                };
                toggle
            }
            result => {
                tracing::warn!(?stage, ?result, "manual sleep failed");
                *self = Self::Failed(now + Duration::from_secs(3));
                dark
            }
        }
    }
}

/// Sleep after some time in the dark. Nobody waits for it, so it lights
/// nothing and shows no error: what stands in the way is asked again later.
#[derive(Default)]
pub struct IdleSleep {
    due: Option<Instant>,
    waiting: Option<(Operation, Reply)>,
}

impl IdleSleep {
    /// After a refusal, and after something else than the user woke the phone.
    const AGAIN: Duration = Duration::from_secs(60);

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.due
            .filter(|_| self.waiting.is_none())
            .map(|due| due.saturating_duration_since(now))
    }

    /// `delay` is there while the display is dark and sleep is wanted.
    pub fn step(
        &mut self,
        now: Instant,
        delay: Option<Duration>,
        send: impl FnOnce(Operation) -> Reply,
    ) {
        use std::sync::mpsc::TryRecvError;
        let Some(delay) = delay else {
            *self = Self::default();
            return;
        };
        let Some((stage, reply)) = &self.waiting else {
            if now >= *self.due.get_or_insert(now + delay) {
                self.waiting = Some((Operation::CheckRest, send(Operation::CheckRest)));
            }
            return;
        };
        match (stage, reply.try_recv()) {
            (_, Err(TryRecvError::Empty)) => {}
            (Operation::CheckRest, Ok(Ok(()))) => {
                self.waiting = Some((Operation::Suspend, send(Operation::Suspend)));
            }
            (stage, result) => {
                if !matches!(result, Ok(Ok(()))) {
                    tracing::info!(?stage, ?result, "the phone stays awake");
                }
                self.waiting = None;
                self.due = Some(now + Self::AGAIN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_locks_on_sleep_and_idle_keep_the_phone_awake() {
        for blocked in ["sleep", "shutdown:sleep", "handle-power-key:idle"] {
            assert!(inhibited(blocked), "{blocked}");
        }
        for blocked in ["", "shutdown", "handle-power-key:handle-lid-switch"] {
            assert!(!inhibited(blocked), "{blocked}");
        }
    }

    #[test]
    fn the_phone_sleeps_once_after_its_time_in_the_dark() {
        let start = Instant::now();
        let delay = Some(Duration::from_secs(300));
        let mut sleep = IdleSleep::default();
        sleep.step(start, delay, never);
        assert_eq!(sleep.timeout(start), delay);
        let mut asked = vec![];
        let mut send = |op| {
            asked.push(op);
            reply(Ok(()))
        };
        let due = start + Duration::from_secs(300);
        sleep.step(due, delay, &mut send);
        assert_eq!(sleep.timeout(due), None, "the answer wakes the loop");
        sleep.step(due, delay, &mut send);
        assert_eq!(asked, [Operation::CheckRest, Operation::Suspend]);
        // Awake again and still dark: something else than the user.
        sleep.step(due, delay, never);
        assert_eq!(sleep.timeout(due), Some(IdleSleep::AGAIN));
    }

    #[test]
    fn a_refusal_is_asked_again_and_light_forgets_everything() {
        let start = Instant::now();
        let delay = Some(Duration::from_secs(60));
        let mut sleep = IdleSleep::default();
        sleep.step(start, delay, never);
        let due = start + Duration::from_secs(60);
        sleep.step(due, delay, |_| reply(Err(anyhow::anyhow!("sound"))));
        sleep.step(due, delay, never);
        sleep.step(due + Duration::from_secs(59), delay, never);
        let (tx, rx) = std::sync::mpsc::channel();
        sleep.step(due + IdleSleep::AGAIN, delay, |_| rx);
        sleep.step(due + IdleSleep::AGAIN, None, never);
        assert!(tx.send(Ok(())).is_err(), "a late yes puts nobody to sleep");
        assert_eq!(sleep.timeout(start), None);
        let later = due + Duration::from_secs(600);
        sleep.step(later, delay, never);
        assert_eq!(sleep.timeout(later), delay);
    }

    #[test]
    fn wireless_detection_allows_sleep_only_off_pad() {
        for state in ["off", "waiting\n"] {
            assert!(wireless_idle(state, "0\n"));
            assert!(!wireless_idle(state, "1"));
            assert!(!wireless_idle(state, ""));
        }
        for state in ["", "blocked", "charging", "buck"] {
            assert!(!wireless_idle(state, "0"));
        }
    }

    fn never(op: Operation) -> Reply {
        panic!("unexpected sleep operation: {op:?}")
    }
    fn reply(result: anyhow::Result<()>) -> Reply {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(result).unwrap();
        rx
    }

    #[test]
    fn power_and_dark_idle_never_arm_sleep() {
        let now = Instant::now();
        let mut sleep = ManualSleep::default();
        assert!(sleep.step(now, false, true, false, never));
        assert!(!sleep.step(now + Duration::from_secs(60), false, false, true, never));
        assert_eq!(sleep.timeout(now, false), None);
        sleep = ManualSleep::Waiting(Operation::WaitForPanel, reply(Ok(())));
        assert!(sleep.step(now, true, true, true, never));
        assert!(matches!(sleep, ManualSleep::Idle));
    }

    #[test]
    fn blank_timeout_restores_display_once_without_retry() {
        let now = Instant::now();
        let mut sleep = ManualSleep::Waiting(
            Operation::WaitForPanel,
            reply(Err(anyhow::anyhow!("timeout"))),
        );
        assert!(sleep.step(now, false, false, true, never));
        assert!(sleep.failed());
        assert!(!sleep.step(now + Duration::from_secs(4), false, false, false, never));
        assert!(matches!(sleep, ManualSleep::Idle));
    }

    #[test]
    fn only_a_manual_request_and_two_positive_checks_can_submit_once() {
        let now = Instant::now();
        let mut sleep = ManualSleep::default();
        let mut operations = vec![];
        let mut send = |op| {
            operations.push(op);
            reply(Ok(()))
        };
        assert!(!sleep.step(now, true, false, false, &mut send));
        assert_eq!(sleep.timeout(now, false), None);
        assert!(sleep.step(now, false, false, false, &mut send));
        assert!(!sleep.step(now, false, false, true, &mut send));
        assert!(!sleep.step(now, false, false, true, never));
        assert!(matches!(sleep, ManualSleep::Idle));
        assert_eq!(
            operations,
            [
                Operation::CheckPower,
                Operation::WaitForPanel,
                Operation::Suspend
            ]
        );
    }

    #[test]
    fn waking_while_the_panel_check_is_pending_drops_the_reply() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut sleep = ManualSleep::Waiting(Operation::WaitForPanel, rx);
        assert!(!sleep.step(now, false, false, true, never));
        assert!(sleep.step(now, false, true, true, never));
        assert!(tx.send(Ok(())).is_err());
        assert!(!sleep.step(now, false, false, false, never));
    }
}
