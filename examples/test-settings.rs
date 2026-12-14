use std::collections::HashMap;
use zbus::{
    connection::Builder,
    interface,
    zvariant::{OwnedObjectPath as Path, OwnedValue, Value},
};

type Dict = HashMap<String, OwnedValue>;
type Profile = HashMap<String, Dict>;
fn path(s: &str) -> Path {
    Path::try_from(s.to_owned()).unwrap()
}

struct NetworkManager(bool);

#[interface(name = "org.freedesktop.NetworkManager")]
impl NetworkManager {
    fn get_devices(&self) -> Vec<Path> {
        vec![path("/wifi")]
    }
    fn activate_connection(&self, profile: Path, device: Path, point: Path) -> Path {
        assert_eq!(
            (profile, device, point),
            (path("/saved"), path("/wifi"), path("/known"))
        );
        println!("saved activated");
        path("/active")
    }
    fn add_and_activate_connection2(
        &self,
        settings: Profile,
        device: Path,
        point: Path,
        options: Dict,
    ) -> (Path, Path, Dict) {
        assert_eq!(device, path("/wifi"));
        assert_eq!(point, path("/secure"));
        assert_eq!(<&str>::try_from(&options["persist"]).unwrap(), "volatile");
        assert_eq!(
            <&str>::try_from(&settings["802-11-wireless-security"]["key-mgmt"]).unwrap(),
            "wpa-psk"
        );
        assert_eq!(
            <&str>::try_from(&settings["802-11-wireless-security"]["psk"]).unwrap(),
            "testwifi"
        );
        println!("new activated");
        (path("/new"), path("/active"), Dict::new())
    }
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        self.0
    }
    #[zbus(property)]
    fn set_wireless_enabled(&mut self, value: bool) {
        self.0 = value;
    }
}
struct Device;
#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl Device {
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        30
    }
    #[zbus(property)]
    fn available_connections(&self) -> Vec<Path> {
        vec![path("/saved")]
    }
}
struct Radio;
#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl Radio {
    fn request_scan(&self, _options: Dict) {}
    fn get_all_access_points(&self) -> Vec<Path> {
        vec![path("/known"), path("/secure")]
    }
    #[zbus(property)]
    fn active_access_point(&self) -> Path {
        path("/")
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
struct ProfileStore;
#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl ProfileStore {
    fn get_settings(&self) -> Profile {
        Profile::from([
            (
                "802-11-wireless".into(),
                Dict::from([(
                    "ssid".into(),
                    OwnedValue::try_from(Value::from(b"Home".to_vec())).unwrap(),
                )]),
            ),
            (
                "802-11-wireless-security".into(),
                Dict::from([(
                    "key-mgmt".into(),
                    OwnedValue::try_from(Value::from("wpa-psk")).unwrap(),
                )]),
            ),
        ])
    }
    fn save(&self) {
        println!("new saved");
    }
}
struct Active;
#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn state(&self) -> u32 {
        2
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let _bus = Builder::system()?
        .name("org.freedesktop.NetworkManager")?
        .serve_at("/org/freedesktop/NetworkManager", NetworkManager(true))?
        .serve_at("/wifi", Device)?
        .serve_at("/wifi", Radio)?
        .serve_at("/known", Point("Home", 90))?
        .serve_at("/secure", Point("Guest", 60))?
        .serve_at("/saved", ProfileStore)?
        .serve_at("/new", ProfileStore)?
        .serve_at("/active", Active)?
        .build()
        .await?;
    std::future::pending().await
}
