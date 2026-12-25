mod bus;
pub use bus::Service;

use crate::lifecycle::{
    RunId,
    scope::{Group, Runner},
};
use anyhow::{Context, Result};
use freedesktop_desktop_entry as desktop;
use smithay::wayland::xdg_activation::XdgActivationToken;
use std::{
    collections::HashSet,
    ffi::OsStr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError},
    time::Instant,
};

pub struct Start {
    result: Receiver<Result<Started>>,
}

#[derive(Debug)]
pub enum Started {
    Child {
        pid: u32,
        child: tokio::process::Child,
        group: Option<Group>,
    },
    Activated(Option<Service>),
}

/// Native sessions publish their display to the activation environment.
/// Nested shells have to opt in on a dedicated session bus.
#[derive(Clone, Default)]
pub struct Launcher {
    runner: Runner,
    use_bus: bool,
}

impl Launcher {
    pub fn new(native: bool) -> Self {
        Self {
            runner: Runner::new(std::env::var_os("CHEETAH_SYSTEMD_RUN").map(Into::into)),
            use_bus: std::env::var_os("CHEETAH_DBUS_ACTIVATION").map_or(native, |s| s == "1"),
        }
    }
}

impl Start {
    pub fn poll(&self) -> Result<Option<Started>> {
        match self.result.try_recv() {
            Ok(started) => started.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => anyhow::bail!("launcher worker stopped"),
        }
    }
}

pub enum Origin {
    /// Slint coordinates within the atlas.
    Tile([f32; 3]),
    /// Center of the actual published card, in work-area fractions.
    Card([f64; 2]),
}

impl Origin {
    pub fn card(frame: &crate::layout::ShellFrame, id: crate::wm::TaskId) -> Option<Self> {
        let placement = frame.placements.iter().find(|p| p.task == id)?;
        let rect = placement.bounds;
        let center = |pos: i32, len: i32, origin: i32, extent: i32| {
            ((f64::from(pos - origin) + f64::from(len) * 0.5) / f64::from(extent)).clamp(0., 1.)
        };
        Some(Self::Card([
            center(rect.loc.x, rect.size.w, frame.work.loc.x, frame.work.size.w),
            center(rect.loc.y, rect.size.h, frame.work.loc.y, frame.work.size.h),
        ]))
    }
}

/// Animation and focus intent only. Dismissing this does not abandon
/// supervision of the process or reassign its eventual reply.
pub struct Opening {
    pub run: RunId,
    pub start: Instant,
    pub origin: [f64; 2],
    pub size_dp: f64,
    phase: Phase,
}

// Re-selecting an existing run does not issue another token. Revealing
// an already chosen window can never authorize a second focus change.
enum Phase {
    Expanding(Option<XdgActivationToken>),
    Waiting(Option<XdgActivationToken>),
    Revealing(Instant),
}

impl Opening {
    pub fn new(
        source: Origin,
        run: RunId,
        grant: Option<XdgActivationToken>,
        a: crate::shell_ui::Atlas,
        drawer: f64,
        raised: i32,
    ) -> Self {
        let (origin, size_dp) = match source {
            Origin::Card(center) => (center, 42.),
            Origin::Tile(tile) => {
                let [x, y, size_dp] = tile.map(f64::from);
                let y = y * a.scale;
                let screen_y = if y >= f64::from(a.top) {
                    y - f64::from(a.top) + f64::from(a.ph - a.shelf()) * (1. - drawer)
                        - f64::from(raised)
                } else {
                    y - 208. * a.scale + f64::from(a.pins_top())
                };
                (
                    [x * a.scale / f64::from(a.pw), screen_y / f64::from(a.ph)],
                    size_dp,
                )
            }
        };
        Self {
            start: Instant::now(),
            run,
            size_dp,
            origin,
            phase: Phase::Expanding(grant),
        }
    }

    pub fn waiting(&self) -> bool {
        self.revealed_at().is_none()
    }
    pub fn expanding(&self) -> bool {
        matches!(self.phase, Phase::Expanding(_))
    }
    pub fn animating(&self) -> bool {
        !matches!(self.phase, Phase::Waiting(_))
    }
    pub fn grant(&self) -> Option<&XdgActivationToken> {
        match &self.phase {
            Phase::Expanding(grant) | Phase::Waiting(grant) => grant.as_ref(),
            Phase::Revealing(_) => None,
        }
    }
    pub fn finish_expansion(&mut self, now: Instant) -> bool {
        if let Phase::Expanding(grant) = &mut self.phase
            && now.saturating_duration_since(self.start) >= cheetah_look::LAUNCH_EXPAND
        {
            self.phase = Phase::Waiting(grant.take());
            return true;
        }
        false
    }
    pub fn reveal(&mut self, now: Instant) {
        debug_assert!(matches!(self.phase, Phase::Waiting(_)));
        self.phase = Phase::Revealing(now);
    }
    pub fn revealed_at(&self) -> Option<Instant> {
        match self.phase {
            Phase::Revealing(t) => Some(t),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intent {
    Activate,
    NewWindow,
}

const NEW_WINDOW: &str = "new-window";

pub const SETTINGS_ID: &str = "org.cheetah.Settings";
#[derive(Clone, PartialEq)]
pub struct App {
    pub name: String,
    russian_name: Option<String>,
    /// What the search looks through beside the title, in lower case.
    words: String,
    pub id: String,
    pub icon: Option<String>,
    pub startup_class: Option<String>,
    /// What an entry of droidloom starts.
    pub package: Option<String>,
    method: Method,
    new_window: Option<Method>,
}

#[derive(Clone, PartialEq)]
enum Method {
    Settings,
    Exec(Exec),
    Activate {
        target: bus::Target,
        fallback: Option<Exec>,
    },
}

impl Method {
    fn from_entry(entry: &desktop::DesktopEntry, intent: Intent) -> Option<Self> {
        if intent == Intent::NewWindow
            && (!entry
                .actions()
                .is_some_and(|names| names.contains(&NEW_WINDOW))
                || entry.action_name(NEW_WINDOW, &["en"]).is_none())
        {
            return None;
        }
        let exec = Exec::parse(entry, intent);
        if entry.dbus_activatable()
            && !entry.terminal()
            && let Some(target) = bus::Target::new(entry.id())
        {
            return Some(Self::Activate {
                target,
                fallback: exec,
            });
        }
        exec.map(Self::Exec)
    }
}

#[derive(Clone, PartialEq)]
struct Exec {
    program: String,
    args: Vec<String>,
    directory: Option<PathBuf>,
}

impl Exec {
    fn parse(entry: &desktop::DesktopEntry, intent: Intent) -> Option<Self> {
        let mut argv = match intent {
            Intent::Activate => entry.parse_exec_with_uris(&[], &["en"]),
            Intent::NewWindow => entry.parse_exec_action_with_uris(NEW_WINDOW, &[], &["en"]),
        }
        .ok()?;
        if argv.first().is_none_or(|p| p.is_empty()) {
            return None;
        }
        if entry.terminal() {
            if !executable("xdg-terminal-exec") {
                return None;
            }
            argv.insert(0, "xdg-terminal-exec".into());
        }
        Some(Self {
            program: argv.remove(0),
            args: argv,
            directory: entry
                .desktop_entry("Path")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        })
    }
}
/// The applications that open files of a type, those of the user first.
pub fn default_apps(mime: &str) -> Vec<String> {
    let folder = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let config = folder("XDG_CONFIG_HOME")
        .filter(|p| p.is_absolute())
        .or_else(|| Some(folder("HOME")?.join(".config")));
    let system = std::env::var_os("XDG_CONFIG_DIRS").unwrap_or_else(|| "/etc/xdg".into());
    let mut apps = Vec::new();
    for folder in config
        .into_iter()
        .chain(std::env::split_paths(&system))
        .chain(desktop::default_paths())
    {
        let list = std::fs::read_to_string(folder.join("mimeapps.list")).unwrap_or_default();
        for app in listed(&list, mime) {
            if !apps.iter().any(|a| a == app) {
                apps.push(app.to_owned());
            }
        }
    }
    apps
}
fn listed<'a>(list: &'a str, mime: &'a str) -> impl Iterator<Item = &'a str> {
    let mut defaults = false;
    list.lines()
        .filter_map(move |line| {
            if line.starts_with('[') {
                defaults = line.trim() == "[Default Applications]";
            }
            let (key, apps) = line.split_once('=')?;
            (defaults && key.trim() == mime).then_some(apps)
        })
        .flat_map(|apps| apps.split(';'))
        .map(str::trim)
        .filter(|app| !app.is_empty())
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
/// Names, purpose and keywords in both languages of the shell: "calc" finds
/// the calculator whatever it is called on the screen.
fn words(entry: &desktop::DesktopEntry) -> String {
    let mut words = Vec::new();
    for locales in [&["en"][..], &["ru_RU", "ru"]] {
        words.extend(entry.name(locales));
        words.extend(entry.generic_name(locales));
        words.extend(entry.keywords(locales).into_iter().flatten());
    }
    words.join("\n").to_lowercase()
}

impl App {
    pub fn title<'a>(&'a self, language: crate::shell_ui::Language, settings: &'a str) -> &'a str {
        if matches!(self.method, Method::Settings) {
            return settings;
        }
        if language == crate::shell_ui::Language::Russian {
            self.russian_name.as_deref().unwrap_or(&self.name)
        } else {
            &self.name
        }
    }

    /// What it calls itself, in the languages of the shell.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        [Some(self.name.as_str()), self.russian_name.as_deref()]
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty())
    }

    /// Whether every word of a search in lower case is somewhere in this
    /// application, and how good a hit it is: smaller is better.
    pub fn found(&self, query: &str, title: &str) -> Option<u8> {
        let title = title.to_lowercase();
        let everywhere = |w: &str| title.contains(w) || self.words.contains(w);
        if !query.split_whitespace().all(everywhere) {
            return None;
        }
        let query = query.trim();
        Some(if title.starts_with(query) {
            0
        } else if title.contains(query) {
            1
        } else {
            2
        })
    }

    /// Where their entries are, also those that do not exist yet.
    pub fn directories() -> impl Iterator<Item = PathBuf> {
        desktop::default_paths()
    }

    pub fn installed() -> Vec<Self> {
        let locales = ["en".into(), "ru".into(), "ru_RU".into()];
        let mut seen = HashSet::new();
        let mut apps = vec![Self {
            id: SETTINGS_ID.to_string(),
            name: String::new(),
            russian_name: None,
            words: String::new(),
            icon: None,
            startup_class: None,
            package: None,
            method: Method::Settings,
            new_window: None,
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
            let Some(method) = Method::from_entry(&entry, Intent::Activate) else {
                continue;
            };
            apps.push(Self {
                id: entry.id().to_owned(),
                words: words(&entry),
                russian_name: entry
                    .name(&["ru_RU", "ru"])
                    .filter(|n| n != &name)
                    .map(|n| n.into_owned()),
                name: name.into_owned(),
                icon: entry.icon().map(str::to_owned),
                startup_class: entry.startup_wm_class().map(str::to_owned),
                package: entry
                    .desktop_entry("X-Droidloom-Package")
                    .filter(|_| entry.desktop_entry("X-Droidloom-Managed") == Some("true"))
                    .map(str::to_owned),
                method,
                new_window: Method::from_entry(&entry, Intent::NewWindow),
            });
        }
        apps
    }
    #[cfg(test)]
    pub(crate) fn android(id: &str, package: &str) -> Self {
        Self {
            id: id.into(),
            name: id.into(),
            russian_name: None,
            words: String::new(),
            icon: None,
            startup_class: Some(package.into()),
            package: Some(package.into()),
            method: Method::Settings,
            new_window: None,
        }
    }
    pub fn supports_new_window(&self) -> bool {
        self.new_window.is_some()
    }

    /// `file` is what it shall open.
    pub fn launch(
        &self,
        intent: Intent,
        file: Option<PathBuf>,
        services: &crate::services::Services,
        socket: &OsStr,
        token: &str,
        launcher: Launcher,
    ) -> Start {
        let app = self.clone();
        let socket = socket.to_owned();
        let token = token.to_owned();
        let result = services
            .request(|_| async move { app.spawn(intent, file, &socket, &token, launcher).await });
        Start { result }
    }

    async fn spawn(
        &self,
        intent: Intent,
        file: Option<PathBuf>,
        socket: &OsStr,
        token: &str,
        launcher: Launcher,
    ) -> Result<Started> {
        let method = match intent {
            Intent::Activate => &self.method,
            Intent::NewWindow => self
                .new_window
                .as_ref()
                .context("new window is not declared")?,
        };
        let exec = match method {
            Method::Settings => anyhow::bail!("settings run inside the shell"),
            Method::Exec(exec) => exec,
            Method::Activate { target, fallback } => {
                if launcher.use_bus
                    && let bus::Delivery::Accepted(peer) =
                        target.activate(intent, file.as_deref(), token).await?
                {
                    return Ok(Started::Activated(peer));
                }
                fallback
                    .as_ref()
                    .context("no application activation route")?
            }
        };
        let (mut cmd, scope) = launcher.runner.command(exec.program.as_ref()).await;
        // A running desktop instance accepts launches over its profile socket,
        // even when WAYLAND_DISPLAY points to our nested compositor.
        let executable = Path::new(&exec.program).file_name().and_then(OsStr::to_str);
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
            tokio::fs::create_dir_all(&profile)
                .await
                .context("create nested application profile")?;
            let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
            profile_arg.push(profile);
            cmd.arg("--ozone-platform=wayland").arg(profile_arg);
            if self.id == "code" {
                cmd.env_remove("VSCODE_IPC_HOOK_CLI");
            }
        }
        cmd.args(&exec.args)
            .args(file)
            .env("WAYLAND_DISPLAY", socket)
            .env("XDG_ACTIVATION_TOKEN", token)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY");
        if let Some(dir) = &exec.directory {
            cmd.current_dir(dir);
        }
        let child = crate::services::spawn_process(cmd, false)
            .await
            .with_context(|| format!("launch {}", self.name))?;
        let pid = child.id().context("missing application PID")?;
        let group = match scope {
            Some(name) => Group::observe(pid, &name).await,
            None => None,
        };
        Ok(Started::Child { pid, child, group })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{services::Services, state::ShellState};
    use smithay::reexports::calloop::EventLoop;
    use std::time::Duration;

    #[test]
    fn a_search_finds_words_in_both_languages_and_titles_first() {
        let calc = App {
            words: "calculator\nкалькулятор\ncalculation;math".into(),
            ..App::android("Калькулятор", "")
        };
        let find = |q: &str| calc.found(q, &calc.name);
        assert_eq!(find("кальк"), Some(0));
        assert_eq!(find("улятор"), Some(1));
        assert_eq!(find("calc"), Some(2));
        assert_eq!(find("math calc "), Some(2));
        assert_eq!(find("math music"), None);
        assert_eq!(find(""), Some(0));
    }

    #[test]
    fn the_application_for_a_type_is_the_one_in_the_lists() {
        let list = "[Added Associations]\nimage/png=no.desktop\n\n[Default Applications]\n\
                    text/plain=edit.desktop\nimage/png = one.desktop;two.desktop;\n\
                    [Other]\nimage/png=no.desktop\n";
        let apps: Vec<_> = listed(list, "image/png").collect();
        assert_eq!(apps, ["one.desktop", "two.desktop"]);
        assert_eq!(listed(list, "image/jpeg").count(), 0);
    }

    #[test]
    fn process_launch_and_errors_arrive_as_service_events() {
        let mut events = EventLoop::try_new().unwrap();
        let services = Services::new(&events.handle()).unwrap();
        let mut shell = ShellState::new(false);
        for (program, success) in [("true", true), ("/no/such/cheetah-command", false)] {
            let app = App {
                name: "test".into(),
                id: "org.test.Launch".into(),
                startup_class: None,
                package: None,
                new_window: None,
                method: Method::Exec(Exec {
                    program: program.into(),
                    args: vec![],
                    directory: None,
                }),
                icon: None,
                russian_name: None,
                words: String::new(),
            };
            let start = app.launch(
                Intent::Activate,
                None,
                &services,
                "private-test".as_ref(),
                "test-token",
                Launcher::default(),
            );
            events.dispatch(Duration::from_secs(5), &mut shell).unwrap();
            let result = start.poll();
            assert_eq!(matches!(result, Ok(Some(_))), success, "{result:?}");
            assert!(success || result.is_err());
        }
    }
}
