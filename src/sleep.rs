use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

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

type Reply = std::sync::mpsc::Receiver<anyhow::Result<()>>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Operation {
    CheckPower,
    WaitForPanel,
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
                Self::Suspend => {
                    let connection = bus.get().await?;
                    let manager = zbus::Proxy::new(
                        &connection,
                        "org.freedesktop.login1",
                        "/org/freedesktop/login1",
                        "org.freedesktop.login1.Manager",
                    )
                    .await?;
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
                    Suspend => Self::Idle,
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

#[cfg(test)]
mod tests {
    use super::*;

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
