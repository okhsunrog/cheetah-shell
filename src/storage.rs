//! What takes the room on the disk, for Settings. Counting some hundred thousand
//! files takes a while, so a thread of low priority does it, once an hour at most
//! and only for somebody who looks. The result outlives the shell.
use crate::shell_ui::{
    Language, Preferences, Section, ShellUi, StorageFolder, StorageKind, StoragePart, StorageUi,
};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use smithay::reexports::rustix::{fs::statvfs, process::setpriority_process};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, Metadata},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::Duration,
};

const SYSTEM: &str = "/nix/store";
const ANDROID: &str = "/var/lib/droidloom";
const FRESH: Duration = Duration::from_secs(3600);
/// How far below the home a large folder can be named.
const DEPTH: usize = 3;
const FOLDERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Space {
    total: u64,
    free: u64,
    /// There is a directory of Android's, readable or not.
    android: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Counted {
    system: u64,
    home: u64,
    /// None if its files belong to somebody else.
    android: Option<u64>,
    /// Largest first, relative to the home.
    folders: Vec<(String, u64)>,
    /// Seconds since 1970.
    at: i64,
}

impl Counted {
    fn fresh(&self, now: i64) -> bool {
        (0..FRESH.as_secs() as i64).contains(&(now - self.at))
    }
}

fn space() -> Option<Space> {
    let disk = statvfs("/").ok()?;
    Some(Space {
        total: disk.f_blocks * disk.f_frsize,
        free: disk.f_bavail * disk.f_frsize,
        android: Path::new(ANDROID).exists(),
    })
}

#[derive(Default)]
struct Sum {
    bytes: u64,
    /// Something could not be read.
    denied: bool,
    /// By path below the root, down to `DEPTH`.
    folders: HashMap<PathBuf, u64>,
}

/// The blocks of all files below `root` that are on its disk. A file with
/// several names counts once.
fn sum(root: &Path, depth: usize) -> Sum {
    let mut sum = Sum::default();
    let Ok(top) = fs::symlink_metadata(root) else {
        sum.denied = true;
        return sum;
    };
    let mut seen = HashSet::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(folder) = todo.pop() {
        let Ok(entries) = fs::read_dir(root.join(&folder)) else {
            sum.denied = true;
            continue;
        };
        let mut bytes = 0;
        let mut add = |meta: &Metadata| {
            if meta.is_dir() || meta.nlink() == 1 || seen.insert(meta.ino()) {
                bytes += meta.blocks() * 512;
            }
        };
        for entry in entries.flatten() {
            // Not through links: this is what the entry itself takes.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.dev() != top.dev() {
                continue;
            }
            add(&meta);
            if meta.is_dir() {
                todo.push(folder.join(entry.file_name()));
            }
        }
        sum.bytes += bytes;
        let named = folder.ancestors().filter(|p| !p.as_os_str().is_empty());
        for path in named.filter(|p| p.components().count() <= depth) {
            *sum.folders.entry(path.to_owned()).or_default() += bytes;
        }
    }
    sum
}

/// The largest folders directly in the home. One that is little more than a
/// folder in it gives its place to that: `.local/share/Steam` says more than
/// `.local`.
fn largest(folders: &HashMap<PathBuf, u64>) -> Vec<(String, u64)> {
    let within = |parent: &Path| {
        let children = folders.iter().filter(|(p, _)| p.parent() == Some(parent));
        let mut children: Vec<_> = children.map(|(p, n)| (p.clone(), *n)).collect();
        children.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        children
    };
    let mut top = within(Path::new(""));
    top.truncate(FOLDERS);
    for entry in &mut top {
        while let Some(child) = within(&entry.0).into_iter().next()
            && child.1 * 10 >= entry.1 * 8
        {
            *entry = child;
        }
    }
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    top.into_iter()
        .filter(|(_, n)| *n >= 1_000_000)
        .map(|(p, n)| (p.to_string_lossy().into_owned(), n))
        .collect()
}

fn count(home: Option<PathBuf>) -> Counted {
    // On Linux this is the thread alone, and the disk follows it.
    let _ = setpriority_process(None, 19);
    let disk = |path: &Path| fs::metadata(path).map(|meta| meta.dev()).ok();
    // The bar is that of one disk. A home on another has only its folders here.
    let here = |path: &Path| disk(path) == disk(Path::new("/"));
    let home = home.unwrap_or_default();
    let files = sum(&home, DEPTH);
    let android = sum(Path::new(ANDROID), 0);
    Counted {
        system: sum(Path::new(SYSTEM), 0).bytes,
        home: if here(&home) { files.bytes } else { 0 },
        android: (!android.denied).then_some(android.bytes),
        folders: largest(&files.folders),
        at: chrono::Utc::now().timestamp(),
    }
}

fn cache() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("cheetah-shell/storage.json"))
}

fn remembered() -> Option<Counted> {
    serde_json::from_slice(&fs::read(cache()?).ok()?).ok()
}

fn remember(counted: &Counted) -> anyhow::Result<()> {
    if let Some(path) = cache() {
        fs::create_dir_all(path.parent().expect("in a directory"))?;
        fs::write(path, serde_json::to_vec(counted)?)?;
    }
    Ok(())
}

/// Decimal units, as disks are sold.
fn size(bytes: u64, russian: bool) -> String {
    let (value, unit, digits) = match bytes {
        0..1_000_000_000 => (bytes as f64 / 1e6, ["MB", "МБ"], 0),
        1_000_000_000..100_000_000_000 => (bytes as f64 / 1e9, ["GB", "ГБ"], 1),
        _ => (bytes as f64 / 1e9, ["GB", "ГБ"], 0),
    };
    let mut number = format!("{value:.digits$}");
    if russian {
        number = number.replace('.', ",");
    }
    format!("{number} {}", unit[usize::from(russian)])
}

/// The bar from left to right. What nobody has counted is in "other", the
/// reserve of the file system too.
fn parts(space: Space, counted: Option<&Counted>) -> Vec<(StorageKind, u64)> {
    let used = space.total.saturating_sub(space.free);
    let mut parts = Vec::new();
    let mut known = 0;
    if let Some(c) = counted {
        parts.push((StorageKind::System, c.system));
        parts.push((StorageKind::Files, c.home));
        if let Some(android) = c.android.filter(|_| space.android) {
            parts.push((StorageKind::Android, android));
        }
        known = parts.iter().map(|(_, n)| n).sum();
    }
    let hidden = space.android && counted.is_some_and(|c| c.android.is_none());
    parts.push((
        match counted {
            None => StorageKind::Used,
            Some(_) if hidden => StorageKind::OtherAndAndroid,
            Some(_) => StorageKind::Other,
        },
        used.saturating_sub(known),
    ));
    parts.push((StorageKind::Free, space.free));
    parts.retain(|(_, bytes)| *bytes > 0);
    parts
}

#[derive(Default)]
pub struct Controller {
    section: Option<Section>,
    space: Option<Receiver<(Option<Space>, Option<Counted>)>>,
    count: Option<Receiver<Counted>>,
    counted: Option<Counted>,
}

impl Controller {
    pub fn count(&mut self, services: &crate::services::Services) {
        if self.count.is_some() {
            return;
        }
        self.count = Some(services.request(|_| async {
            let (done, result) = tokio::sync::oneshot::channel();
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let thread = std::thread::Builder::new().name("storage".into());
            let started = thread.spawn(move || {
                let counted = count(home);
                if let Err(e) = remember(&counted) {
                    tracing::warn!(%e, "remember the sizes of the storage");
                }
                let _ = done.send(counted);
            });
            if let Err(e) = started {
                tracing::warn!(%e, "count the storage");
            }
            result.await.unwrap_or_default()
        }));
    }

    /// Whether the page has to be painted again.
    pub fn update(
        &mut self,
        services: &crate::services::Services,
        ui: &ShellUi,
        visible: bool,
    ) -> bool {
        let state = ui.bar.global::<StorageUi>();
        let section = ui.bar.global::<Preferences>().get_section();
        let section =
            Some(section).filter(|s| visible && matches!(s, Section::Main | Section::Storage));
        let entered = section != self.section && section.is_some();
        self.section = section;
        let mut dirty = false;
        if let Some(Ok(counted)) = self.count.as_ref().map(Receiver::try_recv) {
            self.count = None;
            self.counted = Some(counted);
            dirty = true;
        }
        if entered || dirty {
            // The first time also what the last session has counted.
            let read = self.counted.is_none();
            self.space = Some(services.request(move |_| async move {
                let look = move || (space(), if read { remembered() } else { None });
                tokio::task::spawn_blocking(look).await.unwrap_or_default()
            }));
        }
        if let Some(Ok((space, remembered))) = self.space.as_ref().map(Receiver::try_recv) {
            self.space = None;
            self.counted = self.counted.take().or(remembered);
            let now = chrono::Utc::now().timestamp();
            let stale = self.counted.as_ref().is_none_or(|c| !c.fresh(now));
            if section == Some(Section::Storage) && stale {
                self.count(services);
            }
            if let Some(space) = space {
                self.show(&state, space, ui.locale == Language::Russian);
            }
            dirty = true;
        }
        dirty |= state.get_counting() != self.count.is_some();
        state.set_counting(self.count.is_some());
        dirty
    }

    fn show(&self, state: &StorageUi<'_>, space: Space, russian: bool) {
        state.set_free(size(space.free, russian).into());
        state.set_total(size(space.total, russian).into());
        let mut start = 0.;
        let parts: Vec<_> = parts(space, self.counted.as_ref())
            .into_iter()
            .map(|(kind, bytes)| {
                let share = bytes as f32 / space.total.max(1) as f32;
                start += share;
                StoragePart {
                    kind,
                    size: size(bytes, russian).into(),
                    start: start - share,
                    share,
                }
            })
            .collect();
        state.set_parts(parts.as_slice().into());
        let folders = self.counted.iter().flat_map(|c| &c.folders);
        let folders: Vec<_> = folders
            .map(|(name, bytes)| StorageFolder {
                name: name.into(),
                size: size(*bytes, russian).into(),
            })
            .collect();
        state.set_folders(folders.as_slice().into());
        let at = self.counted.as_ref().and_then(|c| {
            let time = chrono::DateTime::from_timestamp(c.at, 0)?;
            let local = time.with_timezone(&chrono::Local);
            Some(local.format("%d.%m, %H:%M").to_string())
        });
        state.set_counted(at.unwrap_or_default().into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_blocks_once_and_stays_on_its_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b/c/d")).unwrap();
        fs::write(root.join("a/b/c/d/file"), vec![1; 300_000]).unwrap();
        fs::hard_link(root.join("a/b/c/d/file"), root.join("a/again")).unwrap();
        // A link to a large thing is not that thing.
        std::os::unix::fs::symlink("/", root.join("everything")).unwrap();
        let blocks = |path: &str| fs::symlink_metadata(root.join(path)).unwrap().blocks() * 512;
        let sum = sum(root, 2);
        let folders: u64 = ["a", "a/b", "a/b/c", "a/b/c/d"].map(blocks).iter().sum();
        let whole = folders + blocks("a/again") + blocks("everything");
        assert!(!sum.denied);
        assert_eq!(sum.bytes, whole);
        // Named down to the second level, with everything below them.
        assert_eq!(sum.folders.len(), 2);
        assert!(sum.folders[Path::new("a")] >= sum.folders[Path::new("a/b")]);
        assert!(super::sum(&root.join("missing"), 0).denied);
    }

    #[test]
    fn a_folder_gives_its_place_to_the_one_that_fills_it() {
        let folders: HashMap<_, _> = [
            (".local", 100),
            (".local/share", 98),
            (".local/share/Steam", 90),
            (".local/share/fonts", 8),
            ("Pictures", 70),
            ("Pictures/2025", 35),
            ("Pictures/2026", 35),
            ("tiny", 0),
        ]
        .map(|(p, mb)| (PathBuf::from(p), mb * 1_000_000))
        .into();
        let names: Vec<_> = largest(&folders).into_iter().map(|(p, _)| p).collect();
        assert_eq!(names, [".local/share/Steam", "Pictures"]);
    }

    #[test]
    fn the_bar_adds_up_to_the_disk() {
        let space = Space {
            total: 100,
            free: 30,
            android: true,
        };
        let sum = |parts: &[(StorageKind, u64)]| parts.iter().map(|(_, n)| n).sum::<u64>();
        assert_eq!(
            parts(space, None),
            [(StorageKind::Used, 70), (StorageKind::Free, 30)]
        );
        let mut counted = Counted {
            system: 40,
            home: 10,
            ..Default::default()
        };
        let hidden = parts(space, Some(&counted));
        assert_eq!(hidden[2], (StorageKind::OtherAndAndroid, 20));
        assert_eq!(sum(&hidden), space.total);
        counted.android = Some(15);
        let shown = parts(space, Some(&counted));
        assert_eq!(
            shown[2..4],
            [(StorageKind::Android, 15), (StorageKind::Other, 5)]
        );
        assert_eq!(sum(&shown), space.total);
        // Files that have gone since they were counted.
        counted.system = 90;
        let kinds = parts(space, Some(&counted));
        assert!(kinds.iter().all(|(kind, _)| *kind != StorageKind::Other));
    }

    #[test]
    fn sizes_in_both_languages_and_the_age_of_a_count() {
        assert_eq!(size(740_400_000, false), "740 MB");
        assert_eq!(size(12_340_000_000, true), "12,3 ГБ");
        assert_eq!(size(230_400_000_000, false), "230 GB");
        let counted = Counted {
            at: 10_000,
            ..Default::default()
        };
        assert!(counted.fresh(10_000) && counted.fresh(13_599));
        // Also if the clock was wrong then.
        assert!(!counted.fresh(13_600) && !counted.fresh(9_999));
    }
}
