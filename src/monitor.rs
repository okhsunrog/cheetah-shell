//! Event-driven inputs for the shell. The frame loop only sees completed values.
use crate::{
    launcher::App,
    lifecycle::Pressure,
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
    os::fd::OwnedFd,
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
    pub pressure: Option<Pressure>,
    pub status: Option<Status>,
    pub memory: Option<(Gauge, Gauge)>,
    pub rules: Option<HashSet<String>>,
    pub apps: Option<Vec<App>>,
}

enum Update {
    Pressure(Pressure),
    Status(Status),
    Memory(Gauge, Gauge),
    Rules(HashSet<String>),
    Apps(Vec<App>),
}
type Sink = channel::Sender<Update>;

pub struct Monitor {
    awake: watch::Sender<bool>,
    overview: watch::Sender<bool>,
}

impl Monitor {
    pub fn start(
        handle: &LoopHandle<'_, ShellState>,
        services: &Services,
        native: bool,
    ) -> Result<Self> {
        let (tx, rx) = channel::channel();
        handle
            .insert_source(rx, |e, _, shell| {
                if let channel::Event::Msg(update) = e {
                    match update {
                        Update::Pressure(level) => {
                            shell.updates.pressure =
                                Some(shell.updates.pressure.map_or(level, |p| p.max(level)));
                        }
                        Update::Status(s) => shell.updates.status = Some(s),
                        Update::Memory(ram, swap) => shell.updates.memory = Some((ram, swap)),
                        Update::Rules(rules) => shell.updates.rules = Some(rules),
                        Update::Apps(apps) => shell.updates.apps = Some(apps),
                    }
                }
            })
            .map_err(|e| anyhow!("register status source: {e}"))?;
        let (awake, screen) = watch::channel(true);
        if native {
            for level in [Pressure::High, Pressure::Critical] {
                let sink = tx.clone();
                services.spawn(async move {
                    if let Err(e) = pressure_events(level, sink).await {
                        tracing::warn!(?level,%e,"memory pressure notifications unavailable");
                    }
                });
            }
        }
        let (overview, cards) = watch::channel(false);
        let dirty = Arc::new(Notify::new());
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
        let (network, link) = watch::channel(None);
        services.spawn(crate::wifi::link::follow(
            services.system_bus(),
            screen.clone(),
            network,
        ));
        services.spawn(sample_status(screen, dirty, link, tx.clone()));
        services.spawn(sample_memory(cards, tx.clone()));
        services.spawn(watch_apps(tx.clone()));
        if let Some(path) = crate::services::preferences::config_file("edge-to-edge") {
            services.spawn(watch_rules(path, tx));
        }
        Ok(Self { awake, overview })
    }
    pub fn update(&self, shell: &mut ShellState) {
        let awake = !shell.dark();
        let overview = shell.policy().view() == Some(crate::wm::View::Overview)
            && shell.drawer.position < 1.
            && shell.shade.position < 1.;
        if *self.awake.borrow() != awake {
            self.awake.send_replace(awake);
        }
        if *self.overview.borrow() != overview {
            self.overview.send_replace(overview);
        }
    }
}

/// Unprivileged PSI watches can wake on stalls that predate registration.
/// The kernel owns the sliding window. A wakeup also needs enough new
/// stall time since the previous observation to justify the requested work.
struct PressureTrigger {
    level: Pressure,
    last_us: u64,
}

impl PressureTrigger {
    fn limits(level: Pressure) -> (&'static str, u64) {
        match level {
            Pressure::High => ("some", 200_000),
            Pressure::Critical => ("full", 100_000),
        }
    }

    fn total(level: Pressure, sample: &str) -> io::Result<u64> {
        let (kind, _) = Self::limits(level);
        sample
            .lines()
            .find_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                if fields.next()? != kind {
                    return None;
                }
                fields.find_map(|field| field.strip_prefix("total=")?.parse().ok())
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing PSI memory total"))
    }

    fn arm(level: Pressure, sample: &str) -> io::Result<Self> {
        Ok(Self {
            level,
            last_us: Self::total(level, sample)?,
        })
    }

    fn request(&self) -> String {
        let (kind, threshold) = Self::limits(self.level);
        // Unprivileged triggers need a two-second window. psi_write replaces
        // the last byte with NUL, so the delimiter belongs in this write.
        format!("{kind} {threshold} 2000000\n")
    }

    fn confirm(&mut self, sample: &str) -> io::Result<bool> {
        let total = Self::total(self.level, sample)?;
        let previous = std::mem::replace(&mut self.last_us, total);
        let delta_us = total.saturating_sub(previous);
        let (_, threshold_us) = Self::limits(self.level);
        if delta_us < threshold_us {
            tracing::debug!(level=?self.level, delta_us, threshold_us, "ignored early PSI wakeup");
            return Ok(false);
        }
        Ok(true)
    }
}

/// Each descriptor has its own baseline. Read counters at registration
/// and on priority events only. There is no periodic poll on an idle phone.
async fn pressure_events(level: Pressure, tx: Sink) -> io::Result<()> {
    use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
    const PATH: &str = "/proc/pressure/memory";
    let (file, mut trigger) = tokio::task::spawn_blocking(move || {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(smithay::reexports::rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(PATH)?;
        let trigger = PressureTrigger::arm(level, &std::fs::read_to_string(PATH)?)?;
        file.write_all(trigger.request().as_bytes())?;
        io::Result::Ok((file, trigger))
    })
    .await??;
    // SAFETY: the registration owns the File and never replaces its descriptor.
    let fd = unsafe { AsyncFd::register_with_interest(file, Interest::PRIORITY) }?;
    loop {
        let mut event = fd.ready(Interest::PRIORITY).await?;
        if event.ready().is_error() || event.ready().is_read_closed() {
            return Err(io::Error::other("PSI trigger closed"));
        }
        event.clear_ready();
        if trigger.confirm(&tokio::fs::read_to_string(PATH).await?)?
            && tx.send(Update::Pressure(level)).is_err()
        {
            return Ok(());
        }
    }
}

fn until_minute(now: SystemTime) -> Duration {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    Duration::from_secs(60 - elapsed.as_secs() % 60)
        - Duration::from_nanos(elapsed.subsec_nanos().into())
}

async fn sample_status(
    mut screen: watch::Receiver<bool>,
    dirty: Arc<Notify>,
    mut network: watch::Receiver<Option<crate::wifi::link::Link>>,
    tx: Sink,
) {
    let mut previous = None;
    loop {
        // In the dark only what the kernel reports is read: a charger, a
        // percent of the battery. The clock can wait.
        let lit = *screen.borrow_and_update();
        let next = tokio::time::Instant::now() + until_minute(SystemTime::now());
        let link = network.borrow_and_update().clone();
        let Ok(value) = tokio::task::spawn_blocking(|| Status::read(link)).await else {
            break;
        };
        if previous.as_ref() != Some(&value) {
            previous = Some(value.clone());
            if tx.send(Update::Status(value)).is_err() {
                break;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep_until(next), if lit => {},
            result = screen.changed() => if result.is_err() { break; },
            _ = dirty.notified() => tokio::time::sleep(Duration::from_millis(80)).await,
            Ok(()) = network.changed() => {},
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

fn readable(fd: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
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

fn inotify() -> io::Result<OwnedFd> {
    use inotify::CreateFlags as C;
    Ok(inotify::init(C::NONBLOCK | C::CLOEXEC)?)
}

/// Watch the directory so atomic replacement and deletion also work. When it
/// is missing, watch its nearest existing ancestor. Returns that.
fn watch_dir<'a>(fd: &OwnedFd, dir: &'a Path) -> io::Result<&'a Path> {
    use inotify::WatchFlags as W;
    for dir in dir.ancestors() {
        let flags = W::CLOSE_WRITE
            | W::CREATE
            | W::MOVED_TO
            | W::MOVED_FROM
            | W::DELETE
            | W::DELETE_SELF
            | W::MOVE_SELF;
        match inotify::add_watch(fd, dir, flags) {
            Ok(_) => return Ok(dir),
            Err(rio::Errno::NOENT) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn subscribe(path: &Path) -> io::Result<(OwnedFd, Vec<u8>)> {
    use std::os::unix::ffi::OsStrExt;
    let fd = inotify()?;
    let dir = watch_dir(&fd, path.parent().ok_or(io::ErrorKind::NotFound)?)?;
    let name = path.strip_prefix(dir).unwrap().iter().next().unwrap();
    Ok((fd, name.as_bytes().to_vec()))
}

/// A package manager or droidloom writes several files. Read them once.
const SETTLE: Duration = Duration::from_millis(500);

async fn watch_apps(tx: Sink) {
    loop {
        let read = tokio::task::spawn_blocking(|| {
            let fd = inotify()?;
            for dir in App::directories() {
                if let Err(e) = watch_dir(&fd, &dir) {
                    tracing::warn!(?dir, %e, "cannot watch for applications");
                }
            }
            // After the watches, so that nothing gets lost in between.
            io::Result::Ok((fd, App::installed()))
        });
        let Ok(Ok((fd, apps))) = read.await else {
            tracing::warn!("cannot watch for applications");
            return;
        };
        if tx.send(Update::Apps(apps)).is_err() {
            return;
        }
        let Ok(watch) = readable(fd) else { return };
        if watch.readable().await.is_err() {
            return;
        }
        tokio::time::sleep(SETTLE).await;
    }
}

async fn rule_change(fd: &AsyncFd<OwnedFd>, name: &[u8]) -> io::Result<()> {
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

async fn watch_rules(path: PathBuf, tx: Sink) {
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
        changed.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_pressure_and_duplicate_wakeups_never_schedule_reclaim() {
        let sample = |some: u64, full: u64| {
            format!(
                "some avg10=0.00 avg60=0.00 avg300=0.00 total={some}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total={full}\n"
            )
        };
        // Pixel 7 Pro, linux-cheetah 7.4. Both descriptors reported
        // POLLPRI 274 ms after arming, with no growth in either counter.
        let baseline = sample(4_962_407, 1_548_595);
        let mut high = PressureTrigger::arm(Pressure::High, &baseline).unwrap();
        let mut critical = PressureTrigger::arm(Pressure::Critical, &baseline).unwrap();
        assert_eq!(high.request(), "some 200000 2000000\n");
        assert_eq!(critical.request(), "full 100000 2000000\n");
        for t in [&mut high, &mut critical] {
            assert!(!t.confirm(&baseline).unwrap());
        }
        let partial = sample(5_162_407, 1_548_599);
        assert!(high.confirm(&partial).unwrap());
        assert!(!critical.confirm(&partial).unwrap());
        let stalled = sample(5_362_406, 1_648_599);
        assert!(!high.confirm(&stalled).unwrap());
        assert!(critical.confirm(&stalled).unwrap());
        assert!(!critical.confirm(&stalled).unwrap());
    }

    #[test]
    fn first_real_pressure_event_counts_and_counter_resets_are_safe() {
        let mut trigger = PressureTrigger::arm(Pressure::Critical, "full total=200000").unwrap();
        assert!(trigger.confirm("full total=300000").unwrap());
        assert!(!trigger.confirm("full total=12").unwrap());
        assert!(
            trigger
                .confirm("some total=999999\nfull total=broken")
                .is_err()
        );
        assert!(trigger.confirm("full total=100012").unwrap());
    }

    #[tokio::test]
    #[ignore = "requires permission to register a Linux memory PSI trigger"]
    async fn psi_registration_can_sleep_without_polling() {
        let (tx, _rx) = channel::channel();
        let watcher = pressure_events(Pressure::Critical, tx);
        let result = tokio::time::timeout(Duration::from_millis(200), watcher).await;
        assert!(result.is_err(), "PSI watcher exited early: {result:?}");
    }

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
