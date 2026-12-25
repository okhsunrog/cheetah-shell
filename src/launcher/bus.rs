//! The well-known name routes a request. Only the unique reply sender
//! identifies the process that actually handled it.
use super::{Intent, NEW_WINDOW};
use anyhow::{Context, Result};
use smithay::reexports::rustix::{
    event::{PollFd, PollFlags, poll},
    process::{Pid, PidfdFlags, pidfd_open},
};
use std::{
    collections::HashMap,
    os::fd::{AsFd, OwnedFd},
    path::Path,
    time::Duration,
};
use zbus::{
    Connection, Error,
    fdo::DBusProxy,
    names::{OwnedWellKnownName, UniqueName},
    zvariant::{OwnedObjectPath, Value},
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Target {
    name: OwnedWellKnownName,
    path: OwnedObjectPath,
}

/// Navigation evidence only. Never attach a D-Bus service to a resource
/// scope or infer a crash from losing a bus name.
#[derive(Debug)]
pub struct Service {
    pid: u32,
    process: OwnedFd,
}

impl Service {
    async fn from_sender(bus: &Connection, sender: &UniqueName<'_>) -> Option<Self> {
        let proxy = DBusProxy::new(bus).await.ok()?;
        let credentials = proxy
            .get_connection_credentials(sender.clone().into())
            .await
            .ok()?;
        let pid = credentials.process_id()?;
        let process = if let Some(fd) = credentials.process_fd() {
            fd.as_fd().try_clone_to_owned().ok()?
        } else {
            // Older daemons only supply the numeric PID. Pin it and check
            // that the same unique connection is still present afterwards.
            let fd = pidfd_open(Pid::from_raw(pid.try_into().ok()?)?, PidfdFlags::empty()).ok()?;
            if proxy
                .get_connection_unix_process_id(sender.clone().into())
                .await
                .ok()?
                != pid
            {
                return None;
            }
            fd
        };
        Some(Self { pid, process })
    }

    pub fn matches(&self, pid: u32) -> bool {
        if self.pid != pid {
            return false;
        }
        let mut fds = [PollFd::new(&self.process, PollFlags::IN)];
        matches!(poll(&mut fds, Some(&Default::default())), Ok(0))
    }
}

pub(super) enum Delivery {
    Unavailable,
    Accepted(Option<Service>),
}

impl Target {
    pub fn new(id: &str) -> Option<Self> {
        let name = OwnedWellKnownName::try_from(id.to_owned()).ok()?;
        let path = format!("/{}", id.replace('.', "/").replace('-', "_"));
        Some(Self {
            name,
            path: OwnedObjectPath::try_from(path).ok()?,
        })
    }

    pub async fn activate(
        &self,
        intent: Intent,
        file: Option<&Path>,
        token: &str,
    ) -> Result<Delivery> {
        let bus = match tokio::time::timeout(Duration::from_secs(1), Connection::session()).await {
            Ok(Ok(bus)) => bus,
            _ => return Ok(Delivery::Unavailable),
        };
        self.send(&bus, intent, file, token).await
    }

    async fn send(
        &self,
        bus: &Connection,
        intent: Intent,
        file: Option<&Path>,
        token: &str,
    ) -> Result<Delivery> {
        let platform = HashMap::from([("activation-token", Value::from(token))]);
        let request = async {
            let destination = Some(self.name.as_str());
            let path = self.path.as_str();
            let interface = Some("org.freedesktop.Application");
            if let Some(file) = file {
                let files = vec![crate::file_url::from_path(file)];
                return bus
                    .call_method(destination, path, interface, "Open", &(files, platform))
                    .await;
            }
            match intent {
                Intent::Activate => {
                    bus.call_method(destination, path, interface, "Activate", &(platform,))
                        .await
                }
                Intent::NewWindow => {
                    bus.call_method(
                        destination,
                        path,
                        interface,
                        "ActivateAction",
                        &(NEW_WINDOW, Vec::<Value<'_>>::new(), platform),
                    )
                    .await
                }
            }
        };
        let response = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .context("activation reply timed out")?;
        let reply = match response {
            Ok(reply) => reply,
            Err(Error::MethodError(name, ..)) if unavailable(name.as_str()) => {
                return Ok(Delivery::Unavailable);
            }
            // A lost reply, timeout, denial or application error must not
            // execute a second copy of a command that may have run already.
            Err(error) => return Err(error.into()),
        };
        let header = reply.header();
        let service = if let Some(sender) = header.sender() {
            tokio::time::timeout(
                Duration::from_millis(500),
                Service::from_sender(bus, sender),
            )
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        Ok(Delivery::Accepted(service))
    }
}

fn unavailable(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Application(std::sync::mpsc::Sender<String>);

    #[zbus::interface(name = "org.freedesktop.Application")]
    impl Application {
        fn activate_action(
            &self,
            name: &str,
            params: Vec<zbus::zvariant::OwnedValue>,
            data: HashMap<String, zbus::zvariant::OwnedValue>,
        ) -> zbus::fdo::Result<()> {
            assert_eq!(name, NEW_WINDOW);
            assert!(params.is_empty());
            self.activate(data)
        }

        fn open(
            &self,
            files: Vec<String>,
            data: HashMap<String, zbus::zvariant::OwnedValue>,
        ) -> zbus::fdo::Result<()> {
            assert_eq!(files, ["file:///a%20b.png"]);
            self.activate(data)
        }

        fn activate(
            &self,
            data: HashMap<String, zbus::zvariant::OwnedValue>,
        ) -> zbus::fdo::Result<()> {
            let token = <&str>::try_from(&data["activation-token"]).unwrap();
            self.0.send(token.to_owned()).unwrap();
            if token == "denied" {
                return Err(zbus::fdo::Error::AccessDenied("fixture".into()));
            }
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "uses a private session bus"]
    async fn activation_passes_one_token_and_pins_the_responder() -> Result<()> {
        anyhow::ensure!(std::env::var_os("CHEETAH_PRIVATE_TEST_BUS").is_some());
        let (tx, rx) = std::sync::mpsc::channel();
        let _owner = zbus::connection::Builder::session()?
            .name("org.cheetah.Test-Activation")?
            .serve_at("/org/cheetah/Test_Activation", Application(tx))?
            .build()
            .await?;
        let target = Target::new("org.cheetah.Test-Activation").unwrap();
        let Delivery::Accepted(Some(process)) =
            target.activate(Intent::Activate, None, "first").await?
        else {
            anyhow::bail!("did not identify the activation responder");
        };
        assert!(process.matches(std::process::id()));
        assert!(!process.matches(1));
        assert!(matches!(
            target.activate(Intent::NewWindow, None, "extra").await?,
            Delivery::Accepted(Some(_))
        ));
        let file = Some(Path::new("/a b.png"));
        assert!(matches!(
            target.activate(Intent::Activate, file, "file").await?,
            Delivery::Accepted(Some(_))
        ));
        assert!(
            target
                .activate(Intent::Activate, None, "denied")
                .await
                .is_err()
        );
        assert!(matches!(
            Target::new("org.cheetah.NoService")
                .unwrap()
                .activate(Intent::Activate, None, "absent")
                .await?,
            Delivery::Unavailable
        ));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            ["first", "extra", "file", "denied"]
        );
        Ok(())
    }

    #[test]
    fn derive_only_valid_application_addresses() {
        let t = Target::new("org.example.Text-Editor").unwrap();
        assert_eq!(t.name.as_str(), "org.example.Text-Editor");
        assert_eq!(t.path.as_str(), "/org/example/Text_Editor");
        for name in [
            "",
            "viewer",
            "org..Viewer",
            ":1.4",
            "org.bad/app",
            "org.7app",
        ] {
            assert!(Target::new(name).is_none(), "{name}");
        }
    }

    #[test]
    fn only_an_unavailable_activation_route_permits_exec_fallback() {
        assert!(unavailable("org.freedesktop.DBus.Error.ServiceUnknown"));
        for kind in [
            "AccessDenied",
            "Failed",
            "TimedOut",
            "NoReply",
            "Disconnected",
            "Spawn.ChildExited",
        ] {
            assert!(!unavailable(&format!("org.freedesktop.DBus.Error.{kind}")));
        }
    }
}
