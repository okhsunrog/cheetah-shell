use pulsectl::controllers::{DeviceControl, SinkController};
use std::sync::mpsc::Receiver;

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager",
    gen_blocking = false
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
pub struct PlaybackOutput {
    pub key: String,
    pub name: String,
    pub active: bool,
    pub speakers: bool,
}
pub struct Sound {
    pub audible: bool,
    pub volume: f32,
    pub outputs: Vec<PlaybackOutput>,
}
pub struct Settings {
    pub radio: Option<Result<bool, anyhow::Error>>,
    pub sound: Option<Sound>,
    pub failed: bool,
}

async fn wifi(system: crate::services::SystemBus, toggle: bool) -> anyhow::Result<bool> {
    let bus = system.get().await?;
    let nm = NetworkManagerProxy::builder(&bus)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let on = nm.wireless_enabled().await?;
    if toggle {
        nm.set_wireless_enabled(!on).await?;
        return Ok(nm.wireless_enabled().await?);
    }
    Ok(on)
}
// The Pulse bridge lists the input of every WirePlumber smart filter
// as a sink. A filter is only a direct target if explicitly enabled.
// Virtual devices, headsets and unrelated DSP endpoints remain selectable.
fn selectable_output(smart: Option<&str>, targetable: Option<&str>) -> bool {
    let enabled = |s: Option<&str>| matches!(s, Some("true" | "1"));
    !enabled(smart) || enabled(targetable)
}
#[test]
fn respects_filter_targetability() {
    assert!(!selectable_output(Some("true"), None));
    assert!(!selectable_output(Some("1"), Some("false")));
    assert!(selectable_output(Some("true"), Some("true")));
    assert!(selectable_output(None, None));
    assert!(selectable_output(Some("false"), None));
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
    if sink.mute && matches!(change, Some(Toggle::Volume(1..) | Toggle::SetVolume(1..))) {
        ctl.set_device_mute_by_index(sink.index, false);
    }
    if change.is_some() {
        sink = ctl.get_default_device()?;
    }
    let outputs = ctl
        .list_devices()?
        .into_iter()
        .filter_map(|s| {
            if !selectable_output(
                s.proplist.get_str("filter.smart").as_deref(),
                s.proplist.get_str("filter.smart.targetable").as_deref(),
            ) {
                return None;
            }
            let key = s.name?;
            let speakers = key.starts_with("alsa_output.platform-")
                && s.proplist.get_str("device.profile.name").as_deref()
                    == Some("HiFi: Speaker: sink");
            Some(PlaybackOutput {
                name: s.description.unwrap_or_else(|| key.clone()),
                key,
                speakers,
                active: s.index == sink.index,
            })
        })
        .collect();
    Ok(Sound {
        audible: !sink.mute,
        volume: (sink.volume.avg().0 as f32 * 100. / 65536.).min(100.),
        outputs,
    })
}
pub fn request(services: &crate::services::Services, change: Option<Toggle>) -> Receiver<Settings> {
    services.request(|bus| async move {
        let volume_only = matches!(
            change,
            Some(Toggle::Volume(_) | Toggle::SetVolume(_) | Toggle::Sound)
        );
        let toggle_wifi = matches!(change, Some(Toggle::Wifi));
        let change_audio = change.is_some() && !toggle_wifi;
        let sound = tokio::task::spawn_blocking(move || audio(change.as_ref()));
        let radio = if volume_only {
            None
        } else {
            Some(wifi(bus, toggle_wifi).await)
        };
        let audible = sound.await.unwrap_or_else(|e| Err(e.into()));
        let failure = if toggle_wifi {
            radio.as_ref().and_then(|r| r.as_ref().err())
        } else if change_audio {
            audible.as_ref().err()
        } else {
            None
        };
        let failed = failure.is_some();
        if let Some(e) = failure {
            tracing::warn!(%e,"change setting");
        }
        Settings {
            radio,
            sound: audible.ok(),
            failed,
        }
    })
}

pub fn load_wake_screen(native: bool) -> bool {
    if !native && std::env::var_os("CHEETAH_COVER").is_some() {
        return true;
    }
    let value = crate::shell_ui::config_file("wake-screen")
        .and_then(|path| std::fs::read_to_string(path).ok());
    wake_screen_enabled(value.as_deref(), native)
}

fn wake_screen_enabled(value: Option<&str>, native: bool) -> bool {
    match value.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => native,
    }
}

#[test]
fn wake_screen_defaults_and_saved_values() {
    for native in [true, false] {
        assert_eq!(wake_screen_enabled(None, native), native);
        assert_eq!(wake_screen_enabled(Some("bad"), native), native);
        assert!(!wake_screen_enabled(Some("0\n"), native));
        assert!(wake_screen_enabled(Some("1\n"), native));
    }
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
