use anyhow::{Context, Result};
use freedesktop_desktop_entry as desktop;
use std::{
    collections::HashSet,
    ffi::OsStr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Instant,
};

pub struct Opening {
    pub index: usize,
    pub pid: u32,
    pub start: Instant,
    pub expanded: bool,
    pub origin: [f64; 2],
    pub size_dp: f64,
    pub reveal: Option<Instant>,
}

impl Opening {
    pub fn new(
        tile: [f32; 3],
        index: usize,
        pid: u32,
        ui: &crate::shell_ui::ShellUi,
        drawer: f64,
        raised: i32,
    ) -> Self {
        let a = ui.atlas;
        let [x, y, size_dp] = tile.map(f64::from);
        let y = y * a.scale;
        let screen_y = if y >= f64::from(a.top) {
            y - f64::from(a.top) + f64::from(a.ph - a.shelf()) * (1. - drawer) - f64::from(raised)
        } else {
            y - 208. * a.scale + f64::from(a.pins_top())
        };
        Self {
            start: Instant::now(),
            expanded: false,
            index,
            pid,
            size_dp,
            origin: [x * a.scale / f64::from(a.pw), screen_y / f64::from(a.ph)],
            reveal: None,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.start + std::time::Duration::from_secs(8)
    }
    pub fn waiting(&self) -> bool {
        self.reveal.is_none()
    }
    pub fn expanding(&self) -> bool {
        self.start.elapsed() < cheetah_look::LAUNCH_EXPAND
    }
}

pub const SETTINGS_ID: &str = "org.cheetah.Settings";
pub struct App {
    pub name: String,
    russian_name: Option<String>,
    pub id: String,
    pub icon: Option<String>,
    argv: Vec<String>,
    directory: Option<PathBuf>,
}
fn executable(name: &str) -> bool {
    let check = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        return check(Path::new(name));
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|p| check(&p.join(name))))
}
impl App {
    pub fn title(&self, language: crate::shell_ui::Language) -> &str {
        if language == crate::shell_ui::Language::Russian {
            self.russian_name.as_deref().unwrap_or(&self.name)
        } else {
            &self.name
        }
    }

    pub fn installed(settings: String) -> Vec<Self> {
        let locales = ["en".into(), "ru".into(), "ru_RU".into()];
        let mut seen = HashSet::new();
        let mut apps = vec![Self {
            id: SETTINGS_ID.to_string(),
            name: settings,
            russian_name: None,
            icon: None,
            argv: vec![],
            directory: None,
        }];
        seen.insert(SETTINGS_ID.to_string());
        for entry in desktop::desktop_entries(&locales) {
            if !seen.insert(entry.id().to_owned())
                || entry.hidden()
                || entry.no_display()
                || entry.desktop_entry("Type") != Some("Application")
                || entry
                    .only_show_in()
                    .is_some_and(|d| !d.contains(&"Cheetah"))
                || entry.not_show_in().is_some_and(|d| d.contains(&"Cheetah"))
                || entry.try_exec().is_some_and(|s| !executable(s))
            {
                continue;
            }
            let Some(name) = entry.name(&["en"]) else {
                continue;
            };
            let Ok(mut argv) = entry.parse_exec_with_uris(&[], &["en"]) else {
                continue;
            };
            if argv.is_empty() {
                continue;
            }
            if entry.terminal() {
                if !executable("xdg-terminal-exec") {
                    continue;
                }
                argv.insert(0, "xdg-terminal-exec".into());
            }
            apps.push(Self {
                id: entry.id().to_owned(),
                russian_name: entry
                    .name(&["ru_RU", "ru"])
                    .filter(|n| n != &name)
                    .map(|n| n.into_owned()),
                name: name.into_owned(),
                icon: entry.icon().map(str::to_owned),
                argv,
                directory: entry
                    .desktop_entry("Path")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from),
            });
        }
        apps
    }
    pub fn launch(&self, socket: &OsStr, token: &str) -> Result<Child> {
        let mut cmd = Command::new(self.argv.first().context("missing application command")?);
        // A running desktop instance accepts launches over its profile socket,
        // even when WAYLAND_DISPLAY points to our nested compositor.
        let executable = Path::new(&self.argv[0]).file_name().and_then(OsStr::to_str);
        if matches!(
            (self.id.as_str(), executable),
            (
                "google-chrome",
                Some("google-chrome" | "google-chrome-stable")
            ) | (
                "chromium-browser" | "chromium",
                Some("chromium" | "chromium-browser")
            ) | ("code", Some("code"))
        ) {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
                .context("locate nested application profiles")?;
            let profile = data
                .join("cheetah-shell/profiles")
                .join(socket)
                .join(&self.id);
            std::fs::create_dir_all(&profile).context("create nested application profile")?;
            let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
            profile_arg.push(profile);
            cmd.arg("--ozone-platform=wayland").arg(profile_arg);
            if self.id == "code" {
                cmd.env_remove("VSCODE_IPC_HOOK_CLI");
            }
        }
        cmd.args(&self.argv[1..])
            .env("WAYLAND_DISPLAY", socket)
            .env("XDG_ACTIVATION_TOKEN", token)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY");
        if let Some(dir) = &self.directory {
            cmd.current_dir(dir);
        }
        cmd.spawn().with_context(|| format!("launch {}", self.name))
    }
}
