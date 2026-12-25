//! logind's requests to lock and unlock the session, and an optional native
//! locker. Only its authenticated Wayland owner can release a lock of its own.
//! Losing a helper never opens the session.
use crate::{
    server::Server,
    services::{self, Services, SystemBus},
    state::ShellState,
};
use anyhow::{Result, anyhow, ensure};
use futures_lite::StreamExt as _;
use smithay::reexports::calloop::{LoopHandle, channel};
use std::{
    ffi::OsStr,
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use zbus::{Proxy, zvariant::OwnedObjectPath};

const BIND_TIMEOUT: Duration = Duration::from_secs(10);

struct Running {
    _stop: oneshot::Sender<()>,
    exited: Receiver<Result<()>>,
    bind_until: Instant,
}

pub(super) struct Locker {
    path: PathBuf,
    running: Option<Running>,
    retry: Option<Instant>,
    delay: Duration,
}

enum Signal {
    Lock,
    Unlock,
}

/// `loginctl lock-session` and `unlock-session`.
pub(super) fn follow_logind(
    handle: &LoopHandle<'_, ShellState>,
    services: &Services,
) -> Result<()> {
    let (send, receive) = channel::channel();
    handle
        .insert_source(receive, |ev, _, shell| match ev {
            channel::Event::Msg(Signal::Lock) => shell.lock_requested = true,
            channel::Event::Msg(Signal::Unlock) => shell.unlock_requested = true,
            channel::Event::Closed => {}
        })
        .map_err(|e| anyhow!("register lock requests: {e}"))?;
    let system = services.system_bus();
    services.spawn(async move {
        while let Err(e) = listen(&system, &send).await {
            tracing::warn!(%e, "session lock listener disconnected");
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    Ok(())
}

impl Locker {
    pub fn new(native: bool) -> Result<Option<Self>> {
        let path = std::env::var_os("CHEETAH_LOCKER").filter(|_| native);
        let Some(path) = path.map(PathBuf::from) else {
            return Ok(None);
        };
        ensure!(
            path.is_absolute(),
            "locker must be an absolute executable path"
        );
        Ok(Some(Self::configured(path)))
    }

    fn configured(path: PathBuf) -> Self {
        Self {
            path,
            running: None,
            retry: None,
            delay: Duration::from_millis(250),
        }
    }

    pub fn timeout(&self, now: Instant, server: &Server) -> Option<Duration> {
        if !server.lock.needs_locker() {
            return None;
        }
        let due = self
            .running
            .as_ref()
            .map(|r| r.bind_until)
            .or(self.retry)
            .unwrap_or(now);
        Some(due.saturating_duration_since(now))
    }

    fn failed(&mut self, now: Instant) {
        self.running = None;
        self.retry = Some(now + self.delay);
        self.delay = (self.delay * 2).min(Duration::from_secs(15));
        tracing::warn!(retry = ?self.retry, "locker unavailable, retaining protected output");
    }

    pub fn update(
        &mut self,
        server: &mut Server,
        lost: bool,
        display: &OsStr,
        services: &Services,
    ) {
        let now = Instant::now();
        if !server.lock.held() {
            self.running = None;
            self.retry = None;
            self.delay = Duration::from_millis(250);
            return;
        }
        if lost {
            self.failed(now);
            return;
        }
        if !server.lock.needs_locker() {
            return;
        }
        if let Some(process) = &self.running {
            match process.exited.try_recv() {
                Err(TryRecvError::Empty) if now < process.bind_until => return,
                Ok(Err(e)) => tracing::warn!(%e, "locker exited"),
                _ => {}
            }
            self.failed(now);
            return;
        }
        if self.retry.is_some_and(|t| t > now) {
            return;
        }
        let command = match server.locker_command(self.path.as_os_str(), display) {
            Ok(command) => command,
            Err(e) => {
                tracing::warn!(%e, "connect locker");
                self.failed(now);
                return;
            }
        };
        let (stop, cancelled) = oneshot::channel();
        self.retry = None;
        let exited = services.request(|_| async move {
            let mut child = services::spawn_process(command, true).await?;
            tokio::select! {
                status = child.wait() => ensure!(status?.success(), "locker exited unsuccessfully"),
                _ = cancelled => { let _ = child.kill().await; }
            }
            Ok(())
        });
        self.running = Some(Running {
            _stop: stop,
            exited,
            bind_until: now + BIND_TIMEOUT,
        });
    }
}

async fn listen(system: &SystemBus, send: &channel::Sender<Signal>) -> Result<()> {
    let bus = system.get().await?;
    let service = "org.freedesktop.login1";
    let manager = Proxy::new(
        &bus,
        service,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let path: OwnedObjectPath = manager
        .call("GetSessionByPID", &(std::process::id(),))
        .await?;
    let session = Proxy::new(&bus, service, path, "org.freedesktop.login1.Session").await?;
    let mut locks = session.receive_signal("Lock").await?;
    let mut unlocks = session.receive_signal("Unlock").await?;
    let mut owners = session.receive_owner_changed().await?;
    loop {
        tokio::select! {
            _ = owners.next() => return Err(anyhow!("logind changed owner")),
            signal = locks.next() => {
                ensure!(signal.is_some(), "logind disconnected");
                if send.send(Signal::Lock).is_err() { return Ok(()); }
            }
            signal = unlocks.next() => {
                ensure!(signal.is_some(), "logind disconnected");
                if send.send(Signal::Unlock).is_err() { return Ok(()); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_back_off_and_remain_bounded() {
        let mut locker = Locker::configured("/unused".into());
        let now = Instant::now();
        for ms in [250, 500, 1000, 2000, 4000, 8000, 15000, 15000] {
            locker.failed(now);
            assert_eq!(locker.retry, Some(now + Duration::from_millis(ms)));
        }
    }

    struct Login;
    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Login {
        #[zbus(name = "GetSessionByPID")]
        fn session(&self, pid: u32) -> OwnedObjectPath {
            assert_eq!(pid, std::process::id());
            "/org/freedesktop/login1/session/test".try_into().unwrap()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires an isolated session and system bus"]
    async fn private_logind_routes_only_this_sessions_lock() -> Result<()> {
        ensure!(std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref() == Ok("1"));
        ensure!(
            std::env::var("DBUS_SYSTEM_BUS_ADDRESS")? == std::env::var("DBUS_SESSION_BUS_ADDRESS")?
        );
        let login = zbus::connection::Builder::system()?
            .name("org.freedesktop.login1")?
            .serve_at("/org/freedesktop/login1", Login)?
            .build()
            .await?;
        let (send, receive) = channel::channel();
        let system = SystemBus::default();
        let mut listener = std::pin::pin!(listen(&system, &send));
        let sent = async {
            let path = "/org/freedesktop/login1/session/test";
            let signal = |path, member| {
                login.emit_signal(
                    None::<&str>,
                    path,
                    "org.freedesktop.login1.Session",
                    member,
                    &(),
                )
            };
            // Wait for subscription without relying on fixed bus timing.
            loop {
                signal(path, "Lock").await?;
                tokio::time::sleep(Duration::from_millis(10)).await;
                if receive.try_recv().is_ok() {
                    break;
                }
            }
            let other = "/org/freedesktop/login1/session/other";
            signal(other, "Lock").await?;
            signal(other, "Unlock").await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
            // A slow bus may have delivered several of the first ones.
            while let Ok(got) = receive.try_recv() {
                assert!(matches!(got, Signal::Lock), "another session's");
            }
            signal(other, "Lock").await?;
            signal(path, "Unlock").await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(matches!(receive.try_recv(), Ok(Signal::Unlock)));
            assert!(receive.try_recv().is_err());
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            result = &mut listener => panic!("listener exited early: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(3), sent) => result??,
        }
        Ok(())
    }
}
