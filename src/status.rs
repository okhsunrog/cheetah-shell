use chrono::Local;
use std::{fs, path::Path};

#[derive(PartialEq, Clone)]
pub struct Status {
    pub clock: String,
    pub battery: i32,
    pub charging: bool,
    /// A charger is connected. At the charge limit the battery does not charge.
    pub plugged: bool,
    pub wifi: bool,
}

fn supplies(kind: &str, scope: &str, online: &str) -> bool {
    matches!(kind.trim(), "USB" | "Mains")
        && scope.trim() != "Device"
        && !matches!(online.trim(), "" | "0")
}

/// States of the MAX77759's wireless input that carry power. In "buck" the
/// pad runs the phone and leaves the battery alone. To ask the receiver itself
/// whether it is online starts a test of the pad.
fn on_pad(input: &str) -> bool {
    matches!(input.trim(), "charging" | "buck")
}

impl Status {
    /// One word of `cheetahctl status`.
    pub fn simulate(&mut self, sign: &str) -> bool {
        match sign {
            "battery" => (self.charging, self.plugged) = (false, false),
            "charging" => (self.charging, self.plugged) = (true, true),
            "plugged" => (self.charging, self.plugged) = (false, true),
            _ => return false,
        }
        true
    }

    pub fn read() -> Self {
        let paths = |root| {
            fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
        };
        let attr = |path: &Path, name| fs::read_to_string(path.join(name)).unwrap_or_default();
        let battery = paths("/sys/class/power_supply")
            .find(|p| attr(p, "type").trim() == "Battery" && attr(p, "scope").trim() != "Device");
        let capacity = battery
            .as_ref()
            .and_then(|p| attr(p, "capacity").trim().parse::<i32>().ok())
            .filter(|v| (0..=100).contains(v));
        Self {
            clock: Local::now().format("%H:%M").to_string(),
            battery: capacity.unwrap_or(-1),
            charging: battery.is_some_and(|p| attr(&p, "status").trim() == "Charging"),
            plugged: paths("/sys/class/power_supply")
                .any(|p| supplies(&attr(&p, "type"), &attr(&p, "scope"), &attr(&p, "online")))
                || on_pad(&attr(Path::new(crate::sleep::CHARGER), "device/wcin_state")),
            wifi: paths("/sys/class/net").any(|p| {
                (p.join("wireless").exists() || p.join("phy80211").exists())
                    && attr(&p, "carrier").trim() == "1"
            }),
        }
    }
}

#[derive(Default, PartialEq)]
pub struct Gauge {
    pub label: String,
    pub fraction: f32,
}

impl Gauge {
    fn new(used: u64, total: u64) -> Self {
        if total == 0 {
            return Self::default();
        }
        let used = used.min(total);
        let gib = |n: u64| n as f64 / 1048576.;
        Self {
            label: format!("{:.1} / {:.1} GiB", gib(used), gib(total)),
            fraction: ((used as f64 / total as f64) * 100.).round() as f32 / 100.,
        }
    }
}

fn memory(info: &str, swaps: &str) -> (Gauge, Gauge) {
    let get = |key: &str| {
        info.lines().find_map(|line| {
            line.strip_prefix(key)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    let ram = match (get("MemTotal:"), get("MemAvailable:")) {
        (Some(t), Some(a)) => Gauge::new(t.saturating_sub(a), t),
        _ => Gauge::default(),
    };
    // Report occupied swap slots, not the physical bytes already counted in RAM.
    let (mut capacity, mut used) = (0, 0);
    for line in swaps.lines() {
        let mut cols = line.split_whitespace();
        if cols.next().is_some_and(|s| s.starts_with("/dev/zram"))
            && let Some(n) = cols.nth(1).and_then(|v| v.parse::<u64>().ok())
            && let Some(u) = cols.next().and_then(|v| v.parse::<u64>().ok())
        {
            capacity += n;
            used += u;
        }
    }
    (ram, Gauge::new(used, capacity))
}
pub fn read_memory() -> (Gauge, Gauge) {
    memory(
        &fs::read_to_string("/proc/meminfo").unwrap_or_default(),
        &fs::read_to_string("/proc/swaps").unwrap_or_default(),
    )
}
#[test]
fn a_cable_and_a_pad_count_as_plugged_before_the_battery_takes_anything() {
    assert!(supplies("USB\n", "", "1\n"));
    assert!(supplies("USB", "", "2"), "a PPS contract is online with 2");
    assert!(supplies("Mains", "System", "1"));
    for (kind, scope, online) in [
        ("USB", "", "0"),
        ("USB", "", ""),
        ("Battery", "", "1"),
        ("Wireless", "", "1"),
        ("Mains", "Device", "1"),
    ] {
        assert!(!supplies(kind, scope, online), "{kind} {scope} {online}");
    }
    assert!(on_pad("charging\n") && on_pad("buck"));
    assert!(!on_pad("waiting") && !on_pad("blocked") && !on_pad(""));
}
#[test]
fn memory_gauges() {
    let (ram, z) = memory(
        "MemTotal: 1048576 kB\nMemFree: 1 kB\nMemAvailable: 524288 kB",
        "/dev/sda partition 100 90 2\n/dev/zram0 partition 200 50 5\n/dev/zram1 partition 200 110 4",
    );
    assert_eq!(ram.label, "0.5 / 1.0 GiB");
    assert_eq!(z.fraction, 0.4);
    assert!(memory("", "").1.label.is_empty());
}
