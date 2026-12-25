//! NetworkManager operations run outside the compositor thread.
pub mod link;
use anyhow::{Context, Result, bail, ensure};
use futures_lite::StreamExt as _;
use std::{
    collections::HashMap,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath as Path, OwnedValue, Value},
};

type Dict = HashMap<String, OwnedValue>;
type Profile = HashMap<String, Dict>;

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager",
    gen_blocking = false
)]
trait Manager {
    fn get_devices(&self) -> zbus::Result<Vec<Path>>;
    fn activate_connection(
        &self,
        connection: &Path,
        device: &Path,
        specific: &Path,
    ) -> zbus::Result<Path>;
    fn add_and_activate_connection2(
        &self,
        profile: Profile,
        device: &Path,
        specific: &Path,
        options: Dict,
    ) -> zbus::Result<(Path, Path, Dict)>;
    #[zbus(property)]
    fn devices(&self) -> zbus::Result<Vec<Path>>;
    #[zbus(property)]
    fn connectivity(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait Device {
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn available_connections(&self) -> zbus::Result<Vec<Path>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device.Wireless",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait Wireless {
    fn get_all_access_points(&self) -> zbus::Result<Vec<Path>>;
    fn request_scan(&self, options: Dict) -> zbus::Result<()>;
    #[zbus(property)]
    fn active_access_point(&self) -> zbus::Result<Path>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.AccessPoint",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait AccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<Vec<u8>>;
    #[zbus(property)]
    fn strength(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn rsn_flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn wpa_flags(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Settings.Connection",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait Saved {
    fn get_settings(&self) -> zbus::Result<Profile>;
    fn save(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait Active {
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Auth {
    Open,
    Psk,
    Sae,
    Other,
}

/// The open half of a network that has an encrypted one beside it.
const OWE_TRANSITION: u32 = 0x1000;

impl Auth {
    fn detect(flags: u32, security: u32) -> Self {
        // NM80211ApSecurityFlags. A transition AP can advertise both PSK and SAE.
        if security & 0x400 != 0 {
            Self::Sae
        } else if security & 0x100 != 0 {
            Self::Psk
        } else if flags & 1 == 0 && security & !OWE_TRANSITION == 0 {
            Self::Open
        } else {
            Self::Other
        }
    }
}

#[derive(Clone)]
pub struct Network {
    device: Path,
    ap: Path,
    ssid: Vec<u8>,
    auth: Auth,
    saved: Option<Path>,
    strength: u8,
    connected: bool,
}

impl Network {
    pub fn row(&self) -> crate::shell_ui::NetworkRow {
        use crate::shell_ui::NetworkState;
        let state = if self.connected {
            NetworkState::Connected
        } else if self.saved.is_some() {
            NetworkState::Saved
        } else {
            match self.auth {
                Auth::Open => NetworkState::Open,
                Auth::Psk => NetworkState::Psk,
                Auth::Sae => NetworkState::Sae,
                Auth::Other => NetworkState::Other,
            }
        };
        crate::shell_ui::NetworkRow {
            key: self.ap.as_str().into(),
            name: String::from_utf8_lossy(&self.ssid).as_ref().into(),
            state,
            strength: self.strength.into(),
            connected: self.connected,
            password: self.saved.is_none() && matches!(self.auth, Auth::Psk | Auth::Sae),
            supported: self.auth != Auth::Other || self.saved.is_some(),
        }
    }
}

async fn networks(bus: &Connection, scan: bool) -> Result<Vec<Network>> {
    let manager = ManagerProxy::new(bus).await?;
    let mut networks = Vec::new();
    for path in manager.get_devices().await? {
        let device = DeviceProxy::builder(bus)
            .path(path.clone())?
            .build()
            .await?;
        if device.device_type().await? != 2 {
            continue;
        }
        let wifi = WirelessProxy::builder(bus)
            .path(path.clone())?
            .build()
            .await?;
        if scan {
            // NetworkManager rate limits scans. Its cache remains usable while a scan runs.
            if let Err(e) = wifi.request_scan(Dict::new()).await {
                tracing::debug!(%e, "Wi-Fi scan deferred");
            }
        }
        let current = wifi.active_access_point().await?;
        let online = device.state().await? == 100;
        let mut known = HashMap::new();
        for profile in device.available_connections().await? {
            let saved = SavedProxy::builder(bus)
                .path(profile.clone())?
                .build()
                .await?;
            let Ok(mut settings) = saved.get_settings().await else {
                continue;
            };
            let Some(ssid) = settings
                .get_mut("802-11-wireless")
                .and_then(|d| d.remove("ssid"))
                .and_then(|v| Vec::<u8>::try_from(v).ok())
            else {
                continue;
            };
            let security = settings.get("802-11-wireless-security");
            let auth = match security
                .and_then(|s| s.get("key-mgmt"))
                .and_then(|v| <&str>::try_from(v).ok())
            {
                Some("sae") => Auth::Sae,
                Some("wpa-psk") => Auth::Psk,
                None if security.is_none() => Auth::Open,
                _ => Auth::Other,
            };
            known.insert((ssid, auth), profile);
        }
        for ap in wifi.get_all_access_points().await? {
            // A BSSID can disappear between enumeration and reading its properties.
            let read = async {
                let point = AccessPointProxy::builder(bus)
                    .path(ap.clone())?
                    .build()
                    .await?;
                Ok::<_, zbus::Error>((
                    point.ssid().await?,
                    point.strength().await?,
                    point.flags().await?,
                    point.rsn_flags().await? | point.wpa_flags().await?,
                ))
            };
            let Ok((ssid, strength, flags, security)) = read.await else {
                continue;
            };
            if ssid.is_empty() {
                continue;
            }
            let auth = Auth::detect(flags, security);
            let saved = known
                .get(&(ssid.clone(), auth))
                .or_else(|| {
                    if auth == Auth::Sae && security & 0x100 != 0 {
                        known.get(&(ssid.clone(), Auth::Psk))
                    } else {
                        None
                    }
                })
                .cloned();
            networks.push(Network {
                device: path.clone(),
                connected: online && ap == current,
                ap,
                ssid,
                auth,
                saved,
                strength,
            });
        }
    }
    networks.sort_by_key(|n| std::cmp::Reverse((n.connected, n.strength)));
    let mut seen = std::collections::HashSet::new();
    networks.retain(|n| seen.insert((n.ssid.clone(), n.auth)));
    Ok(networks)
}

fn value(v: impl Into<Value<'static>>) -> Result<OwnedValue> {
    Ok(OwnedValue::try_from(v.into())?)
}

fn profile(network: &Network, password: String) -> Result<Profile> {
    let mut profile = Profile::from([(
        "802-11-wireless".into(),
        Dict::from([("ssid".into(), value(network.ssid.clone())?)]),
    )]);
    let key = match network.auth {
        Auth::Psk => "wpa-psk",
        Auth::Sae => "sae",
        Auth::Open => return Ok(profile),
        Auth::Other => bail!("unsupported authentication"),
    };
    let valid = match network.auth {
        Auth::Sae => !password.is_empty(),
        Auth::Psk => {
            (8..=63).contains(&password.len())
                || (password.len() == 64 && password.bytes().all(|c| c.is_ascii_hexdigit()))
        }
        _ => false,
    };
    ensure!(valid, "invalid passphrase length");
    profile.insert(
        "802-11-wireless-security".into(),
        Dict::from([
            ("key-mgmt".into(), value(key)?),
            ("psk".into(), value(password)?),
        ]),
    );
    Ok(profile)
}

// Subscribe first so a transition racing the initial read cannot be lost.
async fn await_activation(connection: &ActiveProxy<'_>) -> Result<()> {
    let mut changes = connection.inner().receive_signal("StateChanged").await?;
    let mut state = connection.state().await?;
    loop {
        match state {
            2 => return Ok(()),
            3 | 4 => bail!("activation failed"),
            _ => {}
        }
        let message = changes
            .next()
            .await
            .context("active connection disappeared")?;
        let (next, _reason): (u32, u32) = message.body().deserialize()?;
        state = next;
    }
}

async fn connect(bus: &Connection, network: &Network, password: String) -> Result<()> {
    let manager = ManagerProxy::new(bus).await?;
    let (active, new_profile) = if let Some(saved) = &network.saved {
        (
            manager
                .activate_connection(saved, &network.device, &network.ap)
                .await?,
            None,
        )
    } else {
        // Persist only after the access point accepts the credentials.
        let options = Dict::from([("persist".into(), value("volatile")?)]);
        let (path, active, _) = manager
            .add_and_activate_connection2(
                profile(network, password)?,
                &network.device,
                &network.ap,
                options,
            )
            .await?;
        (active, Some(path))
    };
    let connection = ActiveProxy::builder(bus)
        .path(active)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    tokio::time::timeout(Duration::from_secs(35), await_activation(&connection))
        .await
        .context("activation timed out")??;
    if let Some(path) = new_profile {
        SavedProxy::builder(bus)
            .path(path)?
            .build()
            .await?
            .save()
            .await
            .context("save Wi-Fi profile")?;
    }
    Ok(())
}

pub enum Request {
    Scan,
    Refresh,
    Connect(Network, String),
}

fn request(services: &crate::services::Services, job: Request) -> Receiver<Result<Vec<Network>>> {
    services.request(|bus| async move {
        let bus = bus.get().await?;
        let scan = matches!(job, Request::Scan);
        if let Request::Connect(network, password) = job {
            connect(&bus, &network, password).await?;
        }
        networks(&bus, scan).await
    })
}

#[derive(Default)]
pub struct Controller {
    available: Vec<Network>,
    result: Option<Receiver<Result<Vec<Network>>>>,
    connecting: bool,
    refresh: Option<Instant>,
    visible: bool,
}

use crate::shell_ui::WifiNotice;

impl Controller {
    pub fn scan(
        &mut self,
        services: &crate::services::Services,
        prefs: &crate::shell_ui::Preferences<'_>,
    ) {
        if self.result.is_none() {
            prefs.set_notice(WifiNotice::Scanning);
            self.result = Some(request(services, Request::Scan));
            self.refresh = Some(Instant::now() + Duration::from_secs(3));
        }
    }

    pub fn join(
        &mut self,
        services: &crate::services::Services,
        prefs: &crate::shell_ui::Preferences<'_>,
        key: String,
        password: String,
    ) {
        if self.connecting {
            return;
        }
        let Some(network) = self.available.iter().find(|n| n.ap.as_str() == key) else {
            prefs.set_notice(WifiNotice::Missing);
            return;
        };
        prefs.set_notice(WifiNotice::Connecting);
        prefs.set_working(true);
        self.connecting = true;
        self.result = Some(request(
            services,
            Request::Connect(network.clone(), password),
        ));
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.result.is_some() {
            None
        } else if self.visible {
            self.refresh.map(|t| t.saturating_duration_since(now))
        } else {
            None
        }
    }

    pub fn update(
        &mut self,
        services: &crate::services::Services,
        ui: &crate::shell_ui::ShellUi,
        active: bool,
    ) -> bool {
        use crate::shell_ui::{Preferences, Section};
        use slint::ComponentHandle;
        use std::sync::mpsc::TryRecvError;
        let prefs = ui.bar.global::<Preferences>();
        let visible = active && ui.bar.get_radio() == 1 && prefs.get_section() == Section::Wifi;
        let mut dirty = false;
        if visible && !self.visible && !self.connecting {
            self.scan(services, &prefs);
            dirty = true;
        }
        self.visible = visible;
        let now = Instant::now();
        if visible && self.result.is_none() && self.refresh.is_some_and(|t| now >= t) {
            self.result = Some(request(services, Request::Refresh));
            self.refresh = Some(now + Duration::from_secs(8));
        }
        let Some(receiver) = &self.result else {
            return dirty;
        };
        let result = match receiver.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("worker disconnected")),
            Err(TryRecvError::Empty) => return dirty,
        };
        self.result = None;
        prefs.set_working(false);
        match result {
            Ok(networks) => {
                self.available = networks;
                let rows: Vec<_> = self.available.iter().map(Network::row).collect();
                prefs.set_networks(rows.as_slice().into());
                prefs.set_notice(WifiNotice::None);
            }
            Err(_) => {
                prefs.set_notice(if self.connecting {
                    WifiNotice::Failed
                } else {
                    WifiNotice::Unavailable
                });
            }
        }
        if self.connecting {
            self.refresh = Some(now + Duration::from_secs(8));
        }
        self.connecting = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_network_with_an_encrypted_twin_is_open() {
        assert_eq!(Auth::detect(0, 0), Auth::Open);
        assert_eq!(Auth::detect(0, OWE_TRANSITION), Auth::Open);
        assert_eq!(Auth::detect(0, 0x800), Auth::Other, "the twin itself");
        assert_eq!(Auth::detect(1, 0), Auth::Other, "WEP");
        assert_eq!(Auth::detect(1, 0x100 | 0x400), Auth::Sae);
        assert_eq!(Auth::detect(1, 0x188), Auth::Psk);
    }

    struct Activating(tokio::sync::mpsc::UnboundedSender<()>);
    #[zbus::interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
    impl Activating {
        #[zbus(property)]
        fn state(&self) -> u32 {
            self.0.send(()).unwrap();
            1
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires an isolated session and system bus"]
    async fn private_manager_completes_activation_by_signal_without_polling() -> Result<()> {
        ensure!(std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref() == Ok("1"));
        ensure!(
            std::env::var("DBUS_SYSTEM_BUS_ADDRESS")? == std::env::var("DBUS_SESSION_BUS_ADDRESS")?
        );
        let (tx, mut reads) = tokio::sync::mpsc::unbounded_channel();
        let server = zbus::connection::Builder::system()?
            .name("org.freedesktop.NetworkManager")?
            .serve_at("/active", Activating(tx))?
            .build()
            .await?;
        let bus = Connection::system().await?;
        let proxy = ActiveProxy::builder(&bus)
            .path("/active")?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        for next in [2u32, 4] {
            let emit = async {
                reads.recv().await.unwrap();
                server
                    .emit_signal(
                        None::<&str>,
                        "/active",
                        "org.freedesktop.NetworkManager.Connection.Active",
                        "StateChanged",
                        &(next, 0u32),
                    )
                    .await
            };
            let (result, sent) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(await_activation(&proxy), emit)
            })
            .await?;
            sent?;
            assert_eq!(next == 2, result.is_ok());
            assert!(reads.try_recv().is_err());
        }
        Ok(())
    }
}
