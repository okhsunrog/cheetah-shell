//! A BlueZ without a radio, on a private bus: for the tests, and for
//! `examples/test-bluez.rs` to look at the page.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use zbus::{
    Connection,
    connection::Builder,
    fdo,
    message::Header,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue},
};

const ROOT: &str = "/org/bluez";
const ADAPTER: &str = "/org/bluez/hci0";

/// How a device pairs.
#[derive(Clone, Copy, PartialEq)]
pub enum Way {
    /// Nothing to compare, as headphones do.
    Plain,
    Compare(u32),
    /// The number is typed on the device.
    Show(u32),
    Pin(&'static str),
    Silent,
}

#[derive(Default)]
struct State {
    agent: Option<(String, OwnedObjectPath)>,
    log: Vec<String>,
    powered: bool,
    searching: bool,
    visible: bool,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    fn note(&self, what: impl Into<String>) {
        let what = what.into();
        println!("{what}");
        self.0.lock().unwrap().log.push(what);
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    NotReady(String),
    InProgress(String),
    AuthenticationFailed(String),
    ConnectionAttemptFailed(String),
}

struct Manager(Shared);
#[zbus::interface(name = "org.bluez.AgentManager1")]
impl Manager {
    fn register_agent(
        &self,
        path: OwnedObjectPath,
        capability: String,
        #[zbus(header)] header: Header<'_>,
    ) {
        self.0.note(format!("agent {capability}"));
        let owner = header.sender().unwrap().to_string();
        self.0.0.lock().unwrap().agent = Some((owner, path));
    }
    fn request_default_agent(&self, _path: OwnedObjectPath) {
        self.0.note("default agent");
    }
}

/// Lets a script play the other side: `busctl call org.bluez /org/bluez
/// org.cheetah.FakeBluez1 Ask us dev_... RequestConfirmation`.
struct Script(Shared);
#[zbus::interface(name = "org.cheetah.FakeBluez1")]
impl Script {
    async fn ask(
        &self,
        device: String,
        method: String,
        #[zbus(connection)] bus: &Connection,
    ) -> String {
        let path = ObjectPath::try_from(format!("{ADAPTER}/{device}")).unwrap();
        let shared = &self.0;
        let answer = match method.as_str() {
            "RequestConfirmation" => call_agent(bus, shared, &method, &(path, 4711u32)).await,
            "AuthorizeService" => call_agent(bus, shared, &method, &(path, "0000110b")).await,
            "DisplayPasskey" => call_agent(bus, shared, &method, &(path, 90210u32, 2u16)).await,
            "Cancel" => call_agent(bus, shared, &method, &()).await,
            _ => call_agent(bus, shared, &method, &(path,)).await,
        };
        match answer {
            Ok(_) => "accepted".into(),
            Err(e) => e.to_string(),
        }
    }
    #[zbus(property)]
    fn log(&self) -> Vec<String> {
        self.0.0.lock().unwrap().log.clone()
    }
}

async fn call_agent<B>(
    bus: &Connection,
    shared: &Shared,
    method: &str,
    body: &B,
) -> zbus::Result<zbus::Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let agent = shared.0.lock().unwrap().agent.clone();
    let (owner, path) = agent.ok_or(zbus::Error::Failure("no agent".into()))?;
    bus.call_method(Some(owner), path, Some("org.bluez.Agent1"), method, body)
        .await
}

struct Adapter(Shared);
#[zbus::interface(name = "org.bluez.Adapter1")]
impl Adapter {
    fn set_discovery_filter(&self, filter: HashMap<String, OwnedValue>) {
        let visible = filter
            .get("Discoverable")
            .is_some_and(|v| bool::try_from(v) == Ok(true));
        self.0.0.lock().unwrap().visible = visible;
    }
    async fn start_discovery(&self, #[zbus(connection)] bus: &Connection) -> Result<(), Error> {
        {
            let mut state = self.0.0.lock().unwrap();
            if !state.powered {
                return Err(Error::NotReady("Resource Not Ready".into()));
            }
            if std::mem::replace(&mut state.searching, true) {
                return Err(Error::InProgress("Operation already in progress".into()));
            }
        }
        let visible = self.0.0.lock().unwrap().visible;
        self.0.note(format!("search on, visible {visible}"));
        let (bus, shared) = (bus.clone(), self.0.clone());
        tokio::spawn(async move {
            for device in nearby(&shared) {
                tokio::time::sleep(Duration::from_millis(150)).await;
                if !shared.0.lock().unwrap().searching {
                    return;
                }
                let _ = add(&bus, device).await;
            }
        });
        Ok(())
    }
    fn stop_discovery(&self) -> Result<(), Error> {
        if !std::mem::take(&mut self.0.0.lock().unwrap().searching) {
            return Err(Error::Failed("No discovery started".into()));
        }
        self.0.note("search off");
        Ok(())
    }
    async fn remove_device(&self, device: OwnedObjectPath, #[zbus(connection)] bus: &Connection) {
        self.0
            .note(format!("remove {}", device.rsplit('/').next().unwrap()));
        let server = bus.object_server();
        let _ = server.remove::<Battery, _>(&device).await;
        let _ = server.remove::<Device, _>(&device).await;
    }
    #[zbus(property)]
    fn alias(&self) -> &str {
        "Pixel"
    }
    #[zbus(property)]
    fn powered(&self) -> bool {
        self.0.0.lock().unwrap().powered
    }
    #[zbus(property)]
    async fn set_powered(&self, on: bool) {
        self.0.note(format!("power {on}"));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut state = self.0.0.lock().unwrap();
        state.powered = on;
        state.searching &= on;
    }
}

struct Battery(u8);
#[zbus::interface(name = "org.bluez.Battery1")]
impl Battery {
    #[zbus(property)]
    fn percentage(&self) -> u8 {
        self.0
    }
}

#[derive(Clone, Default)]
struct Link {
    paired: bool,
    connected: bool,
    trusted: bool,
    alias: String,
}

struct Device {
    shared: Shared,
    address: &'static str,
    name: &'static str,
    icon: &'static str,
    way: Way,
    link: Mutex<Link>,
}

impl Device {
    fn new(
        shared: &Shared,
        address: &'static str,
        name: &'static str,
        icon: &'static str,
        way: Way,
    ) -> Self {
        Self {
            shared: shared.clone(),
            address,
            name,
            icon,
            way,
            link: Default::default(),
        }
    }
    fn paired_before(self) -> Self {
        {
            let mut link = self.link.lock().unwrap();
            (link.paired, link.trusted) = (true, true);
        }
        self
    }
    fn dev(&self) -> String {
        format!("dev_{}", self.address.replace(':', "_"))
    }
    fn path(&self) -> String {
        format!("{ADAPTER}/{}", self.dev())
    }
}

async fn add(bus: &Connection, device: Device) -> zbus::Result<bool> {
    bus.object_server().at(device.path(), device).await
}

fn nearby(shared: &Shared) -> Vec<Device> {
    let new = |address, name, icon, way| Device::new(shared, address, name, icon, way);
    vec![
        new(
            "00:00:00:00:00:09",
            "Zed's laptop",
            "computer",
            Way::Compare(42),
        ),
        new("00:00:00:00:00:08", "", "phone", Way::Plain),
        new(
            "00:00:00:00:00:07",
            "Keychron K3",
            "input-keyboard",
            Way::Show(271828),
        ),
        new(
            "00:00:00:00:00:06",
            "Car kit",
            "audio-card",
            Way::Pin("0000"),
        ),
        new("00:00:00:00:00:05", "Buds", "audio-headset", Way::Plain),
        new(
            "00:00:00:00:00:04",
            "Living room TV",
            "video-display",
            Way::Silent,
        ),
    ]
}

#[zbus::interface(name = "org.bluez.Device1")]
impl Device {
    async fn connect(
        &self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        self.shared.note(format!("connect {}", self.dev()));
        tokio::time::sleep(Duration::from_millis(400)).await;
        if self.way == Way::Silent {
            return Err(Error::Failed("br-connection-page-timeout".into()));
        }
        self.link.lock().unwrap().connected = true;
        self.connected_changed(&emitter).await?;
        if self.icon.starts_with("audio") {
            let _ = bus.object_server().at(self.path(), Battery(80)).await;
        }
        Ok(())
    }
    async fn disconnect(
        &self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        self.shared.note(format!("disconnect {}", self.dev()));
        self.link.lock().unwrap().connected = false;
        let _ = bus.object_server().remove::<Battery, _>(self.path()).await;
        self.connected_changed(&emitter).await?;
        Ok(())
    }
    async fn pair(
        &self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        self.shared.note(format!("pair {}", self.dev()));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let path = ObjectPath::try_from(self.path()).unwrap();
        let shared = &self.shared;
        let failed = || Error::AuthenticationFailed("Authentication Failed".into());
        match self.way {
            Way::Plain => {}
            Way::Silent => return Err(Error::ConnectionAttemptFailed("Page Timeout".into())),
            Way::Compare(number) => {
                call_agent(bus, shared, "RequestConfirmation", &(path, number))
                    .await
                    .map_err(|_| failed())?;
            }
            Way::Pin(pin) => {
                let reply = call_agent(bus, shared, "RequestPinCode", &(path,))
                    .await
                    .map_err(|_| failed())?;
                if reply.body().deserialize::<String>().ok().as_deref() != Some(pin) {
                    return Err(failed());
                }
            }
            Way::Show(number) => {
                for typed in 0..=6u16 {
                    let shown = (&path, number, typed);
                    call_agent(bus, shared, "DisplayPasskey", &shown)
                        .await
                        .map_err(|_| failed())?;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        }
        self.link.lock().unwrap().paired = true;
        self.paired_changed(&emitter).await?;
        Ok(())
    }
    async fn cancel_pairing(&self) {
        self.shared.note(format!("cancel {}", self.dev()));
    }
    #[zbus(property)]
    fn address(&self) -> &str {
        self.address
    }
    /// BlueZ leaves out what it does not know.
    #[zbus(property)]
    fn name(&self) -> fdo::Result<&str> {
        let none = || fdo::Error::UnknownProperty("Name".into());
        (!self.name.is_empty())
            .then_some(self.name)
            .ok_or_else(none)
    }
    #[zbus(property)]
    fn icon(&self) -> &str {
        self.icon
    }
    #[zbus(property, name = "RSSI")]
    fn rssi(&self) -> i16 {
        -60
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.link.lock().unwrap().paired
    }
    #[zbus(property)]
    fn connected(&self) -> bool {
        self.link.lock().unwrap().connected
    }
    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.link.lock().unwrap().trusted
    }
    #[zbus(property)]
    fn set_trusted(&self, on: bool) -> fdo::Result<()> {
        self.shared.note(format!("trust {} {on}", self.dev()));
        self.link.lock().unwrap().trusted = on;
        Ok(())
    }
    #[zbus(property)]
    fn alias(&self) -> String {
        let link = self.link.lock().unwrap();
        if link.alias.is_empty() {
            self.name.into()
        } else {
            link.alias.clone()
        }
    }
    #[zbus(property)]
    fn set_alias(&self, name: String) -> fdo::Result<()> {
        self.shared.note(format!("alias {} {name}", self.dev()));
        self.link.lock().unwrap().alias = name;
        Ok(())
    }
}

/// On the bus at DBUS_SYSTEM_BUS_ADDRESS, which has to be a private one.
pub async fn serve() -> anyhow::Result<Connection> {
    anyhow::ensure!(
        std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref() == Ok("1")
            && std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").is_some(),
        "needs a private system bus"
    );
    let shared = Shared::default();
    shared.0.lock().unwrap().powered = true;
    let bus = Builder::system()?
        .serve_at("/", fdo::ObjectManager)?
        .serve_at(ROOT, Manager(shared.clone()))?
        .serve_at(ROOT, Script(shared.clone()))?
        .serve_at(ADAPTER, Adapter(shared.clone()))?
        .build()
        .await?;
    for device in [
        Device::new(
            &shared,
            "00:00:00:00:00:01",
            "WH-1000XM5",
            "audio-headset",
            Way::Plain,
        ),
        Device::new(
            &shared,
            "00:00:00:00:00:02",
            "MX Anywhere",
            "input-mouse",
            Way::Silent,
        ),
    ] {
        add(&bus, device.paired_before()).await?;
    }
    bus.request_name("org.bluez").await?;
    Ok(bus)
}
