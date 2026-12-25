//! The network that the phone uses now, for the status bar and the tiles.
use super::{AccessPointProxy, DeviceProxy, ManagerProxy, WirelessProxy};
use anyhow::{Result, bail};
use futures_lite::StreamExt as _;
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// Empty without NetworkManager.
    pub name: String,
    /// One to four, as drawn.
    pub bars: u8,
    /// False once NetworkManager has looked and found no way out.
    pub internet: bool,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            name: String::new(),
            bars: 4,
            internet: true,
        }
    }
}

/// NetworkManager's percents end at -40 and -100 dBm. The steps are at -60,
/// -70 and -80. A strength next to a step stays with the bars that are shown.
fn bars(strength: u8, shown: u8) -> u8 {
    let count = |s: u8| 1 + [33, 50, 67].into_iter().filter(|&step| s >= step).count() as u8;
    let near = count(strength.saturating_sub(3))..=count(strength.saturating_add(3));
    if near.contains(&shown) {
        shown
    } else {
        count(strength)
    }
}

/// NMConnectivityState: a login page or a network without a way out. "None"
/// and "unknown" say nothing about a network that has just been joined.
fn internet(connectivity: u32) -> bool {
    !matches!(connectivity, 2 | 3)
}

async fn observe(
    system: &crate::services::SystemBus,
    out: &watch::Sender<Option<Link>>,
) -> Result<()> {
    let bus = system.get().await?;
    let manager = ManagerProxy::new(&bus).await?;
    let mut devices = manager.receive_devices_changed().await;
    let mut ways = manager.receive_connectivity_changed().await;
    'devices: loop {
        let mut wifi = None;
        for path in manager.devices().await? {
            let device = DeviceProxy::builder(&bus)
                .path(path.clone())?
                .build()
                .await?;
            if device.device_type().await? == 2 {
                wifi = Some(WirelessProxy::builder(&bus).path(path)?.build().await?);
                break;
            }
        }
        let Some(wifi) = wifi else {
            out.send_replace(None);
            if devices.next().await.is_none() {
                bail!("the bus is closed");
            }
            continue;
        };
        let mut points = wifi.receive_active_access_point_changed().await;
        loop {
            let path = wifi.active_access_point().await?;
            let point = if path.as_str() == "/" {
                None
            } else {
                let point = AccessPointProxy::builder(&bus).path(path)?.build().await?;
                let name = String::from_utf8_lossy(&point.ssid().await?).into_owned();
                Some((point.receive_strength_changed().await, point, name))
            };
            let Some((mut strengths, point, name)) = point else {
                out.send_replace(None);
                tokio::select! {
                    Some(_) = points.next() => continue,
                    Some(_) = devices.next() => continue 'devices,
                    else => bail!("the bus is closed"),
                }
            };
            loop {
                let strength = point.strength().await?;
                let internet = internet(manager.connectivity().await?);
                out.send_if_modified(|link| {
                    let shown = link.as_ref().filter(|l| l.name == name);
                    let next = Some(Link {
                        name: name.clone(),
                        bars: bars(strength, shown.map_or(0, |l| l.bars)),
                        internet,
                    });
                    let changed = *link != next;
                    *link = next;
                    changed
                });
                tokio::select! {
                    Some(_) = strengths.next() => {}
                    Some(_) = ways.next() => {}
                    Some(_) = points.next() => break,
                    Some(_) = devices.next() => continue 'devices,
                    else => bail!("the bus is closed"),
                }
            }
        }
    }
}

/// Listens while the display is lit. Each scan tells new strengths, and
/// nobody sees them in the dark.
pub async fn follow(
    system: crate::services::SystemBus,
    mut lit: watch::Receiver<bool>,
    out: watch::Sender<Option<Link>>,
) {
    while lit.wait_for(|lit| *lit).await.is_ok() {
        let watching = async {
            loop {
                if let Err(e) = observe(&system, &out).await {
                    tracing::debug!(%e, "no word from NetworkManager");
                }
                out.send_replace(None);
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        };
        let dark = async { lit.wait_for(|lit| !*lit).await.is_ok() };
        if !futures_lite::future::or(dark, watching).await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bars_do_not_flicker_at_a_step() {
        for (strength, expected) in [(0, 1), (30, 1), (40, 2), (60, 3), (70, 4), (100, 4)] {
            assert_eq!(bars(strength, 0), expected, "{strength}");
        }
        assert_eq!(bars(48, 3), 3);
        assert_eq!(bars(52, 2), 2);
        assert_eq!(bars(46, 3), 2);
        assert_eq!(bars(54, 2), 3);
        assert_eq!(bars(90, 1), 4);
    }

    #[test]
    fn only_a_login_page_and_a_dead_end_are_no_internet() {
        assert!(internet(0) && internet(1) && internet(4));
        assert!(!internet(2) && !internet(3));
    }
}
