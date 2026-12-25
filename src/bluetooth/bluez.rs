//! BlueZ on a bus connection of our own. The agent and a search for devices
//! belong to that connection, so they end with the shell also if it crashes.
//! Signals are read in one queue: a device and its changes must stay in order.
use super::{
    Command, View,
    model::{
        ADAPTER, Ask, BATTERY, Call, DEVICE, Failure, Input, Interfaces, Model, Properties, What,
        value,
    },
};
use anyhow::{Context, Result};
use futures_lite::StreamExt as _;
use std::{collections::HashMap, time::Duration};
use tokio::sync::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    oneshot,
};
use zbus::{
    Connection, MatchRule, Message, MessageStream,
    connection::Builder,
    message::Type,
    zvariant::{ObjectPath, OwnedObjectPath, Value},
};

const BLUEZ: &str = "org.bluez";
const AGENT: &str = "/org/cheetah/BluetoothAgent";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";
/// For calls that need nothing from the radio.
const SOON: Duration = Duration::from_secs(10);

/// Sends a view whenever it differs from the last one. Returns when nobody
/// is left to send commands.
pub(super) async fn follow(mut commands: UnboundedReceiver<Command>, show: impl Fn(View) + Send) {
    let mut model = Model::default();
    while let Err(e) = serve(&mut model, &mut commands, &show).await {
        tracing::warn!(%e, "Bluetooth service");
        model.handle(Input::Gone);
        show(model.view());
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

enum Event {
    /// The bus name of BlueZ belongs to this connection now, or to nobody.
    Owner(String),
    Signal(Message),
    Input(Input),
    Closed,
}

async fn serve(
    model: &mut Model,
    commands: &mut UnboundedReceiver<Command>,
    show: &impl Fn(View),
) -> Result<()> {
    // Without the time limit of the shared connection: a pairing waits for people.
    let bus = Builder::system()?.build().await?;
    let (send, mut events) = unbounded_channel();
    bus.object_server().at(AGENT, Agent(send.clone())).await?;
    let mut stream = MessageStream::from(&bus);
    let queue = send.clone();
    // Never let the stream wait for us, a reply that we wait for may be behind it.
    tokio::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            if message.message_type() == Type::Signal && queue.send(classify(message)).is_err() {
                return;
            }
        }
        let _ = queue.send(Event::Closed);
    });
    let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
    let owners = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, BLUEZ)?
        .build();
    dbus.add_match_rule(owners).await?;
    dbus.add_match_rule(from_bluez(OBJECTS)?.build()).await?;
    // Not the players and streams, which tell a lot while music plays.
    for interface in [ADAPTER, DEVICE, BATTERY] {
        let changes = from_bluez(PROPERTIES)?.arg(0, interface)?.build();
        dbus.add_match_rule(changes).await?;
    }
    let mut owner = match dbus.get_name_owner(BLUEZ.try_into()?).await {
        Ok(name) => name.to_string(),
        Err(_) => String::new(),
    };
    let mut calls = Vec::new();
    if !owner.is_empty() {
        calls = model.handle(greet(&bus).await?);
    }
    let mut shown = View::default();
    loop {
        for call in calls {
            let (bus, send) = (bus.clone(), send.clone());
            tokio::spawn(async move {
                let result = perform(&bus, &call).await;
                let _ = send.send(Event::Input(Input::Done(call, result)));
            });
        }
        let view = model.view();
        if view != shown {
            show(view.clone());
            shown = view;
        }
        let input = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => Some(Input::Command(command)),
                None => return Ok(()),
            },
            event = events.recv() => match event.context("no events")? {
                Event::Owner(name) if name == owner => None,
                Event::Owner(name) => {
                    owner = name;
                    Some(if owner.is_empty() { Input::Gone } else { greet(&bus).await? })
                }
                Event::Signal(message) => {
                    let known = message.header().sender().is_some_and(|s| s.as_str() == owner);
                    known.then(|| parse(&message)).flatten()
                }
                Event::Input(input) => Some(input),
                Event::Closed => anyhow::bail!("the system bus is gone"),
            },
        };
        calls = input.map_or_else(Vec::new, |input| model.handle(input));
    }
}

fn from_bluez(interface: &'static str) -> zbus::Result<zbus::match_rule::Builder<'static>> {
    MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BLUEZ)?
        .interface(interface)
}

fn classify(message: Message) -> Event {
    let header = message.header();
    let from_bus = header
        .sender()
        .is_some_and(|s| s.as_str() == "org.freedesktop.DBus");
    if from_bus
        && header
            .member()
            .is_some_and(|m| m.as_str() == "NameOwnerChanged")
        && let Ok((name, _, owner)) = message.body().deserialize::<(String, String, String)>()
        && name == BLUEZ
    {
        return Event::Owner(owner);
    }
    Event::Signal(message)
}

/// A signal of BlueZ. None if it is about nothing that we follow.
pub(super) fn parse(message: &Message) -> Option<Input> {
    let header = message.header();
    let body = message.body();
    match (header.interface()?.as_str(), header.member()?.as_str()) {
        (OBJECTS, "InterfacesAdded") => {
            let (path, all): (OwnedObjectPath, Interfaces) = body.deserialize().ok()?;
            let all = ours(all);
            (!all.is_empty()).then(|| Input::Added(path.to_string(), all))
        }
        (OBJECTS, "InterfacesRemoved") => {
            let (path, names): (OwnedObjectPath, Vec<String>) = body.deserialize().ok()?;
            Some(Input::Removed(path.to_string(), names))
        }
        (PROPERTIES, "PropertiesChanged") => {
            let (interface, values, dropped): (String, Properties, Vec<String>) =
                body.deserialize().ok()?;
            Some(Input::Changed {
                path: header.path()?.to_string(),
                interface,
                values,
                dropped,
            })
        }
        _ => None,
    }
}

fn ours(mut all: Interfaces) -> Interfaces {
    all.retain(|name, _| [ADAPTER, DEVICE, BATTERY].contains(&name.as_str()));
    all
}

/// Become its agent, and read all it has. A device that wants to pair must
/// find the agent, so without one there is no Bluetooth here.
async fn greet(bus: &Connection) -> Result<Input> {
    let agent = ObjectPath::try_from(AGENT)?;
    let manager = "org.bluez.AgentManager1";
    let greeting = async {
        let root = "/org/bluez";
        // We can show numbers, compare them and enter them.
        bus.call_method(
            Some(BLUEZ),
            root,
            Some(manager),
            "RegisterAgent",
            &(&agent, "KeyboardDisplay"),
        )
        .await
        .context("register the agent")?;
        bus.call_method(
            Some(BLUEZ),
            root,
            Some(manager),
            "RequestDefaultAgent",
            &(&agent),
        )
        .await
        .context("become the default agent")?;
        let reply = bus
            .call_method(Some(BLUEZ), "/", Some(OBJECTS), "GetManagedObjects", &())
            .await?;
        let objects: HashMap<OwnedObjectPath, Interfaces> = reply.body().deserialize()?;
        anyhow::Ok(Input::Objects(
            objects
                .into_iter()
                .map(|(path, all)| (path.to_string(), ours(all)))
                .collect(),
        ))
    };
    tokio::time::timeout(SOON, greeting)
        .await
        .context("BlueZ does not answer")?
}

async fn perform(bus: &Connection, call: &Call) -> Result<(), Failure> {
    let limit = match call.what {
        // Both sides have a minute for each question.
        What::Pair => Duration::from_secs(150),
        What::Connect => Duration::from_secs(60),
        _ => SOON,
    };
    match tokio::time::timeout(limit, request(bus, call)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            tracing::info!(%e, what = ?call.what, "BlueZ refused a call");
            Err(match &e {
                zbus::Error::MethodError(name, message, _) => {
                    Failure::new(name.as_str(), message.as_deref().unwrap_or_default())
                }
                _ => Failure::new("", ""),
            })
        }
        Err(_) => Err(Failure::Fault(crate::shell_ui::BluetoothFault::Silent)),
    }
}

async fn request(bus: &Connection, call: &Call) -> zbus::Result<()> {
    let path = call.path.as_str();
    let ask = async |interface: &str, method: &str| {
        bus.call_method(Some(BLUEZ), path, Some(interface), method, &())
            .await
            .map(|_| ())
    };
    match &call.what {
        What::Discover(true) => {
            // Others see the phone just as long. BlueZ ends both with our connection.
            let filter = HashMap::from([("Discoverable", Value::from(true))]);
            bus.call_method(
                Some(BLUEZ),
                path,
                Some(ADAPTER),
                "SetDiscoveryFilter",
                &(filter,),
            )
            .await?;
            ask(ADAPTER, "StartDiscovery").await
        }
        What::Discover(false) => ask(ADAPTER, "StopDiscovery").await,
        What::Connect => ask(DEVICE, "Connect").await,
        What::Disconnect => ask(DEVICE, "Disconnect").await,
        What::Pair => ask(DEVICE, "Pair").await,
        What::CancelPairing => ask(DEVICE, "CancelPairing").await,
        What::Forget => {
            let device = ObjectPath::try_from(path)?;
            let adapter = path.rsplit_once('/').map_or("/", |(up, _)| up);
            bus.call_method(
                Some(BLUEZ),
                adapter,
                Some(ADAPTER),
                "RemoveDevice",
                &(device,),
            )
            .await
            .map(|_| ())
        }
        What::Power(_) | What::Trust(_) | What::Rename(_) => {
            let set = value(&call.what).expect("these have a value");
            bus.call_method(Some(BLUEZ), path, Some(PROPERTIES), "Set", &set)
                .await
                .map(|_| ())
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum Refusal {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

/// `org.bluez.Agent1`. The rules of the system bus let only root call it.
struct Agent(UnboundedSender<Event>);

impl Agent {
    async fn ask(&self, device: ObjectPath<'_>, ask: Ask) -> Result<String, Refusal> {
        let (reply, answer) = oneshot::channel();
        let _ = self
            .0
            .send(Event::Input(Input::Ask(device.to_string(), ask, reply)));
        answer
            .await
            .map_err(|_| Refusal::Rejected("not accepted".into()))
    }

    fn show(&self, device: ObjectPath<'_>, code: String, typed: u16) {
        let _ = self
            .0
            .send(Event::Input(Input::Show(device.to_string(), code, typed)));
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, Refusal> {
        self.ask(device, Ask::Pin).await
    }

    fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) {
        self.show(device, pincode, 0);
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, Refusal> {
        let number = self.ask(device, Ask::Number).await?;
        number
            .parse()
            .map_err(|_| Refusal::Rejected("not a number".into()))
    }

    fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        self.show(device, format!("{passkey:06}"), entered);
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), Refusal> {
        self.ask(device, Ask::Compare(passkey)).await.map(|_| ())
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), Refusal> {
        self.ask(device, Ask::Pair).await.map(|_| ())
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
    ) -> Result<(), Refusal> {
        self.ask(device, Ask::Service).await.map(|_| ())
    }

    fn cancel(&self) {
        let _ = self.0.send(Event::Input(Input::Withdrawn));
    }
}
