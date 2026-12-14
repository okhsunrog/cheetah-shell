use std::{
    fs,
    path::Path,
    process::{Child, Command},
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

#[derive(Default)]
pub enum ManualSleep {
    #[default]
    Idle,
    Blanking(Instant),
    Submitted(Child),
    Failed(Instant),
}

impl ManualSleep {
    pub fn timeout(&self, now: Instant, requested: bool) -> Option<Duration> {
        if requested {
            return Some(Duration::ZERO);
        }
        match self {
            Self::Idle => None,
            Self::Blanking(_) | Self::Submitted(_) => Some(Duration::from_millis(40)),
            Self::Failed(until) => Some(until.saturating_duration_since(now)),
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Return true to toggle the panel. Only a shade action can arm a request.
    pub fn step(&mut self, now: Instant, request: bool, power: bool, dark: bool) -> bool {
        if power {
            if !matches!(self, Self::Submitted(_)) {
                *self = Self::Idle;
            }
            return true;
        }
        match self {
            Self::Blanking(deadline) => {
                if !dark {
                    *self = Self::Idle;
                    return false;
                }
                if now < *deadline && available() {
                    // DRM blanking completes asynchronously after the frame is flushed.
                    if !value(PANEL, "1") {
                        return false;
                    }
                    match Command::new("/run/current-system/sw/bin/busctl")
                        .args([
                            "--system",
                            "--timeout=5s",
                            "call",
                            "org.freedesktop.login1",
                            "/org/freedesktop/login1",
                            "org.freedesktop.login1.Manager",
                            "SuspendWithFlags",
                            "t",
                            "1",
                        ])
                        .spawn()
                    {
                        Ok(child) => {
                            *self = Self::Submitted(child);
                            return false;
                        }
                        Err(err) => eprintln!("sleep request: {err}"),
                    }
                }
            }
            Self::Submitted(child) => match child.try_wait() {
                Ok(None) => return false,
                Ok(Some(status)) if status.success() => {
                    *self = Self::Idle;
                    return false;
                }
                result => eprintln!("sleep request failed: {result:?}"),
            },
            Self::Idle | Self::Failed(_) => {
                if !request || dark {
                    if matches!(self, Self::Failed(until) if now >= *until) {
                        *self = Self::Idle;
                    }
                    return false;
                }
                if available() {
                    *self = Self::Blanking(now + Duration::from_secs(3));
                    return true;
                }
            }
        }
        *self = Self::Failed(now + Duration::from_secs(3));
        dark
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

    #[test]
    fn power_and_dark_idle_never_arm_sleep() {
        let now = Instant::now();
        let mut sleep = ManualSleep::default();
        assert!(sleep.step(now, false, true, false));
        assert!(!sleep.step(now + Duration::from_secs(60), false, false, true));
        assert_eq!(sleep.timeout(now, false), None);
        sleep = ManualSleep::Blanking(now + Duration::from_secs(1));
        assert!(sleep.step(now, true, true, true));
        assert!(matches!(sleep, ManualSleep::Idle));
    }

    #[test]
    fn blank_timeout_restores_display_once_without_retry() {
        let now = Instant::now();
        let mut sleep = ManualSleep::Blanking(now);
        assert!(sleep.step(now, false, false, true));
        assert!(sleep.failed());
        assert!(!sleep.step(now + Duration::from_secs(4), false, false, false));
        assert!(matches!(sleep, ManualSleep::Idle));
    }
}
