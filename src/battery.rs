//! Translate a powerd snapshot into the presentation model off the input path.
//! Sysfs values retain their original units across D-Bus.
use crate::shell_ui::{BatteryData, Language, PowerOffer, PowerUi, Preferences, Section, ShellUi};
use slint::{ComponentHandle, SharedString as S};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use usbpd::protocol_layer::message::data::{
    request::RawDataObject,
    vendor_defined::{ActiveCableVdo1, PassiveCableVdo},
};
type Snapshot = (HashMap<String, i64>, HashMap<String, String>);
type Request = (String, i64);
type Reply = zbus::Result<(Snapshot, bool)>;

async fn query(system: crate::services::SystemBus, request: Option<Request>) -> Reply {
    let bus = system.get().await?;
    let proxy = zbus::Proxy::new(
        &bus,
        "org.cheetah.Power1",
        "/org/cheetah/Power1",
        "org.cheetah.Power1",
    )
    .await?;
    let mut failed = false;
    if let Some((key, value)) = request
        && let Err(e) = proxy.call::<_, _, ()>("SetOption", &(key, value)).await
    {
        tracing::warn!(%e,"battery setting");
        failed = true;
    }
    Ok((proxy.call("Snapshot", &()).await?, failed))
}
/// What was tapped while the service was busy, in order. A later value for the
/// same setting takes the place of the earlier one.
#[derive(Default)]
struct Changes(VecDeque<Request>);
impl Changes {
    fn push(&mut self, key: String, value: i64) {
        self.0.retain(|(k, _)| *k != key);
        self.0.push_back((key, value));
    }
}

fn apply(info: &mut BatteryData, key: &str, value: i64) {
    let on = value != 0;
    match key {
        "limit" => info.limit = value as i32,
        "gap" => info.gap = value as i32,
        "profile" => info.profile = value as i32,
        "enabled" => info.enabled = on,
        "qi" => info.qi = on,
        "pps" => info.pps = on,
        "once" => info.once = on,
        "pause" => info.paused = on,
        _ => {}
    }
}

#[derive(Default)]
pub struct Controller {
    next: Option<Instant>,
    pending: Option<Receiver<Reply>>,
    changes: Changes,
    visible: bool,
    failed: bool,
}
impl Controller {
    /// The page shows the choice at once. What the service made of it comes
    /// with the next reading.
    pub fn change(&mut self, page: &PowerUi<'_>, key: String, value: i64) {
        let mut info = page.get_info();
        apply(&mut info, &key, value);
        page.set_info(info);
        self.changes.push(key, value);
    }
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.pending.is_some() {
            None
        } else {
            self.next.map(|n| n.saturating_duration_since(now))
        }
    }
    pub fn update(
        &mut self,
        services: &crate::services::Services,
        ui: &ShellUi,
        active: bool,
    ) -> bool {
        let now = Instant::now();
        let prefs = ui.bar.global::<Preferences>();
        let state = ui.bar.global::<PowerUi>();
        let visible = active
            && matches!(
                prefs.get_section(),
                Section::Battery
                    | Section::Charge
                    | Section::Pd
                    | Section::Cable
                    | Section::Health
                    | Section::Readings
            );
        let mut dirty = false;
        if self.visible != visible {
            self.visible = visible;
            self.next = visible.then_some(now);
            if !visible {
                state.set_ready(false);
                self.failed = false;
            }
        }
        if let Some(p) = &self.pending {
            let reply = match p.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => None,
                Ok(Err(e)) => {
                    tracing::warn!(%e,"battery snapshot");
                    None
                }
                Ok(Ok(reply)) => Some(reply),
            };
            self.pending = None;
            if visible {
                if let Some((snapshot, failed)) = reply {
                    self.failed |= failed;
                    let (mut info, offers, sinks) =
                        model(&snapshot, ui.locale == Language::Russian);
                    for (key, value) in &self.changes.0 {
                        apply(&mut info, key, *value);
                    }
                    state.set_info(info);
                    state.set_offers(offers.as_slice().into());
                    state.set_sinks(sinks.as_slice().into());
                    state.set_ready(true);
                    state.set_failed(self.failed);
                } else {
                    state.set_ready(false);
                    state.set_failed(true);
                }
                dirty = true;
                self.next = Some(now + Duration::from_secs(if state.get_ready() { 1 } else { 4 }));
            }
        }
        if !self.changes.0.is_empty() || self.next.is_some_and(|t| now >= t) {
            let req = self.changes.0.pop_front();
            if req.is_some() {
                self.failed = false;
                state.set_failed(false);
                dirty = true;
            }
            self.pending = Some(services.request(|bus| query(bus, req)));
            self.next = None;
        }
        dirty
    }
}
/// Minutes until the battery is empty, or charged as far as it will go. The
/// gauge counts to 100%. The last percents are the slow ones, so a share of
/// its time is not too short for a limit below.
fn minutes(v: &HashMap<String, i64>, charging: bool, soc: i32, target: i32) -> i32 {
    let seconds = |k: &str| v.get(k).copied().filter(|s| *s > 0);
    let left = if charging {
        seconds("bat.time_to_full_now")
            .filter(|_| (0..100).contains(&soc) && target > soc)
            .map(|s| s * i64::from(target - soc) / i64::from(100 - soc))
    } else {
        seconds("bat.time_to_empty_now")
    };
    // The gauge follows the present current. More digits would only flicker.
    match left.map(|s| s / 60) {
        Some(m @ 0..60) => m.max(1) as i32,
        Some(m @ 60..6000) => (m / 5 * 5) as i32,
        _ => -1,
    }
}
fn model((v, s): &Snapshot, ru: bool) -> (BatteryData, Vec<PowerOffer>, Vec<PowerOffer>) {
    let n = |k: &str| v.get(k).copied();
    let b = |k: &str| n(k) == Some(1);
    let label = |k: &str| s.get(k).map(String::as_str).unwrap_or("");
    let unit = |u: &str| {
        if ru {
            match u {
                "V" => "В",
                "A" => "А",
                "W" => "Вт",
                "mA" => "мА",
                "mAh" => "мА·ч",
                _ => u,
            }
            .to_string()
        } else {
            u.to_owned()
        }
    };
    let fmt = |x: Option<i64>, scale: f64, digits: usize, u: &str, sign: bool| -> S {
        let Some(x) = x else { return "—".into() };
        let value = x as f64 / scale;
        let mut num = if sign && x > 0 {
            format!("+{value:.digits$}")
        } else {
            format!("{value:.digits$}")
        };
        if ru {
            num = num.replace('.', ",");
        }
        format!("{} {}", num, unit(u)).trim_end().into()
    };
    let watts = |u: &str, i: &str, sign: bool| {
        fmt(
            n(u).zip(n(i)).and_then(|(u, i)| u.checked_mul(i)),
            1e12,
            2,
            "W",
            sign,
        )
    };
    let volts = |k: &str| fmt(n(k), 1e6, 3, "V", false);
    let amps = |k: &str| fmt(n(k), 1e3, 0, "mA", false);
    let temp = |k: &str| fmt(n(k), 10., 1, "°C", false);
    let hex = |k: &str| -> S {
        n(k).map(|x| format!("0x{x:08X}").into())
            .unwrap_or_else(|| "—".into())
    };
    let id = |k: &str, shift: u32| -> S {
        n(k).map(|x| format!("{:04X}", (x >> shift) & 65535).into())
            .unwrap_or_else(|| "—".into())
    };
    let rev = |k: &str| -> S {
        match label(k) {
            "" | "0.0" => "—".into(),
            a => a.into(),
        }
    };
    let offers = |side: &str| -> Vec<PowerOffer> {
        (1..=15)
            .filter_map(|index| {
                let key = format!("{side}.{index}");
                let field = |name: &str| n(&format!("{key}.{name}"));
                let kind = match label(&key) {
                    "" => return None,
                    "fixed_supply" => 0,
                    "programmable_supply" => 1,
                    "variable_supply" => 2,
                    "battery" => 3,
                    k if k.contains("adjustable") => 4,
                    _ => 5,
                };
                let voltage = field("voltage");
                let max = field("maximum_voltage");
                let min = field("minimum_voltage");
                let pv = |x: i64, unit: &str| {
                    fmt(
                        Some(x),
                        1000.,
                        if x % 1000 == 0 {
                            0
                        } else if x % 100 == 0 {
                            1
                        } else {
                            2
                        },
                        unit,
                        false,
                    )
                };
                let volts = match (voltage, min, max) {
                    (Some(v), _, _) => pv(v, "V"),
                    (_, Some(l), Some(h)) => format!("{}–{}", pv(l, ""), pv(h, "V")).into(),
                    _ => "—".into(),
                };
                let current = field("maximum_current").or_else(|| field("operational_current"));
                let power = if let (Some(a), Some(u)) = (field("maximum_current"), voltage) {
                    pv(u * a / 1000, "W")
                } else if let Some(w) = field("maximum_power") {
                    pv(w, "W")
                } else {
                    S::default()
                };
                Some(PowerOffer {
                    index,
                    kind,
                    volts,
                    amps: current.map(|c| pv(c, "A")).unwrap_or_default(),
                    power,
                    limited: field("pps_power_limited") == Some(1),
                })
            })
            .collect()
    };
    let sources = offers("source");
    let pd = label("power_operation_mode") == "usb_power_delivery"
        && label("power_role") == "sink"
        && n("pd.online").unwrap_or(0) > 0;
    let source = if pd && n("pd.online") == Some(2) {
        3
    } else if pd {
        2
    } else if b("usb.present") {
        1
    } else if label("wcin") == "charging" {
        4
    } else if b("rx.present") {
        5
    } else {
        0
    };
    let paused = b("paused");
    let raw = n("pd.contract_rdo").unwrap_or(0) as u32;
    let selected = RawDataObject(raw).object_position() as i32;
    let soc = n("bat.capacity").unwrap_or(-1) as i32;
    let limit = n("limit").unwrap_or(80) as i32;
    let request = format!(
        "{} · {} × {}",
        if source == 3 { "PPS" } else { "PD" },
        fmt(n("pd.voltage_now"), 1e6, 2, "V", false),
        fmt(n("pd.current_now"), 1e6, 2, "A", false)
    );
    let mut d = BatteryData {
        soc,
        limit,
        gap: n("gap").unwrap_or(5) as i32,
        enabled: b("enabled"),
        qi: b("qi"),
        pps: b("pps"),
        once: b("once"),
        paused,
        charging: label("status") == "Charging",
        left: if label("status") == "Charging" || source == 0 {
            minutes(
                v,
                source != 0,
                soc,
                if b("enabled") && !b("once") {
                    limit
                } else {
                    100
                },
            )
        } else {
            -1
        },
        plugged: source != 0,
        source,
        pd,
        held: source != 0
            && !paused
            && b("enabled")
            && !b("once")
            && (soc >= limit || label("behaviour").contains("[inhibit-charge]")),
        reason: match label("status") {
            "Full" => 1,
            "Discharging" => 2,
            _ => 0,
        },
        fault: label("wcin") == "blocked",
        healthy: label("health") == "Good",
        health_known: !matches!(label("health"), "" | "Unknown"),
        profile: match label("profile") {
            "balanced" => 1,
            "performance" => 2,
            "power-saver" => 0,
            _ => -1,
        },
        thermal: n("usb.charge_control_limit").unwrap_or(-1) as i32,
        watts: watts("bat.voltage_now", "bat.current_now", true),
        volts: fmt(n("bat.voltage_now"), 1e6, 2, "V", false),
        amps: fmt(n("bat.current_now"), 1e3, 0, "mA", true),
        avg: fmt(n("bat.current_avg"), 1e3, 0, "mA", true),
        temperature: temp("bat.temp"),
        skin: fmt(n("virtual-skin-charge"), 1000., 1, "°C", false),
        coil: fmt(n("qi-thermal"), 1000., 1, "°C", false),
        die: temp("rx.temp"),
        connector: fmt(n("usb-pwr-thermal"), 1000., 1, "°C", false),
        full: fmt(n("bat.charge_full"), 1000., 0, "mAh", false),
        design: fmt(n("bat.charge_full_design"), 1000., 0, "mAh", false),
        remaining: fmt(n("bat.charge_now"), 1000., 0, "mAh", false),
        cycles: fmt(n("bat.cycle_count"), 1., 0, "", false),
        soh: match (n("bat.charge_full"), n("bat.charge_full_design")) {
            (Some(f), Some(des)) if f > 0 && des > 0 => {
                format!("≈ {}%", (f * 100 + des / 2) / des).into()
            }
            _ => "—".into(),
        },
        negotiated: fmt(n("rx.negotiated_mw"), 1000., 1, "W", false),
        rectifier: fmt(n("rx.vrect_mv"), 1000., 3, "V", false),
        dc_limit: amps("dc.input_current_limit"),
        rx_w: watts("rx.voltage_now", "rx.current_now", false),
        rx_v: volts("rx.voltage_now"),
        rx_i: amps("rx.current_now"),
        wcin: amps("wcin_limit"),
        dc_w: watts("dc.voltage_now", "dc.current_now", false),
        dc_v: volts("dc.voltage_now"),
        dc_i: amps("dc.current_now"),
        dc_temp: temp("dc.temp"),
        m5: amps("usb.current_now"),
        usb_limit: amps("usb.input_current_limit"),
        cc: amps("usb.constant_charge_current_max"),
        cv: volts("usb.constant_charge_voltage"),
        selected,
        request: request.into(),
        requested_w: watts("pd.voltage_now", "pd.current_now", false),
        rdo: hex("pd.contract_rdo"),
        usb_comm: raw & (1 << 25) != 0,
        no_suspend: raw & (1 << 24) != 0,
        irq_wait: label("wcin") == "waiting" && b("rx.present") && !b("usb.present"),
        limited: sources.iter().any(|o| o.limited),
        mismatch: raw & (1 << 26) != 0,
        flags: format!(
            "{}–{} · {}",
            fmt(n("pd.voltage_min"), 1e6, 1, "", false),
            fmt(n("pd.voltage_max"), 1e6, 1, "V", false),
            fmt(n("pd.current_max"), 1e6, 1, "A", false)
        )
        .into(),
        host: label("data_role") == "host",
        sink: label("power_role") == "sink",
        reverse: label("orientation") == "reverse",
        oriented: matches!(label("orientation"), "normal" | "reverse"),
        vconn: label("vconn_source") == "yes",
        revision: rev("usb_power_delivery_revision"),
        source_rev: rev("negotiated_revision"),
        source_id: n("partner.id_header").is_some_and(|x| x != 0),
        vid: id("partner.id_header", 0),
        pid: id("partner.product", 16),
        raw_id: hex("partner.id_header"),
        raw_product: hex("partner.product"),
        raw_cert: hex("partner.cert_stat"),
        cable: n("cable.id_header").is_some_and(|h| h != 0),
        cable_vid: id("cable.id_header", 0),
        cable_pid: id("cable.product", 16),
        cable_header: hex("cable.id_header"),
        cable_product: hex("cable.product"),
        cable_revision: rev("cable.usb_power_delivery_revision"),
        cable_cert: hex("cable.cert_stat"),
        cable_vdo: hex("cable.product_type_vdo1"),
        cable_vdo2: hex("cable.product_type_vdo2"),
        ..Default::default()
    };
    if label("cable.usb_power_delivery_revision").starts_with("3.")
        && let Some(vdo) = n("cable.product_type_vdo1").filter(|x| *x != 0)
    {
        cable(&mut d, n("cable.id_header").unwrap_or(0) as u32, vdo as u32);
    }
    (d, sources, offers("sink"))
}
fn cable(d: &mut BatteryData, header: u32, word: u32) {
    macro_rules! read_vdo {
        ($ty:ident) => {{
            let v = $ty(word);
            if !$ty::SUPPORTED_VERSIONS.contains(&v.vdo_version()) {
                return;
            }
            d.cable_known = true;
            d.epr = v.epr_capable();
            d.hw_fw = format!("{} / {}", v.hw_version(), v.fw_version()).into();
            let latency = v.cable_latency().code();
            d.latency = match latency {
                1 => "<10".into(),
                2..=7 => format!("{}–{}", (latency - 1) * 10, latency * 10).into(),
                8 if !d.cable_active => ">70".into(),
                8..=10 if d.cable_active => format!("{}", (latency as u16 - 7) * 1000).into(),
                _ => S::default(),
            };
            d.cable_amps = v.max_vbus_current().map_or(0, |x| (x.value / 1000) as i32);
            d.cable_volts = (v.effective_max_vbus_voltage().value / 1000) as i32;
        }};
    }
    match (header >> 27) & 7 {
        3 => read_vdo!(PassiveCableVdo),
        4 => {
            d.cable_active = true;
            read_vdo!(ActiveCableVdo1)
        }
        _ => return,
    }
    d.cable_plug = match word & 7 {
        0 => "USB 2.0",
        1 => "USB 3.2 Gen 1",
        2 => "USB 3.2 / USB4 Gen 2",
        3 => "USB4 Gen 3",
        4 => "USB4 Gen 4",
        _ => "—",
    }
    .into();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separates_contract_measurement_and_cell() {
        let mut d = Snapshot::default();
        for (k, v) in [
            ("pd.online", 2),
            ("pd.contract_rdo", 0x63000000),
            ("pd.voltage_now", 8620000),
            ("pd.current_now", 2450000),
            ("dc.voltage_now", 8416000),
            ("dc.current_now", 691595),
            ("bat.current_now", 760625),
            ("bat.voltage_now", 4157500),
            ("source.6.pps_power_limited", 1),
            ("bat.charge_full_design", 5002000),
            ("bat.charge_full", 4552000),
        ] {
            d.0.insert(k.into(), v);
        }
        for (k, v) in [
            ("power_operation_mode", "usb_power_delivery"),
            ("power_role", "sink"),
            ("source.6", "programmable_supply"),
        ] {
            d.1.insert(k.into(), v.into());
        }
        let (b, o, _) = model(&d, true);
        assert!(b.pd && o[0].limited);
        assert_eq!(b.selected, 6);
        assert!(b.requested_w.starts_with("21,12"));
        assert!(b.dc_w.starts_with("5,82"));
        assert!(b.watts.starts_with("+3,16"));
        assert_eq!(b.soh.as_str(), "≈ 91%");
        assert!(!b.cable);
        d.0.insert("cable.id_header".into(), 0x18000000);
        d.0.insert("cable.product".into(), 0);
        d.0.insert("cable.product_type_vdo1".into(), 0x82042);
        d.1.insert("cable.usb_power_delivery_revision".into(), "3.0".into());
        let c = model(&d, true).0;
        assert!(c.cable_known && !c.epr);
        assert_eq!(c.cable_pid.as_str(), "0000");
        assert_eq!(c.latency.as_str(), "<10");
        assert_eq!(c.cable_plug.as_str(), "USB 3.2 / USB4 Gen 2");
        assert!(model(&d, false).0.dc_w.starts_with("5.82"));
        d.0.remove("pd.contract_rdo");
        assert_eq!(model(&d, false).0.selected, 0);
    }
    #[test]
    fn the_time_left_ends_at_the_limit_and_is_unknown_without_a_reading() {
        let gauge = |full, empty| {
            HashMap::from([
                ("bat.time_to_full_now".to_owned(), full),
                ("bat.time_to_empty_now".to_owned(), empty),
            ])
        };
        let hours = gauge(2 * 3600, 9 * 3600 + 47 * 60);
        assert_eq!(minutes(&hours, true, 50, 100), 120);
        assert_eq!(minutes(&hours, true, 60, 80), 60);
        assert_eq!(minutes(&hours, true, 80, 80), -1);
        assert_eq!(minutes(&hours, false, 60, 80), 9 * 60 + 45);
        assert_eq!(minutes(&gauge(0, 40), false, 1, 80), 1);
        assert_eq!(minutes(&gauge(0, 400 * 3600), false, 90, 80), -1);
        assert_eq!(minutes(&HashMap::new(), true, 50, 80), -1);
    }

    #[test]
    fn changes_wait_in_order_and_only_the_last_value_counts() {
        let mut changes = Changes::default();
        for (key, value) in [("qi", 0), ("limit", 85), ("pps", 1), ("limit", 90)] {
            changes.push(key.into(), value);
        }
        let expected = [("qi", 0), ("pps", 1), ("limit", 90)];
        assert!(changes.0.iter().map(|(k, v)| (k.as_str(), *v)).eq(expected));
    }

    #[test]
    fn every_setting_of_the_page_shows_before_the_service_answers() {
        let mut info = BatteryData::default();
        for (key, value) in [("limit", 85), ("gap", 10), ("profile", 2)] {
            apply(&mut info, key, value);
        }
        assert_eq!((info.limit, info.gap, info.profile), (85, 10, 2));
        for key in ["enabled", "qi", "pps", "once", "pause"] {
            apply(&mut info, key, 1);
        }
        assert!(info.enabled && info.qi && info.pps && info.once && info.paused);
        apply(&mut info, "qi", 0);
        assert!(!info.qi);
    }

    #[test]
    fn only_decode_recognized_cable_layouts() {
        let mut b = BatteryData::default();
        cable(&mut b, 3 << 27, (2 << 5) | 2);
        assert!(b.cable_known);
        assert_eq!((b.cable_amps, b.cable_volts), (5, 20));
        let mut b = BatteryData::default();
        cable(&mut b, 3 << 27, 7 << 21);
        assert!(!b.cable_known);
    }
}
