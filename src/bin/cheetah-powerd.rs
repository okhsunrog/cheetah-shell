//! Cheetah board policy. No caller-supplied paths or shell commands.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, Notify};
use zbus::{Connection, Proxy, connection::Builder, fdo};

const MAIN: &str = "max77759-charger";
const FG: &str = "max170xx_battery";
const RX: &str = "p9412-wireless";
const DIRECT: &str = "pca9468-charger";
const TCPM: &str = "tcpm-source-psy-1-0025";
const PPS: &str = "module/pca9468_charger/parameters/direct";
const QI: &str = "class/power_supply/max77759-charger/device/wcin_auto";
const HOLD: &str = "class/power_supply/max77759-charger/charge_behaviour";
const END: &str = "class/power_supply/max77759-charger/charge_control_end_threshold";
const START: &str = "class/power_supply/max77759-charger/charge_control_start_threshold";
const PPD: &str = "org.freedesktop.UPower.PowerProfiles";
type Numbers = HashMap<String, i64>;
type Labels = HashMap<String, String>;
type Snapshot = (Numbers, Labels);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Policy {
    limit: i64,
    gap: i64,
    enabled: bool,
    qi: bool,
    pps: bool,
}
impl Policy {
    fn parse(s: &str) -> Result<Self> {
        let fields = s
            .split_whitespace()
            .map(str::parse::<i64>)
            .collect::<Result<Vec<_>, _>>()?;
        let [limit, gap, enabled, qi, pps] = fields[..] else {
            bail!("invalid policy")
        };
        ensure!(
            (50..=95).contains(&limit)
                && (1..=15).contains(&gap)
                && [enabled, qi, pps].iter().all(|v| matches!(v, 0 | 1)),
            "invalid policy"
        );
        Ok(Self {
            limit,
            gap,
            enabled: enabled == 1,
            qi: qi == 1,
            pps: pps == 1,
        })
    }
    fn encode(self) -> String {
        format!(
            "{} {} {} {} {}\n",
            self.limit, self.gap, self.enabled as u8, self.qi as u8, self.pps as u8
        )
    }
    fn end(self, once: bool) -> i64 {
        if self.enabled && !once {
            self.limit
        } else {
            100
        }
    }
}
struct Board {
    sys: PathBuf,
    file: PathBuf,
    policy: Policy,
    once: bool,
    paused: bool,
    misses: u8,
}
fn text(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
fn number(p: impl AsRef<Path>) -> Option<i64> {
    let s = text(p)?;
    if let Some(h) = s.strip_prefix("0x") {
        return i64::from_str_radix(h, 16).ok();
    }
    s.trim_end_matches(
        ["mA", "mV", "mW"]
            .iter()
            .find(|u| s.ends_with(**u))
            .copied()
            .unwrap_or(" "),
    )
    .parse()
    .ok()
}
fn flag(b: bool) -> &'static str {
    if b { "1" } else { "0" }
}
async fn profile(bus: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(bus, PPD, "/org/freedesktop/UPower/PowerProfiles", PPD).await
}
fn n_changed(v: &Numbers, p: &Path) -> bool {
    ["online", "contract_rdo"]
        .iter()
        .any(|k| v.get(&format!("pd.{k}")).copied() != number(p.join(k)))
}
impl Board {
    fn ps(&self, name: &str) -> PathBuf {
        self.sys.join("class/power_supply").join(name)
    }
    fn write(&self, key: &str, value: &str) -> Result<()> {
        let path = self.sys.join(key);
        let matches = || {
            text(&path).is_some_and(|s| {
                s == value || s.split_whitespace().any(|v| v == format!("[{value}]"))
            })
        };
        if !matches() {
            fs::write(&path, format!("{value}\n")).with_context(|| key.to_owned())?;
            ensure!(matches(), "readback failed for {key}");
        }
        Ok(())
    }
    fn thresholds(&self, p: Policy, once: bool) -> Result<()> {
        let start = p.limit - p.gap;
        let end = p.end(once);
        // Keep start below end even during a two-file transition.
        if number(self.sys.join(END)).unwrap_or(100) <= start {
            self.write(END, &end.to_string())?;
            self.write(START, &start.to_string())
        } else {
            self.write(START, &start.to_string())?;
            self.write(END, &end.to_string())
        }
    }
    fn restore(&self) -> Result<()> {
        self.thresholds(self.policy, false)?;
        self.write(PPS, if self.policy.pps { "Y" } else { "N" })?;
        self.write(QI, flag(self.policy.qi))?;
        Ok(())
    }
    fn source(&self) -> bool {
        [MAIN, RX]
            .iter()
            .any(|n| number(self.ps(n).join("present")) == Some(1))
    }
    fn pause(&mut self, enable: bool) -> Result<()> {
        if enable {
            ensure!(self.source() && !self.once, "no source or override active");
            // force-discharge belongs to the direct charger. Never request it here.
            ensure!(
                !text(self.sys.join(HOLD)).is_some_and(|s| s.contains("[inhibit-charge]")),
                "already held"
            );
            fs::write(self.file.with_extension("paused"), "1")?;
            self.write(HOLD, "inhibit-charge")?;
        } else if self.paused
            && text(self.sys.join(HOLD)).is_some_and(|s| s.contains("[inhibit-charge]"))
        {
            self.write(HOLD, "auto")?;
        }
        if !enable {
            let _ = fs::remove_file(self.file.with_extension("paused"));
        }
        self.paused = enable;
        self.misses = 0;
        Ok(())
    }
    fn temporary(&mut self) -> Result<()> {
        if !self.once && !self.paused {
            return Ok(());
        }
        self.misses = if self.source() {
            0
        } else {
            self.misses.saturating_add(1)
        };
        if self.once && (self.misses >= 3 || number(self.ps(FG).join("capacity")) == Some(100)) {
            self.thresholds(self.policy, false)?;
            self.once = false;
        }
        if self.paused && self.misses >= 3 {
            self.pause(false)?
        }
        Ok(())
    }
    fn change(&mut self, key: &str, value: i64) -> Result<()> {
        let boolean = || match value {
            0 => Ok(false),
            1 => Ok(true),
            _ => bail!("invalid flag"),
        };
        let mut p = self.policy;
        match key {
            "pause" => return self.pause(boolean()?),
            "once" => {
                let next = boolean()?;
                ensure!(
                    !next || (p.enabled && !self.paused && self.source()),
                    "no source or paused"
                );
                self.thresholds(p, next)?;
                self.once = next;
                self.misses = 0;
                return Ok(());
            }
            "limit" if (50..=95).contains(&value) => p.limit = value,
            "gap" if (1..=15).contains(&value) => p.gap = value,
            "enabled" => p.enabled = boolean()?,
            "qi" => p.qi = boolean()?,
            "pps" => p.pps = boolean()?,
            _ => bail!("unknown option or invalid range"),
        }
        let apply = |p: Policy, once: bool| match key {
            "qi" => self.write(QI, flag(p.qi)),
            "pps" => self.write(PPS, if p.pps { "Y" } else { "N" }),
            _ => self.thresholds(p, once),
        };
        let keep = self.once && matches!(key, "qi" | "pps");
        let tmp = self.file.with_extension("tmp");
        fs::write(&tmp, p.encode())?;
        if let Err(e) = apply(p, keep).and_then(|_| Ok(fs::rename(&tmp, &self.file)?)) {
            apply(self.policy, self.once).context("restore previous policy")?;
            return Err(e);
        }
        self.policy = p;
        self.once = keep;
        Ok(())
    }
    fn snapshot(&self) -> Snapshot {
        let mut v = Numbers::new();
        let mut s = Labels::new();
        for (k, x) in [
            ("limit", self.policy.limit),
            ("gap", self.policy.gap),
            ("enabled", self.policy.enabled as i64),
            ("once", self.once as i64),
            ("paused", self.paused as i64),
        ] {
            v.insert(k.into(), x);
        }
        for (key, path) in [("qi", QI), ("pps", PPS)] {
            if let Some(x) = text(self.sys.join(path)) {
                v.insert(key.into(), i64::from(matches!(x.as_str(), "1" | "Y")));
            }
        }
        for (prefix, dev, fields) in [
            (
                "bat",
                FG,
                "capacity current_now current_avg voltage_now temp charge_full charge_full_design charge_now cycle_count time_to_empty_now time_to_full_now",
            ),
            (
                "usb",
                MAIN,
                "online present current_now input_current_limit constant_charge_current_max constant_charge_voltage charge_control_limit charge_control_end_threshold charge_control_start_threshold",
            ),
            (
                "rx",
                RX,
                "present online current_now voltage_now current_max temp",
            ),
            (
                "dc",
                DIRECT,
                "online current_now voltage_now temp input_current_limit",
            ),
            (
                "pd",
                TCPM,
                "online voltage_now current_now voltage_min voltage_max current_max contract_rdo",
            ),
        ] {
            for key in fields.split_whitespace() {
                if let Some(x) = number(self.ps(dev).join(key)) {
                    v.insert(format!("{prefix}.{key}"), x);
                }
            }
        }
        for (k, path) in [
            ("status", self.ps(FG).join("status")),
            ("health", self.ps(FG).join("health")),
            ("phase", self.ps(MAIN).join("charge_type")),
            ("wcin", self.ps(MAIN).join("device/wcin_state")),
            ("behaviour", self.sys.join(HOLD)),
        ] {
            if let Some(x) = text(path) {
                s.insert(k.into(), x);
            }
        }
        if let Some(x) = number(self.ps(MAIN).join("device/wcin_input_limit_ua")) {
            v.insert("wcin_limit".into(), x);
        }
        if v.get("rx.present") == Some(&1) {
            for attr in ["vrect_mv", "negotiated_mw"] {
                if let Some(x) = number(self.ps(RX).join("device").join(attr)) {
                    v.insert(format!("rx.{attr}"), x);
                }
            }
        }
        if let Ok(zones) = fs::read_dir(self.sys.join("class/thermal")) {
            for z in zones
                .flatten()
                .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
            {
                if let Some(kind) = text(z.path().join("type"))
                    && matches!(
                        kind.as_str(),
                        "qi-thermal"
                            | "virtual-skin-charge"
                            | "usb-pwr-thermal"
                            | "usb-pwr2-thermal"
                            | "virtual-skin"
                    )
                    && let Some(n) = number(z.path().join("temp"))
                {
                    v.insert(kind, n);
                }
            }
        }
        self.typec(&mut v, &mut s);
        // Discard a PD snapshot if the request changed during enumeration.
        if n_changed(&v, &self.ps(TCPM)) {
            v.retain(|k, _| {
                !k.starts_with("pd.")
                    && !k.starts_with("source.")
                    && !k.starts_with("partner.")
                    && !k.starts_with("cable.")
            });
            s.retain(|k, _| !k.starts_with("source.") && !k.starts_with("cable."));
        }
        (v, s)
    }
    fn typec(&self, v: &mut Numbers, s: &mut Labels) {
        let class = self.sys.join("class/typec");
        let port = class.join("port0");
        let peer = class.join("port0-partner");
        if let Some(rev) = text(peer.join("usb_power_delivery/revision")) {
            s.insert("negotiated_revision".into(), rev);
        }
        if !peer.exists() {
            return;
        }
        for key in [
            "power_role",
            "data_role",
            "orientation",
            "vconn_source",
            "power_operation_mode",
            "usb_power_delivery_revision",
        ] {
            if let Some(r) = text(port.join(key)) {
                let value = r
                    .split_whitespace()
                    .find(|x| x.starts_with('['))
                    .unwrap_or(&r)
                    .trim_matches(['[', ']']);
                s.insert(key.into(), value.to_string());
            }
        }
        for (name, device) in [
            ("partner", peer.clone()),
            ("cable", class.join("port0-cable")),
        ] {
            for key in ["type", "plug_type", "usb_power_delivery_revision"] {
                if let Some(x) = text(device.join(key)) {
                    s.insert(format!("{name}.{key}"), x);
                }
            }
            for key in [
                "id_header",
                "cert_stat",
                "product",
                "product_type_vdo1",
                "product_type_vdo2",
                "product_type_vdo3",
            ] {
                if let Some(x) = number(device.join("identity").join(key)) {
                    v.insert(format!("{name}.{key}"), x);
                }
            }
        }
        for (side, path) in [
            (
                "source",
                peer.join("usb_power_delivery/source-capabilities"),
            ),
            ("sink", port.join("usb_power_delivery/sink-capabilities")),
        ] {
            let Ok(dir) = fs::read_dir(path) else {
                continue;
            };
            for d in dir.flatten() {
                let name = d.file_name();
                let Some((index, kind)) = name.to_str().and_then(|n| n.split_once(':')) else {
                    continue;
                };
                let Ok(i @ 1..=15) = index.parse::<u8>() else {
                    continue;
                };
                let id = format!("{side}.{i}");
                s.insert(id.clone(), kind.into());
                for field in [
                    "voltage",
                    "minimum_voltage",
                    "maximum_voltage",
                    "maximum_current",
                    "operational_current",
                    "maximum_power",
                    "operational_power",
                    "pps_power_limited",
                    "dual_role_power",
                    "dual_role_data",
                    "usb_communication_capable",
                    "unconstrained_power",
                    "peak_current",
                ] {
                    if let Some(x) = number(d.path().join(field)) {
                        v.insert(format!("{id}.{field}"), x);
                    }
                }
            }
        }
    }
}
struct Service(Arc<Mutex<Board>>, Arc<Notify>);
#[zbus::interface(name = "org.cheetah.Power1")]
impl Service {
    async fn snapshot(&self, #[zbus(connection)] bus: &zbus::Connection) -> fdo::Result<Snapshot> {
        let board = self.0.clone().lock_owned().await;
        let (v, mut s) = tokio::task::spawn_blocking(move || board.snapshot())
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        if let Ok(p) = profile(bus).await
            && let Ok(x) = p.get_property::<String>("ActiveProfile").await
        {
            s.insert("profile".into(), x);
        }
        Ok((v, s))
    }
    async fn set_option(
        &self,
        key: &str,
        value: i64,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> fdo::Result<()> {
        if key == "profile" {
            let selected = match value {
                0 => "power-saver",
                1 => "balanced",
                2 => "performance",
                _ => return Err(fdo::Error::InvalidArgs("profile".into())),
            };
            profile(bus)
                .await?
                .set_property("ActiveProfile", selected)
                .await?;
            return Ok(());
        }
        let key = key.to_owned();
        let mut board = self.0.clone().lock_owned().await;
        let result = tokio::task::spawn_blocking(move || board.change(&key, value))
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        self.1.notify_one();
        result.map_err(|e| fdo::Error::Failed(format!("{e:#}")))
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let file = PathBuf::from("/var/lib/cheetah-powerd/policy");
    let policy = match fs::read_to_string(&file) {
        Ok(d) => Policy::parse(&d)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Policy::parse("80 5 1 1 1")?,
        Err(e) => return Err(e.into()),
    };
    let mut board = Board {
        sys: "/sys".into(),
        file,
        policy,
        once: false,
        paused: false,
        misses: 0,
    };
    ensure!(
        text(
            board
                .sys
                .join("module/max77759_charger/parameters/temp_guard")
        )
        .as_deref()
            == Some("Y"),
        "battery profile unavailable"
    );
    board.restore()?;
    if board.file.with_extension("paused").exists() {
        board.paused = true;
        board.pause(false)?;
    }
    let board = Arc::new(Mutex::new(board));
    let changed = Arc::new(Notify::new());
    let _bus = Builder::system()?
        .name("org.cheetah.Power1")?
        .serve_at(
            "/org/cheetah/Power1",
            Service(board.clone(), changed.clone()),
        )?
        .build()
        .await?;
    loop {
        let temporary = {
            let b = board.lock().await;
            b.once || b.paused
        };
        if !temporary {
            changed.notified().await;
            continue;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), changed.notified()).await;
        let mut guard = board.clone().lock_owned().await;
        if let Err(err) = tokio::task::spawn_blocking(move || guard.temporary()).await? {
            eprintln!("{err:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn with_board(test: impl FnOnce(&mut Board)) {
        let (_dir, mut board) = fixture();
        test(&mut board);
    }
    fn fixture() -> (tempfile::TempDir, Board) {
        let dir = tempfile::tempdir().unwrap();
        let b = Board {
            sys: dir.path().to_owned(),
            file: dir.path().join("policy"),
            policy: Policy::parse("80 5 1 1 1").unwrap(),
            paused: false,
            once: false,
            misses: 0,
        };
        for key in [END, START, PPS, QI, HOLD] {
            let p = b.sys.join(key);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "0").unwrap();
        }
        b.restore().unwrap();
        (dir, b)
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires dbus-run-session and CHEETAH_PRIVATE_TEST_BUS=1"]
    async fn private_bus_policy_roundtrip() -> Result<()> {
        ensure!(
            std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref() == Ok("1"),
            "use a private test bus"
        );
        let (_dir, board) = fixture();
        let wake = Arc::new(Notify::new());
        let service = Service(Arc::new(Mutex::new(board)), wake.clone());
        let path = "/org/cheetah/Power1";
        let api = "org.cheetah.Power1";
        let server = Builder::session()?.serve_at(path, service)?.build().await?;
        let client = Connection::session().await?;
        let proxy = Proxy::new(&client, server.unique_name().unwrap(), path, api).await?;
        let (values, _): Snapshot = proxy.call("Snapshot", &()).await?;
        assert_eq!(values["limit"], 80);
        proxy
            .call::<_, _, ()>("SetOption", &("limit", 90i64))
            .await?;
        tokio::time::timeout(Duration::from_secs(2), wake.notified()).await?;
        let (values, _): Snapshot = proxy.call("Snapshot", &()).await?;
        assert_eq!(values["limit"], 90);
        Ok(())
    }
    #[test]
    fn persist_only_valid_options() {
        with_board(|b| {
            for (k, v) in [
                ("limit", 49),
                ("limit", 100),
                ("gap", 0),
                ("qi", 2),
                ("../bad", 0),
                ("once", 1),
                ("pause", 1),
            ] {
                assert!(b.change(k, v).is_err());
            }
            assert!(!b.file.exists());
            for (k, v) in [("limit", 90), ("gap", 2), ("qi", 0), ("pps", 0)] {
                b.change(k, v).unwrap();
            }
            assert_eq!(number(b.sys.join(START)), Some(88));
            assert_eq!(number(b.sys.join(END)), Some(90));
            assert_eq!(Policy::parse(&text(&b.file).unwrap()).unwrap(), b.policy);
            assert_eq!(text(b.sys.join(PPS)).unwrap(), "N");
            b.change("enabled", 0).unwrap();
            assert_eq!(number(b.sys.join(END)), Some(100));
            b.change("enabled", 1).unwrap();
            assert_eq!(number(b.sys.join(END)), Some(90));
        })
    }
    #[test]
    fn once_restores_limit_on_full_or_disconnect() {
        with_board(|b| {
            let src = b.ps(MAIN).join("present");
            fs::write(&src, "1").unwrap();
            b.change("once", 1).unwrap();
            assert_eq!(number(b.sys.join(END)), Some(100));
            assert!(!b.file.exists());
            fs::write(&src, "0").unwrap();
            for _ in 0..3 {
                b.temporary().unwrap();
            }
            assert_eq!(number(b.sys.join(END)), Some(80));
            fs::write(&src, "1").unwrap();
            b.change("once", 1).unwrap();
            fs::create_dir_all(b.ps(FG)).unwrap();
            fs::write(b.ps(FG).join("capacity"), "100").unwrap();
            b.temporary().unwrap();
            assert!(!b.once);
            assert_eq!(number(b.sys.join(END)), Some(80));
        })
    }
    #[test]
    fn reads_partner_not_local_source() {
        with_board(|b| {
            let p=b.sys.join("class/typec/port0-partner/usb_power_delivery/source-capabilities/6:programmable_supply");
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("maximum_voltage"), "21000mV\n").unwrap();
            let (v, s) = b.snapshot();
            assert_eq!(v["source.6.maximum_voltage"], 21000);
            assert_eq!(s["source.6"], "programmable_supply");
        })
    }
}
