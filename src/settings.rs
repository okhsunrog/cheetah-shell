use pulsectl::controllers::{DeviceControl, SinkController};
use std::sync::mpsc::{self, Receiver};

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager",
    gen_async = false
)]
trait NetworkManager {
    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> zbus::Result<()>;
}

pub enum Toggle {
    Wifi,
    Sound,
    Volume(i32),
    SetVolume(u32),
    Output(String),
}
pub struct Sound {
    pub audible: bool,
    pub volume: f32,
    pub outputs: Vec<(String, String, bool)>,
}
pub struct Settings {
    pub radio: Option<Result<bool, anyhow::Error>>,
    pub sound: Option<Sound>,
    pub failed: bool,
}

fn wifi(toggle: bool) -> anyhow::Result<bool> {
    let bus = zbus::blocking::Connection::system()?;
    let nm = NetworkManagerProxy::builder(&bus)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()?;
    let on = nm.wireless_enabled()?;
    if toggle {
        nm.set_wireless_enabled(!on)?;
        return Ok(nm.wireless_enabled()?);
    }
    Ok(on)
}
fn audio(change: Option<&Toggle>) -> anyhow::Result<Sound> {
    // PipeWire's Pulse server resolves the default sink selected by WirePlumber.
    let mut ctl = SinkController::create()?;
    let mut sink = ctl.get_default_device()?;
    match change {
        Some(Toggle::Sound) => ctl.set_device_mute_by_index(sink.index, !sink.mute),
        Some(Toggle::Volume(steps)) => {
            for vol in sink.volume.get_mut() {
                vol.0 = (i64::from(vol.0) + i64::from(*steps) * 3277).clamp(0, 65536) as u32;
            }
            ctl.set_device_volume_by_index(sink.index, &sink.volume);
        }
        Some(Toggle::SetVolume(percent)) => {
            for vol in sink.volume.get_mut() {
                vol.0 = (*percent).min(100) * 65536 / 100;
            }
            ctl.set_device_volume_by_index(sink.index, &sink.volume);
        }
        Some(Toggle::Output(name)) => {
            anyhow::ensure!(ctl.set_default_device(name)?, "output unavailable")
        }
        _ => {}
    }
    if change.is_some() {
        sink = ctl.get_default_device()?;
    }
    let outputs = ctl
        .list_devices()?
        .into_iter()
        .filter_map(|s| {
            let name = s.name?;
            Some((
                name.clone(),
                s.description.unwrap_or(name),
                s.index == sink.index,
            ))
        })
        .collect();
    Ok(Sound {
        audible: !sink.mute,
        volume: (sink.volume.avg().0 as f32 * 100. / 65536.).min(100.),
        outputs,
    })
}
pub fn request(change: Option<Toggle>) -> Receiver<Settings> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let volume_only = matches!(change, Some(Toggle::Volume(_)));
        let radio = (!volume_only).then(|| wifi(matches!(change, Some(Toggle::Wifi))));
        let audible = audio(change.as_ref());
        let failure = match change {
            Some(Toggle::Wifi) => radio.as_ref().and_then(|r| r.as_ref().err()),
            Some(_) => audible.as_ref().err(),
            None => None,
        };
        let failed = failure.is_some();
        if let Some(e) = failure {
            tracing::warn!(%e,"change setting");
        }
        let _ = tx.send(Settings {
            radio,
            sound: audible.ok(),
            failed,
        });
    });
    rx
}

pub fn load_side_bar() -> bool {
    let path = crate::shell_ui::config_file("landscape-status-bar");
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .is_none_or(|value| value.trim() != "top")
}

pub fn save_side_bar(beside_camera: bool) -> anyhow::Result<()> {
    save_option(
        "landscape-status-bar",
        if beside_camera { "camera" } else { "top" },
    )
}

pub fn save_option(name: &str, value: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let path = crate::shell_ui::config_file(name)
        .ok_or_else(|| anyhow::anyhow!("missing configuration directory"))?;
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(tmp, "{value}")?;
    tmp.persist(path)?;
    Ok(())
}
