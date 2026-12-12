use crate::{input::Input, panel::Rotation};
use anyhow::{Result, anyhow};
use smithay::reexports::calloop::{LoopHandle, channel};

#[zbus::proxy(
    interface = "net.hadess.SensorProxy",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy",
    gen_async = false
)]
trait Sensor {
    #[cfg(feature = "phone")]
    fn claim_light(&self) -> zbus::Result<()>;
    #[cfg(feature = "phone")]
    #[zbus(property)]
    fn light_level(&self) -> zbus::Result<f64>;
    #[cfg(feature = "phone")]
    #[zbus(property)]
    fn light_level_unit(&self) -> zbus::Result<String>;
    fn claim_accelerometer(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn accelerometer_orientation(&self) -> zbus::Result<String>;
}

pub fn listen(handle: &LoopHandle<'_, Input>) -> Result<()> {
    let (tx, rx) = channel::channel();
    handle
        .insert_source(rx, |event, _, input| {
            if let channel::Event::Msg(orientation) = event {
                input.orientation = orientation;
                input.requests.request(crate::scheduler::Reason::Layout);
            }
        })
        .map_err(|e| anyhow!("register accelerometer: {e}"))?;
    std::thread::spawn(move || {
        if let Err(e) = watch(tx) {
            tracing::warn!(%e,"accelerometer unavailable");
        }
    });
    Ok(())
}
fn watch(tx: channel::Sender<Rotation>) -> Result<()> {
    let bus = zbus::blocking::Connection::system()?;
    let proxy = SensorProxy::new(&bus)?;
    proxy.claim_accelerometer()?;
    let changes = proxy.receive_accelerometer_orientation_changed();
    let publish = |value: &str| -> Result<()> {
        let orientation = match value {
            "normal" => Rotation::Upright,
            "left-up" => Rotation::Right,
            "right-up" => Rotation::Left,
            "bottom-up" => Rotation::Down,
            _ => return Ok(()),
        };
        tx.send(orientation).map_err(|_| anyhow!("session ended"))
    };
    publish(&proxy.accelerometer_orientation()?)?;
    for change in changes {
        publish(&change.get()?)?;
    }
    Ok(())
}

#[cfg(feature = "phone")]
pub fn backlight() -> std::sync::mpsc::Sender<crate::shell_ui::ScreenPrefs> {
    use std::{sync::mpsc, time::Duration};
    let (tx, rx) = mpsc::channel::<crate::shell_ui::ScreenPrefs>();
    const SUNLIGHT: &str = "/sys/class/backlight/1c2c0000.dsi.0/sunlight_boost";
    std::thread::spawn(move || {
        let mut last = None;
        let mut boosting = false;
        let mut policy = rx.recv().ok();
        while let Some(mut prefs) = policy.take() {
            // Dropping the dedicated bus connection releases the claim, even
            // if SensorProxy disappears during suspend.
            let bus = if prefs.auto == 1 {
                zbus::blocking::Connection::system().ok()
            } else {
                None
            };
            let sensor = bus
                .as_ref()
                .and_then(|b| SensorProxy::new(b).ok())
                .filter(|s| {
                    s.claim_light().is_ok() && s.light_level_unit().is_ok_and(|unit| unit == "lux")
                });
            let mut filtered: Option<f64> = None;
            loop {
                let lux = sensor
                    .as_ref()
                    .and_then(|s| s.light_level().ok())
                    .filter(|x| x.is_finite() && *x >= 0.);
                filtered = lux.map(|v| filtered.map_or(v, |old| old * 0.75 + v * 0.25));
                let value = crate::display::brightness(&prefs, filtered);
                if last.is_none_or(|v: u32| {
                    v.abs_diff(value) >= if filtered.is_some() { 8 } else { 1 }
                }) {
                    match std::fs::write(
                        "/sys/class/backlight/1c2c0000.dsi.0/brightness",
                        value.to_string(),
                    ) {
                        Ok(()) => {
                            last = Some(value);
                            tracing::debug!(?lux, value, "panel brightness");
                        }
                        Err(e) => tracing::warn!(%e,"panel brightness unavailable"),
                    }
                }
                // Renew a short kernel lease only under sustained sunlight.
                // Neither a stalled sensor nor a dead compositor can hold HBM on.
                if value == 2047
                    && last == Some(2047)
                    && prefs.auto == 1
                    && prefs.outdoor == 1
                    && lux.is_some_and(|l| l >= 5725.)
                {
                    let enabled = std::fs::write(SUNLIGHT, "1").is_ok();
                    if enabled != boosting {
                        tracing::info!(enabled, "sunlight boost");
                    }
                    boosting = enabled;
                } else if boosting {
                    let _ = std::fs::write(SUNLIGHT, "0");
                    boosting = false;
                }
                let next = if prefs.auto == 1 {
                    match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok(p) => Some(p),
                        Err(mpsc::RecvTimeoutError::Timeout) if lux.is_some() => continue,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            policy = Some(prefs);
                            break;
                        }
                        Err(_) => None,
                    }
                } else {
                    rx.recv().ok()
                };
                // A panel write can block until vblank. Skip obsolete positions.
                let next = rx.try_iter().last().or(next);
                match next {
                    Some(new) if new.auto == prefs.auto => prefs = new,
                    other => {
                        policy = other;
                        break;
                    }
                }
            }
        }
    });
    tx
}
