//! One ordered writer for session preferences. Only owned values cross
//! threads. No widget handles or paths supplied by Wayland clients.
use crate::shell_ui::Language;
use anyhow::{Result, anyhow, ensure};
use smithay::reexports::calloop::ping::Ping;
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedReceiver;

pub fn directory() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
    Some(dir.join("cheetah-shell"))
}

pub fn config_file(name: &str) -> Option<PathBuf> {
    Some(directory()?.join(name))
}

pub enum Edit {
    Rotation(crate::display::RotationMode),
    TaskHistory(PathBuf, Vec<String>),
    Display(String),
    Notices(crate::notifications::Setting, bool),
    Language(Language),
    Wake(bool),
    SideBar(bool),
    Pin {
        id: String,
        installed: Arc<HashSet<String>>,
    },
    Inset(String),
    /// A number or a path.
    Wallpaper(String),
    /// A whole list of applications, by the name of its file.
    List(&'static str, BTreeSet<String>),
}
pub enum PinChange {
    Added,
    Removed,
    Full,
}
pub struct Pins {
    pub ids: Vec<String>,
    pub change: PinChange,
}
pub enum Saved {
    Rotation(crate::display::RotationMode, Result<()>),
    Language(Result<Language>),
    Wake(Result<bool>),
    SideBar(Result<bool>),
    Pins(Result<Pins>),
}

fn contents(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}
pub fn read_pins(path: &Path) -> io::Result<Vec<String>> {
    Ok(contents(path)?.lines().map(str::to_owned).take(5).collect())
}

fn replace(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.persist(dir.join(name))?;
    Ok(())
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.starts_with('#') && !id.chars().any(char::is_control)
}

// Directory locking covers the entire read/modify/rename across concurrent
// sessions. A stalled peer must not hold shutdown indefinitely.
fn lock(dir: &Path, id: &str) -> Result<File> {
    ensure!(valid_id(id), "invalid application ID");
    let file = File::open(dir)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn toggle_pin(dir: &Path, id: String, installed: &HashSet<String>) -> Result<Pins> {
    let _guard = lock(dir, &id)?;
    let mut ids = read_pins(&dir.join("home-apps"))?;
    ids.retain(|entry| installed.contains(entry));
    let change = if ids.contains(&id) {
        ids.retain(|entry| entry != &id);
        PinChange::Removed
    } else {
        if ids.len() >= 5 {
            return Ok(Pins {
                ids,
                change: PinChange::Full,
            });
        }
        ids.push(id);
        PinChange::Added
    };
    replace(dir, "home-apps", ids.join("\n").as_bytes())?;
    Ok(Pins { ids, change })
}

fn toggle_inset(dir: &Path, id: &str) -> Result<()> {
    let _guard = lock(dir, id)?;
    let old = contents(&dir.join("edge-to-edge"))?;
    let mut next = Vec::new();
    let mut found = false;
    for line in old.lines() {
        if line.trim() == id {
            found = true;
        } else {
            writeln!(next, "{line}")?;
        }
    }
    if !found {
        writeln!(next, "{id}")?;
    }
    replace(dir, "edge-to-edge", &next)
}

fn save(dir: Option<&Path>, edit: Edit) -> Option<Saved> {
    let prepare = || {
        let dir = dir.ok_or_else(|| anyhow!("missing configuration directory"))?;
        fs::create_dir_all(dir)?;
        Ok::<_, anyhow::Error>(dir)
    };
    let scalar = |name, value: &str| replace(prepare()?, name, format!("{value}\n").as_bytes());
    let flag = |value| if value { "1" } else { "0" };
    let result = match edit {
        Edit::Rotation(mode) => {
            return Some(Saved::Rotation(
                mode,
                scalar("rotation-mode", &mode.encode()),
            ));
        }
        Edit::TaskHistory(dir, ids) => crate::lifecycle::history::write(&dir, ids),
        Edit::Display(value) => scalar("display", &value),
        Edit::Notices(setting, value) => scalar(setting.file(), flag(value)),
        Edit::Inset(id) => prepare().and_then(|dir| toggle_inset(dir, &id)),
        Edit::Wallpaper(choice) => scalar(crate::wallpaper::FILE, &choice),
        Edit::List(name, ids) => {
            let ids: Vec<_> = ids.into_iter().filter(|id| valid_id(id)).collect();
            scalar(name, &ids.join("\n"))
        }
        Edit::Wake(value) => {
            return Some(Saved::Wake(
                scalar("wake-screen", flag(value)).map(|_| value),
            ));
        }
        Edit::Language(value) => {
            return Some(Saved::Language(
                scalar("language", value.code()).map(|_| value),
            ));
        }
        Edit::SideBar(value) => {
            return Some(Saved::SideBar(
                scalar("landscape-status-bar", if value { "camera" } else { "top" }).map(|_| value),
            ));
        }
        Edit::Pin { id, installed } => {
            return Some(Saved::Pins(
                prepare().and_then(|dir| toggle_pin(dir, id, &installed)),
            ));
        }
    };
    if let Err(e) = result {
        tracing::warn!(%e,"persist session preference");
    }
    None
}

pub(super) async fn write(
    dir: Option<PathBuf>,
    mut edits: UnboundedReceiver<Edit>,
    tx: mpsc::Sender<Saved>,
    wake: Ping,
) {
    loop {
        let mut batch = Vec::new();
        if edits.recv_many(&mut batch, 64).await == 0 {
            break;
        }
        let root = dir.clone();
        let tx = tx.clone();
        let wake = wake.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut work = batch.into_iter().peekable();
            while let Some(edit) = work.next() {
                if matches!(edit, Edit::Display(_)) && matches!(work.peek(), Some(Edit::Display(_)))
                {
                    continue;
                }
                if let Some(reply) = save(root.as_deref(), edit) {
                    let _ = tx.send(reply);
                    wake.ping();
                }
            }
        })
        .await;
        if let Err(e) = result {
            tracing::warn!(%e, "preference writer failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::ping::make_ping;

    #[tokio::test(flavor = "current_thread")]
    async fn queued_edits_are_ordered_and_drain_on_shutdown() -> Result<()> {
        use crate::{display::RotationMode, panel::Rotation};
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("edge-to-edge"), "# keep\nother\n")?;
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        let (tx, rx) = mpsc::channel();
        let (wake, _source) = make_ping()?;
        let pin = || Edit::Pin {
            id: "app".into(),
            installed: Arc::new(HashSet::from(["app".into()])),
        };
        for edit in [
            Edit::Display("old".into()),
            Edit::Display("new".into()),
            Edit::Wake(true),
            Edit::Wake(false),
            Edit::SideBar(false),
            Edit::Rotation(RotationMode::Fixed(Rotation::Left)),
            Edit::Rotation(RotationMode::Sensor),
            Edit::Rotation(RotationMode::Fixed(Rotation::Right)),
            pin(),
            Edit::Inset("app".into()),
            pin(),
            Edit::Inset("app".into()),
            Edit::Language(Language::Russian),
            Edit::Notices(crate::notifications::Setting::Quiet, true),
            Edit::Notices(crate::notifications::Setting::Names, false),
            Edit::List("hidden-apps", ["b".into(), "a".into(), "#c".into()].into()),
        ] {
            send.send(edit).unwrap();
        }
        drop(send);
        write(Some(root.to_owned()), receive, tx, wake).await;
        let replies: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            replies.as_slice(),
            [
                Saved::Wake(Ok(true)),
                Saved::Wake(Ok(false)),
                Saved::SideBar(Ok(false)),
                Saved::Rotation(RotationMode::Fixed(Rotation::Left), Ok(())),
                Saved::Rotation(RotationMode::Sensor, Ok(())),
                Saved::Rotation(RotationMode::Fixed(Rotation::Right), Ok(())),
                Saved::Pins(Ok(Pins {
                    change: PinChange::Added,
                    ..
                })),
                Saved::Pins(Ok(Pins {
                    change: PinChange::Removed,
                    ..
                })),
                Saved::Language(Ok(Language::Russian)),
            ]
        ));
        for (name, value) in [
            ("display", "new\n"),
            ("quiet", "1\n"),
            ("notice-names", "0\n"),
            ("language", "ru\n"),
            ("wake-screen", "0\n"),
            ("landscape-status-bar", "top\n"),
            ("rotation-mode", "90\n"),
            ("home-apps", ""),
            ("edge-to-edge", "# keep\nother\n"),
            ("hidden-apps", "a\nb\n"),
        ] {
            assert_eq!(contents(&root.join(name))?, value);
        }
        Ok(())
    }

    #[test]
    fn pin_limit_and_failures_leave_previous_contents_untouched() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("home-apps");
        let ids = (0..6).map(|id| id.to_string()).collect::<HashSet<_>>();
        let before = "0\n1\n2\n3\n4";
        fs::write(&path, before)?;
        let result = toggle_pin(dir.path(), "5".into(), &ids)?;
        assert!(matches!(result.change, PinChange::Full));
        assert!(toggle_pin(dir.path(), "a\nb".into(), &ids).is_err());
        assert!(matches!(
            save(Some(&path), Edit::Wake(false)),
            Some(Saved::Wake(Err(_)))
        ));
        assert_eq!(contents(&path)?, before);
        Ok(())
    }
}
