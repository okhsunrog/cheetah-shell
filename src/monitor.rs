//! Event-driven inputs for the shell. The frame loop only sees completed values.
use crate::{
    services::Services,
    state::ShellState,
    status::{self, Gauge, Status},
};
use anyhow::{Result, anyhow};
use smithay::reexports::{
    calloop::{LoopHandle, channel},
    rustix::{fs::inotify, io as rio, net},
};
use std::{
    collections::HashSet,
    io,
    mem::MaybeUninit,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{Interest, unix::AsyncFd},
    sync::{Notify, watch},
};

#[derive(Default)]
pub struct Updates {
    pub status: Option<Status>,
    pub memory: Option<(Gauge, Gauge)>,
    pub rules: Option<HashSet<String>>,
}

enum Update {
    Status(Status),
    Memory(Gauge, Gauge),
    Rules(HashSet<String>),
}
type Sink = channel::Sender<Update>;

pub struct Monitor {
    awake: watch::Sender<bool>,
    overview: watch::Sender<bool>,
    edits: tokio::sync::mpsc::UnboundedSender<String>,
}

impl Monitor {
    pub fn start(handle: &LoopHandle<'_, ShellState>, services: &Services) -> Result<Self> {
        let (tx, rx) = channel::channel();
        handle
            .insert_source(rx, |e, _, shell| {
                if let channel::Event::Msg(update) = e {
                    match update {
                        Update::Status(s) => shell.updates.status = Some(s),
                        Update::Memory(ram, swap) => shell.updates.memory = Some((ram, swap)),
                        Update::Rules(rules) => shell.updates.rules = Some(rules),
                    }
                }
            })
            .map_err(|e| anyhow!("register status source: {e}"))?;
        let (awake, screen) = watch::channel(true);
        let (overview, cards) = watch::channel(false);
        let dirty = Arc::new(Notify::new());
        let (edits, edit_rx) = tokio::sync::mpsc::unbounded_channel();
        let power = dirty.clone();
        services.spawn(async move {
            if let Err(e) = power_events(power).await {
                tracing::warn!(%e, "power notifications unavailable, using minute refresh");
            }
        });
        let links = dirty.clone();
        services.spawn(async move {
            if let Err(e) = link_events(links).await {
                tracing::warn!(%e, "link notifications unavailable, using minute refresh");
            }
        });
        services.spawn(sample_status(screen, dirty, tx.clone()));
        services.spawn(sample_memory(cards, tx.clone()));
        if let Some(path) = crate::shell_ui::config_file("edge-to-edge") {
            services.spawn(watch_rules(path, edit_rx, tx));
        }
        Ok(Self {
            awake,
            overview,
            edits,
        })
    }
    pub fn update(&self, shell: &mut ShellState) {
        let awake = !shell.dark;
        let overview = awake
            && !shell.covered
            && !shell.locked
            && shell.wm.lift.in_overview()
            && shell.drawer.position < 1.
            && shell.shade.position < 1.;
        if *self.awake.borrow() != awake {
            self.awake.send_replace(awake);
        }
        if *self.overview.borrow() != overview {
            self.overview.send_replace(overview);
        }
        for id in shell.inset_edits.drain(..) {
            if self.edits.send(id).is_err() {
                tracing::warn!("edge-to-edge settings unavailable");
            }
        }
    }
}

fn until_minute(now: SystemTime) -> Duration {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    Duration::from_secs(60 - elapsed.as_secs() % 60)
        - Duration::from_nanos(elapsed.subsec_nanos().into())
}

async fn sample_status(mut screen: watch::Receiver<bool>, dirty: Arc<Notify>, tx: Sink) {
    let mut previous = None;
    loop {
        if !*screen.borrow_and_update() {
            if screen.changed().await.is_err() {
                break;
            }
            previous = None;
            continue;
        }
        let next = tokio::time::Instant::now() + until_minute(SystemTime::now());
        let Ok(value) = tokio::task::spawn_blocking(Status::read).await else {
            break;
        };
        if previous.as_ref() != Some(&value) {
            previous = Some(value.clone());
            if tx.send(Update::Status(value)).is_err() {
                break;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep_until(next) => {},
            result = screen.changed() => if result.is_err() { break; },
            _ = dirty.notified() => tokio::time::sleep(Duration::from_millis(80)).await,
        }
    }
}

async fn sample_memory(mut visible: watch::Receiver<bool>, tx: Sink) {
    while visible.wait_for(|v| *v).await.is_ok() {
        let Ok((ram, swap)) = tokio::task::spawn_blocking(status::read_memory).await else {
            break;
        };
        if !*visible.borrow() {
            continue;
        }
        if tx.send(Update::Memory(ram, swap)).is_err() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            result = visible.changed() => if result.is_err() { break; },
        }
    }
}

async fn power_events(dirty: Arc<Notify>) -> io::Result<()> {
    let socket = udev::MonitorBuilder::new()?
        .match_subsystem("power_supply")?
        .listen()?;
    // SAFETY: the monitor owns its descriptor for its entire lifetime.
    // Draining events does not close or replace the descriptor.
    let fd = unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE) }?;
    loop {
        let mut ready = fd.readable().await?;
        if ready.get_inner().iter().count() > 0 {
            dirty.notify_one();
        }
        ready.clear_ready();
    }
}

fn readable(fd: std::os::fd::OwnedFd) -> io::Result<AsyncFd<std::os::fd::OwnedFd>> {
    // SAFETY: OwnedFd is moved into the registration and never replaced.
    Ok(unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }?)
}

async fn link_events(dirty: Arc<Notify>) -> io::Result<()> {
    // NETLINK_ROUTE (protocol 0), RTMGRP_LINK. Use notifications only as
    // invalidations. Carrier state still comes from the kernel's sysfs view.
    let socket = net::socket_with(
        net::AddressFamily::NETLINK,
        net::SocketType::RAW,
        net::SocketFlags::NONBLOCK | net::SocketFlags::CLOEXEC,
        None,
    )?;
    net::bind(&socket, &net::netlink::SocketAddrNetlink::new(0, 1))?;
    let fd = readable(socket)?;
    let mut buf = [0u8; 4096];
    loop {
        let mut ready = fd.readable().await?;
        match ready.try_io(|v| rio::read(v.get_ref(), &mut buf[..]).map_err(io::Error::from)) {
            Ok(Ok(_)) => dirty.notify_one(),
            Ok(Err(e)) if e.raw_os_error() == Some(rio::Errno::NOBUFS.raw_os_error()) => {
                dirty.notify_one()
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {}
        }
    }
}

pub fn read_rules(path: &Path) -> io::Result<HashSet<String>> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    Ok(contents
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

// Watch the directory so atomic replacement and deletion also work. When
// the config directory is missing, watch its nearest existing ancestor.
fn subscribe(path: &Path) -> io::Result<(std::os::fd::OwnedFd, Vec<u8>)> {
    use inotify::{CreateFlags as C, WatchFlags as W};
    use std::os::unix::ffi::OsStrExt;
    let fd = inotify::init(C::NONBLOCK | C::CLOEXEC)?;
    for dir in path.ancestors().skip(1) {
        let flags = W::CLOSE_WRITE
            | W::CREATE
            | W::MOVED_TO
            | W::MOVED_FROM
            | W::DELETE
            | W::DELETE_SELF
            | W::MOVE_SELF;
        match inotify::add_watch(&fd, dir, flags) {
            Ok(_) => {
                let name = path.strip_prefix(dir).unwrap().iter().next().unwrap();
                return Ok((fd, name.as_bytes().to_vec()));
            }
            Err(rio::Errno::NOENT) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

async fn rule_change(fd: &AsyncFd<std::os::fd::OwnedFd>, name: &[u8]) -> io::Result<()> {
    loop {
        let mut ready = fd.readable().await?;
        let result = ready.try_io(|fd| {
            let mut buf = [MaybeUninit::uninit(); 4096];
            let mut reader = inotify::Reader::new(fd.get_ref(), &mut buf);
            loop {
                let event = reader.next().map_err(io::Error::from)?;
                if event.file_name().is_none_or(|n| n.to_bytes() == name) {
                    return Ok(());
                }
            }
        });
        if let Ok(result) = result {
            return result;
        }
    }
}

async fn watch_rules(
    path: PathBuf,
    mut edits: tokio::sync::mpsc::UnboundedReceiver<String>,
    tx: Sink,
) {
    let mut last = None;
    loop {
        let file = path.clone();
        let Ok((watch, contents)) =
            tokio::task::spawn_blocking(move || (subscribe(&file), read_rules(&file))).await
        else {
            break;
        };
        match contents {
            Ok(rules) if last.as_ref() != Some(&rules) => {
                last = Some(rules.clone());
                if tx.send(Update::Rules(rules)).is_err() {
                    break;
                }
            }
            Err(e) => tracing::warn!(%e, "read edge-to-edge rules"),
            _ => {}
        }
        let changed = async {
            let result = async {
                let (fd, name) = watch?;
                rule_change(&readable(fd)?, &name).await
            }
            .await;
            if let Err(e) = result {
                tracing::warn!(%e, "cannot watch edge-to-edge rules");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        };
        tokio::select! {
            _ = changed => {},
            edit = edits.recv() => {
                let Some(id) = edit else { break; };
                match tokio::task::spawn_blocking(move || crate::recents::toggle_inset(&id)).await {
                    Ok(Ok(())) => {},
                    Ok(Err(e)) => tracing::warn!(%e, "save navigation inset"),
                    Err(e) => tracing::warn!(%e, "navigation inset task stopped"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_is_aligned_to_wall_minutes() {
        assert_eq!(until_minute(UNIX_EPOCH), Duration::from_secs(60));
        assert_eq!(
            until_minute(UNIX_EPOCH + Duration::from_millis(119_832)),
            Duration::from_millis(168)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn watches_directory_creation_atomic_replacement_and_removal() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cheetah-shell/edge-to-edge");
        let parent = path.parent().unwrap();
        let change = async |op: &dyn Fn() -> io::Result<()>| -> io::Result<()> {
            let (fd, name) = subscribe(&path)?;
            let fd = readable(fd)?;
            op()?;
            tokio::time::timeout(Duration::from_secs(2), rule_change(&fd, &name)).await??;
            Ok(())
        };
        change(&|| std::fs::create_dir(parent)).await?;
        change(&|| {
            std::fs::write(parent.join("temporary"), " # comment\n  app1 \napp1\n")?;
            std::fs::rename(parent.join("temporary"), &path)
        })
        .await?;
        assert_eq!(read_rules(&path)?, HashSet::from(["app1".to_string()]));
        change(&|| std::fs::remove_file(&path)).await?;
        assert!(read_rules(&path)?.is_empty());
        Ok(())
    }
}
