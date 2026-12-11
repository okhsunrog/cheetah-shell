use std::{
    process::Command,
    sync::mpsc::{self, Receiver},
};
#[derive(Clone, Copy)]
pub enum Toggle {
    Wifi,
    Sound,
}
pub struct Settings {
    pub radio: Option<bool>,
    pub audible: Option<bool>,
    pub error: String,
}
fn read(tool: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(tool)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
pub fn request(change: Option<Toggle>) -> Receiver<Settings> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let radio = || match read("nmcli", &["-w", "2", "radio", "wifi"]).as_deref() {
            Some("enabled") => Some(true),
            Some("disabled") => Some(false),
            _ => None,
        };
        let audio = || {
            read("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]).map(|s| !s.contains("[MUTED]"))
        };
        let ok = match change {
            None => true,
            Some(Toggle::Wifi) => radio().is_some_and(|on| {
                read(
                    "nmcli",
                    &["-w", "2", "radio", "wifi", if on { "off" } else { "on" }],
                )
                .is_some()
            }),
            Some(Toggle::Sound) => {
                read("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]).is_some()
            }
        };
        let _ = tx.send(Settings {
            radio: radio(),
            audible: audio(),
            error: if ok {
                String::new()
            } else {
                "Не удалось изменить настройку".into()
            },
        });
    });
    rx
}
