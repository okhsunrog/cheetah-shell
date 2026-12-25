use anyhow::Context as _;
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
    Torch,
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
/// A sound server that does not answer must not hold the radio, nor the other
/// way round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Sound,
    Radio,
}
impl Toggle {
    pub fn part(&self) -> Part {
        match self {
            Self::Sound | Self::Volume(_) | Self::SetVolume(_) | Self::Output(_) => Part::Sound,
            Self::Wifi | Self::Torch => Part::Radio,
        }
    }
}
/// What one part looks like now, after the change.
pub enum Reading {
    /// None without a sound server.
    Sound(Option<Sound>),
    /// None without NetworkManager. The lamp of the camera goes with the radio,
    /// None without one.
    Radio(Option<bool>, Option<bool>),
}
pub struct Settings {
    pub reading: Reading,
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
    let mut server = crate::pulse::Server::connect()?;
    let outputs = |server: &mut crate::pulse::Server| {
        let name = server.default_sink()?;
        let sinks = server.sinks()?;
        let active = sinks.iter().position(|s| s.name == name);
        anyhow::Ok((sinks, active.context("no default output")?))
    };
    let (mut sinks, mut active) = outputs(&mut server)?;
    let sink = &mut sinks[active];
    match change {
        Some(Toggle::Sound) => server.set_mute(sink.index, !sink.mute)?,
        Some(Toggle::Volume(steps)) => {
            for vol in sink.volume.get_mut() {
                vol.0 = (i64::from(vol.0) + i64::from(*steps) * 3277).clamp(0, 65536) as u32;
            }
            server.set_volume(sink.index, &sink.volume)?;
        }
        Some(Toggle::SetVolume(percent)) => {
            for vol in sink.volume.get_mut() {
                vol.0 = (*percent).min(100) * 65536 / 100;
            }
            server.set_volume(sink.index, &sink.volume)?;
        }
        Some(Toggle::Output(name)) => server.set_default_sink(name)?,
        _ => {}
    }
    if sink.mute && matches!(change, Some(Toggle::Volume(1..) | Toggle::SetVolume(1..))) {
        server.set_mute(sink.index, false)?;
    }
    if change.is_some() {
        (sinks, active) = outputs(&mut server)?;
    }
    let sink = &sinks[active];
    let (audible, volume, index) = (!sink.mute, sink.volume.avg().0, sink.index);
    let outputs = sinks
        .into_iter()
        .filter(|s| {
            let property = |name| s.properties.get_str(name);
            selectable_output(
                property("filter.smart").as_deref(),
                property("filter.smart.targetable").as_deref(),
            )
        })
        .map(|s| {
            let speakers = s.name.starts_with("alsa_output.platform-")
                && s.properties.get_str("device.profile.name").as_deref()
                    == Some("HiFi: Speaker: sink");
            PlaybackOutput {
                name: s.description.unwrap_or_else(|| s.name.clone()),
                key: s.name,
                speakers,
                active: s.index == index,
            }
        })
        .collect();
    Ok(Sound {
        audible,
        volume: (volume as f32 * 100. / 65536.).min(100.),
        outputs,
    })
}
pub fn request(
    services: &crate::services::Services,
    part: Part,
    change: Option<Toggle>,
) -> Receiver<Settings> {
    services.request(move |bus| async move {
        let mut failure = None;
        let reading = match part {
            Part::Sound => {
                let changes = change.is_some();
                let sound = tokio::task::spawn_blocking(move || audio(change.as_ref()))
                    .await
                    .unwrap_or_else(|e| Err(e.into()));
                Reading::Sound(match sound {
                    Ok(sound) => Some(sound),
                    Err(e) => {
                        failure = changes.then_some(e);
                        None
                    }
                })
            }
            Part::Radio => {
                if matches!(change, Some(Toggle::Torch)) {
                    failure = crate::torch::toggle().err();
                }
                let toggle = matches!(change, Some(Toggle::Wifi));
                let radio = wifi(bus, toggle).await;
                let on = radio.as_ref().ok().copied();
                if toggle {
                    failure = radio.err();
                }
                Reading::Radio(on, crate::torch::state())
            }
        };
        if let Some(e) = &failure {
            tracing::warn!(%e,"change setting");
        }
        Settings {
            reading,
            failed: failure.is_some(),
        }
    })
}

pub fn load_wake_screen(native: bool) -> bool {
    if !native && std::env::var_os("CHEETAH_COVER").is_some() {
        return true;
    }
    let value = crate::services::preferences::config_file("wake-screen")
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
    let path = crate::services::preferences::config_file("landscape-status-bar");
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .is_none_or(|value| value.trim() != "top")
}
