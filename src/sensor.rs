use crate::{panel::Rotation, state::ShellState};
use anyhow::{Result, anyhow};
use futures_lite::{StreamExt, future};
use smithay::reexports::calloop::{LoopHandle, channel};

#[zbus::proxy(
    interface = "net.hadess.SensorProxy",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy",
    gen_blocking = false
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
    fn claim_proximity(&self) -> zbus::Result<()>;
    fn release_proximity(&self) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn proximity_near(&self) -> zbus::Result<bool>;
    fn claim_accelerometer(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn accelerometer_orientation(&self) -> zbus::Result<String>;
}

pub fn listen(
    handle: &LoopHandle<'_, ShellState>,
    services: &crate::services::Services,
) -> Result<()> {
    let (tx, rx) = channel::channel();
    handle
        .insert_source(rx, |event, _, input| {
            if let channel::Event::Msg(orientation) = event {
                input.orientation = orientation;
                if input.rotation_mode == crate::display::RotationMode::Sensor {
                    input.requests.request(crate::scheduler::Reason::Layout);
                }
            }
        })
        .map_err(|e| anyhow!("register accelerometer: {e}"))?;
    services.spawn(async move {
        while let Err(e) = watch(&tx).await {
            tracing::warn!(%e, "accelerometer connection lost, retrying");
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
    Ok(())
}

/// Whether something is right in front of the display. The sensor runs only
/// for the answer. Without one, nothing is.
pub async fn near(bus: crate::services::SystemBus) -> bool {
    /// The service reads the sensor every 200 ms and starts with the last value
    /// of an earlier claim.
    const READING: std::time::Duration = std::time::Duration::from_millis(450);
    let ask = async {
        let sensor = SensorProxy::new(&bus.get().await?).await?;
        sensor.claim_proximity().await?;
        tokio::time::sleep(READING).await;
        let near = sensor.proximity_near().await;
        sensor.release_proximity().await?;
        near
    };
    match tokio::time::timeout(3 * READING, ask).await {
        Ok(Ok(near)) => near,
        Ok(Err(e)) => {
            tracing::debug!(%e, "no proximity sensor");
            false
        }
        Err(_) => false,
    }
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
pub fn backlight(
    services: &crate::services::Services,
) -> tokio::sync::mpsc::UnboundedSender<crate::shell_ui::ScreenPrefs> {
    use std::time::Duration;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::shell_ui::ScreenPrefs>();
    const SUNLIGHT: &str = "/sys/class/backlight/1c2c0000.dsi.0/sunlight_boost";
    services.spawn(async move {
        let mut last = None;
        let mut boosting = false;
        let mut policy = rx.recv().await;
        while let Some(mut prefs) = policy.take() {
            // Dropping the dedicated bus connection releases the claim, even
            // if SensorProxy disappears during suspend.
            let bus = if prefs.auto == 1 {
                zbus::Connection::system().await.ok()
            } else {
                None
            };
            let sensor = if let Some(bus) = &bus
                && let Ok(proxy) = SensorProxy::new(bus).await
                && proxy.claim_light().await.is_ok()
                && proxy
                    .light_level_unit()
                    .await
                    .is_ok_and(|unit| unit == "lux")
            {
                Some(proxy)
            } else {
                None
            };
            let mut filtered: Option<f64> = None;
            loop {
                let lux = match &sensor {
                    Some(sensor) => sensor
                        .light_level()
                        .await
                        .ok()
                        .filter(|x| x.is_finite() && *x >= 0.),
                    None => None,
                };
                filtered = lux.map(|v| filtered.map_or(v, |old| old * 0.75 + v * 0.25));
                let value = crate::display::brightness(&prefs, filtered);
                if last.is_none_or(|v: u32| {
                    v.abs_diff(value) >= if filtered.is_some() { 8 } else { 1 }
                }) {
                    match tokio::fs::write(
                        "/sys/class/backlight/1c2c0000.dsi.0/brightness",
                        value.to_string(),
                    )
                    .await
                    {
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
                    let enabled = tokio::fs::write(SUNLIGHT, "1").await.is_ok();
                    if enabled != boosting {
                        tracing::info!(enabled, "sunlight boost");
                    }
                    boosting = enabled;
                } else if boosting {
                    let _ = tokio::fs::write(SUNLIGHT, "0").await;
                    boosting = false;
                }
                let next = if prefs.auto == 1 {
                    match tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
                        Ok(p) => p,
                        Err(_) if lux.is_some() => continue,
                        Err(_) => {
                            policy = Some(prefs);
                            break;
                        }
                    }
                } else {
                    rx.recv().await
                };
                // A panel write can block until vblank. Skip obsolete positions.
                let mut next = next;
                while let Ok(update) = rx.try_recv() {
                    next = Some(update);
                }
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
