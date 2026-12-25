//! A NetworkManager with a saved network, Home, and a new one, Guest. The
//! password of both is `testwifi`. Any other is refused like a real one is.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use zbus::{
    Connection,
    connection::Builder,
    interface,
    zvariant::{OwnedObjectPath as Path, OwnedValue, Value},
};

type Dict = HashMap<String, OwnedValue>;
type Profile = HashMap<String, Dict>;
const PASSWORD: &str = "testwifi";
fn path(s: &str) -> Path {
    Path::try_from(s.to_owned()).unwrap()
}
fn value(v: impl Into<Value<'static>>) -> OwnedValue {
    OwnedValue::try_from(v.into()).unwrap()
}

struct Net {
    radio: bool,
    /// The access point in use
    point: &'static str,
    activation: u32,
    /// Home's password, and whether Home is still known
    password: String,
    known: bool,
}
type State = Arc<Mutex<Net>>;

/// Both the device and the connection tell how it ended.
async fn finish(bus: Connection, state: State, point: &'static str, accepted: bool) {
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let (device, reason) = if accepted { (100u32, 0u32) } else { (120, 7) };
    let activation = {
        let mut net = state.lock().unwrap();
        net.point = if accepted { point } else { "/" };
        net.activation = if accepted { 2 } else { 4 };
        net.activation
    };
    let manager = "org.freedesktop.NetworkManager";
    let send = async {
        let interface = format!("{manager}.Device");
        let change = (device, 50u32, reason);
        bus.emit_signal(None::<&str>, "/wifi", interface, "StateChanged", &change)
            .await?;
        let interface = format!("{manager}.Connection.Active");
        let change = (activation, reason);
        bus.emit_signal(None::<&str>, "/active", interface, "StateChanged", &change)
            .await?;
        let radio = bus.object_server().interface::<_, Radio>("/wifi").await?;
        let emitter = radio.signal_emitter();
        radio.get().await.active_access_point_changed(emitter).await
    };
    send.await.unwrap();
}

struct NetworkManager(State);

#[interface(name = "org.freedesktop.NetworkManager")]
impl NetworkManager {
    fn get_devices(&self) -> Vec<Path> {
        vec![path("/wifi")]
    }
    #[zbus(property)]
    fn devices(&self) -> Vec<Path> {
        vec![path("/wifi")]
    }
    #[zbus(property)]
    fn connectivity(&self) -> u32 {
        4
    }
    async fn activate_connection(
        &self,
        profile: Path,
        device: Path,
        point: Path,
        #[zbus(connection)] bus: &Connection,
    ) -> Path {
        assert_eq!(
            (profile, device, point),
            (path("/saved"), path("/wifi"), path("/known"))
        );
        println!("saved activated");
        let accepted = {
            let mut net = self.0.lock().unwrap();
            net.activation = 1;
            net.password == PASSWORD
        };
        tokio::spawn(finish(bus.clone(), self.0.clone(), "/known", accepted));
        path("/active")
    }
    async fn add_and_activate_connection2(
        &self,
        settings: Profile,
        device: Path,
        point: Path,
        options: Dict,
        #[zbus(connection)] bus: &Connection,
    ) -> (Path, Path, Dict) {
        assert_eq!(device, path("/wifi"));
        assert_eq!(point, path("/secure"));
        assert_eq!(<&str>::try_from(&options["persist"]).unwrap(), "volatile");
        let security = &settings["802-11-wireless-security"];
        assert_eq!(<&str>::try_from(&security["key-mgmt"]).unwrap(), "wpa-psk");
        let accepted = <&str>::try_from(&security["psk"]).unwrap() == PASSWORD;
        println!("new activated");
        self.0.lock().unwrap().activation = 1;
        tokio::spawn(finish(bus.clone(), self.0.clone(), "/secure", accepted));
        (path("/new"), path("/active"), Dict::new())
    }
    async fn deactivate_connection(&self, active: Path, #[zbus(connection)] bus: &Connection) {
        assert_eq!(active, path("/active"));
        println!("disconnected");
        self.0.lock().unwrap().point = "/";
        let radio = bus.object_server().interface::<_, Radio>("/wifi").await;
        let radio = radio.unwrap();
        let emitter = radio.signal_emitter();
        let told = radio.get().await.active_access_point_changed(emitter).await;
        told.unwrap();
    }
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        self.0.lock().unwrap().radio
    }
    #[zbus(property)]
    fn set_wireless_enabled(&mut self, value: bool) {
        self.0.lock().unwrap().radio = value;
    }
}
struct Device(State);
#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl Device {
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        if self.0.lock().unwrap().point == "/" {
            30
        } else {
            100
        }
    }
    #[zbus(property)]
    fn available_connections(&self) -> Vec<Path> {
        let known = self.0.lock().unwrap().known;
        known.then(|| path("/saved")).into_iter().collect()
    }
    #[zbus(property)]
    fn active_connection(&self) -> Path {
        path("/active")
    }
    #[zbus(property)]
    fn ip4_config(&self) -> Path {
        path("/address")
    }
}
struct Address;
#[interface(name = "org.freedesktop.NetworkManager.IP4Config")]
impl Address {
    #[zbus(property)]
    fn address_data(&self) -> Vec<Dict> {
        vec![Dict::from([
            ("address".into(), value("192.168.1.23")),
            ("prefix".into(), value(24u32)),
        ])]
    }
}
struct Radio(State);
#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl Radio {
    fn request_scan(&self, _options: Dict) {}
    fn get_all_access_points(&self) -> Vec<Path> {
        vec![path("/known"), path("/secure")]
    }
    #[zbus(property)]
    fn active_access_point(&self) -> Path {
        path(self.0.lock().unwrap().point)
    }
    #[zbus(property)]
    fn bitrate(&self) -> u32 {
        866_700
    }
}
struct Point(&'static str, u8);
#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl Point {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        self.0.as_bytes().to_vec()
    }
    #[zbus(property)]
    fn strength(&self) -> u8 {
        self.1
    }
    #[zbus(property)]
    fn flags(&self) -> u32 {
        1
    }
    #[zbus(property)]
    fn rsn_flags(&self) -> u32 {
        0x100
    }
    #[zbus(property)]
    fn wpa_flags(&self) -> u32 {
        0
    }
}
struct ProfileStore(State);
#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl ProfileStore {
    fn get_settings(&self) -> Profile {
        Profile::from([
            (
                "802-11-wireless".into(),
                Dict::from([("ssid".into(), value(b"Home".to_vec()))]),
            ),
            (
                "802-11-wireless-security".into(),
                Dict::from([("key-mgmt".into(), value("wpa-psk"))]),
            ),
        ])
    }
    fn get_secrets(&self, setting: &str) -> Profile {
        let password = self.0.lock().unwrap().password.clone();
        let secrets = Dict::from([("psk".into(), value(password))]);
        Profile::from([(setting.to_owned(), secrets)])
    }
    fn update2(&self, settings: Profile, flags: u32, _args: Dict) -> Dict {
        let security = &settings["802-11-wireless-security"];
        let password = <&str>::try_from(&security["psk"]).unwrap();
        println!(
            "password {password} {}",
            ["", "on disk", "in memory"][flags as usize]
        );
        self.0.lock().unwrap().password = password.to_owned();
        Dict::new()
    }
    fn delete(&self) {
        println!("forgotten");
        let mut net = self.0.lock().unwrap();
        (net.known, net.point) = (false, "/");
    }
    fn save(&self) {
        println!("new saved");
    }
}
struct Active(State);
#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.0.lock().unwrap().activation
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let state = State::new(Mutex::new(Net {
        radio: true,
        point: "/",
        activation: 0,
        password: PASSWORD.into(),
        known: true,
    }));
    let _bus = Builder::system()?
        .name("org.freedesktop.NetworkManager")?
        .serve_at(
            "/org/freedesktop/NetworkManager",
            NetworkManager(state.clone()),
        )?
        .serve_at("/wifi", Device(state.clone()))?
        .serve_at("/wifi", Radio(state.clone()))?
        .serve_at("/address", Address)?
        .serve_at("/known", Point("Home", 90))?
        .serve_at("/secure", Point("Guest", 60))?
        .serve_at("/saved", ProfileStore(state.clone()))?
        .serve_at("/new", ProfileStore(state.clone()))?
        .serve_at("/active", Active(state))?
        .build()
        .await?;
    std::future::pending().await
}
