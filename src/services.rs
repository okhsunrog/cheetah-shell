//! D-Bus futures run on one thread. Completion wakes calloop without a polling timer.
use crate::state::ShellState;
use anyhow::{Result, anyhow};
use smithay::reexports::calloop::{
    LoopHandle,
    ping::{self, Ping},
};
use std::{
    future::Future,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use tokio::{
    runtime::{Builder, Handle},
    sync::{Mutex, watch},
};
use zbus::Connection;

#[derive(Clone, Default)]
pub struct SystemBus(Arc<Mutex<Option<Connection>>>);

impl SystemBus {
    pub async fn get(&self) -> zbus::Result<Connection> {
        let mut slot = self.0.lock().await;
        if let Some(bus) = slot.as_ref().filter(|bus| !bus.is_closed()) {
            return Ok(bus.clone());
        }
        let bus = zbus::connection::Builder::system()?
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        *slot = Some(bus.clone());
        Ok(bus)
    }
}

pub struct Services {
    runtime: Handle,
    bus: SystemBus,
    wake: Ping,
    display: Option<watch::Sender<String>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Services {
    pub fn new(handle: &LoopHandle<'_, ShellState>) -> Result<Self> {
        let (wake, source) = ping::make_ping()?;
        handle
            .insert_source(source, |_, _, _| ())
            .map_err(|e| anyhow!("register service wakeup: {e}"))?;
        let rt = Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .thread_name("cheetah-io")
            .build()?;
        let runtime = rt.handle().clone();
        let (display, mut changes) = watch::channel(String::new());
        let worker = thread::Builder::new()
            .name("cheetah-bus".into())
            .spawn(move || {
                // Closing the only sender drains the final change before shutdown.
                // Writes are serialized. While storage is busy, keep only the latest value.
                rt.block_on(async move {
                    while changes.changed().await.is_ok() {
                        let value = changes.borrow_and_update().clone();
                        match tokio::task::spawn_blocking(move || {
                            crate::settings::save_option("display", &value)
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => tracing::warn!(%e, "save display preferences"),
                            Err(e) => tracing::warn!(%e, "display writer stopped"),
                        }
                    }
                });
                rt.shutdown_timeout(Duration::from_millis(500));
            })?;
        Ok(Self {
            runtime,
            bus: Default::default(),
            wake,
            display: Some(display),
            worker: Some(worker),
        })
    }

    pub fn system_bus(&self) -> SystemBus {
        self.bus.clone()
    }

    pub fn save_display(&self, value: String) {
        if let Some(tx) = &self.display
            && tx.send(value).is_err()
        {
            tracing::warn!("display writer unavailable");
        }
    }

    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(task);
    }

    pub fn request<T: Send + 'static, F: Future<Output = T> + Send + 'static>(
        &self,
        job: impl FnOnce(SystemBus) -> F,
    ) -> mpsc::Receiver<T> {
        let (tx, rx) = mpsc::channel();
        let wake = self.wake.clone();
        let task = self.runtime.spawn(job(self.bus.clone()));
        self.spawn(async move {
            match task.await {
                Ok(reply) => {
                    let _ = tx.send(reply);
                }
                Err(e) => tracing::warn!(%e, "service task stopped"),
            }
            drop(tx);
            wake.ping();
        });
        rx
    }
}
impl Drop for Services {
    fn drop(&mut self) {
        drop(self.display.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Even launching an executable can block on filesystem access. Register
// its child with Tokio so exit notification never depends on a frame tick.
pub async fn spawn_process(
    command: std::process::Command,
    managed: bool,
) -> Result<tokio::process::Child> {
    Ok(tokio::task::spawn_blocking(move || {
        tokio::process::Command::from(command)
            .kill_on_drop(managed)
            .spawn()
    })
    .await??)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use tokio::runtime::RuntimeFlavor;

    #[test]
    fn replies_wake_calloop_from_one_current_thread_runtime() {
        let mut events = EventLoop::try_new().unwrap();
        let mut shell = ShellState::new(false);
        let services = Services::new(&events.handle()).unwrap();
        let mut worker = None;
        for _ in 0..3 {
            let rx = services.request(|_| async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                (thread::current().id(), Handle::current().runtime_flavor())
            });
            let start = std::time::Instant::now();
            events.dispatch(Duration::from_secs(5), &mut shell).unwrap();
            let (id, flavor) = rx.try_recv().unwrap();
            assert!(start.elapsed() < Duration::from_secs(4));
            assert_ne!(id, thread::current().id());
            assert_eq!(id, *worker.get_or_insert(id));
            assert_eq!(flavor, RuntimeFlavor::CurrentThread);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires an isolated bus at DBUS_SYSTEM_BUS_ADDRESS"]
    async fn reuse_and_reconnect() {
        assert_eq!(
            std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref(),
            Ok("1")
        );
        let system = SystemBus::default();
        let (a, b) = tokio::join!(system.get(), system.get());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.unique_name(), b.unique_name());
        a.close().await.unwrap();
        b.closed().await;
        let c = system.get().await.unwrap();
        assert_ne!(b.unique_name(), c.unique_name());
        assert!(!c.is_closed());
    }
}
