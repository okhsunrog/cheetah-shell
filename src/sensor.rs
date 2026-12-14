use crate::{panel::Rotation, state::ShellState};
use anyhow::{Result, anyhow};
use futures_lite::{StreamExt, future};
use smithay::reexports::calloop::{LoopHandle, channel};

#[zbus::proxy(
    interface = "net.hadess.SensorProxy",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy",
    gen_blocking = true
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

pub fn listen(handle: &LoopHandle<'_, ShellState>) -> Result<()> {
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
        while let Err(e) = future::block_on(watch(&tx)) {
            tracing::warn!(%e, "accelerometer connection lost, retrying");
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    Ok(())
}
async fn watch(tx: &channel::Sender<Rotation>) -> Result<()> {
    let bus = zbus::Connection::system().await?;
    watch_bus(&bus, |rotation| tx.send(rotation).is_ok()).await
}

async fn watch_bus(bus: &zbus::Connection, mut send: impl FnMut(Rotation) -> bool) -> Result<()> {
    // The AoC can take several seconds to register SensorProxy. Subscribe
    // before checking its name so we cannot miss it between check and wait.
    let name = SensorProxy::builder(bus)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let mut owners = name.inner().receive_owner_changed().await?;
    let dbus = zbus::fdo::DBusProxy::new(bus).await?;
    let mut present = dbus
        .name_has_owner(name.inner().destination().clone())
        .await?;
    loop {
        let changed = async {
            let owner = owners
                .next()
                .await
                .ok_or_else(|| anyhow!("sensor bus disconnected"))?;
            Ok::<_, anyhow::Error>(Some(owner.is_some()))
        };
        let next = if present {
            future::or(changed, async {
                follow(bus, &mut send).await?;
                Ok(None)
            })
            .await?
        } else {
            changed.await?
        };
        match next {
            Some(available) => present = available,
            None => return Ok(()),
        }
    }
}

// Claims and the cached orientation belong to a single owner.
async fn follow(bus: &zbus::Connection, send: &mut impl FnMut(Rotation) -> bool) -> Result<()> {
    let proxy = SensorProxy::new(bus).await?;
    proxy.claim_accelerometer().await?;
    let mut changes = proxy.receive_accelerometer_orientation_changed().await;
    let mut value = proxy.accelerometer_orientation().await?;
    if !publish(&value, send) {
        return Ok(());
    }
    while let Some(change) = changes.next().await {
        // zbus also emits the initial cached value on subscription.
        let next = change.get().await?;
        if next != value && !publish(&next, send) {
            return Ok(());
        }
        value = next;
    }
    anyhow::bail!("orientation stream ended")
}

fn publish(value: &str, send: &mut impl FnMut(Rotation) -> bool) -> bool {
    let orientation = match value {
        "normal" => Rotation::Upright,
        "left-up" => Rotation::Right,
        "right-up" => Rotation::Left,
        "bottom-up" => Rotation::Down,
        _ => return true,
    };
    send(orientation)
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
                .and_then(|b| SensorProxyBlocking::new(b).ok())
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
