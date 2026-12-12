use zbus::{blocking::connection::Builder, interface};

struct NetworkManager(bool);

#[interface(name = "org.freedesktop.NetworkManager")]
impl NetworkManager {
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        self.0
    }
    #[zbus(property)]
    fn set_wireless_enabled(&mut self, value: bool) {
        self.0 = value;
    }
}

fn main() -> anyhow::Result<()> {
    let _bus = Builder::system()?
        .name("org.freedesktop.NetworkManager")?
        .serve_at("/org/freedesktop/NetworkManager", NetworkManager(true))?
        .build()?;
    loop {
        std::thread::park();
    }
}
