use chrono::Local;
use std::{fs, path::Path};

#[derive(PartialEq)]
pub struct Status {
    pub clock: String,
    pub battery: i32,
    pub charging: bool,
    pub wifi: bool,
}

impl Status {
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
            wifi: paths("/sys/class/net").any(|p| {
                (p.join("wireless").exists() || p.join("phy80211").exists())
                    && attr(&p, "carrier").trim() == "1"
            }),
        }
    }
}
