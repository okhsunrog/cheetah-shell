//! Follows the players on the session bus. Nothing is polled: a signal says
//! that something has changed, and one question brings all of it. While no card
//! is on the screen only the start and the end of playing count.
use super::{Command, Dict, Player, Players};
use crate::state::ShellState;
use anyhow::{Result, anyhow};
use futures_lite::StreamExt as _;
use smithay::reexports::calloop::{
    LoopHandle,
    ping::{self, Ping},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zbus::{Connection, MatchRule, Message, MessageStream, fdo::DBusProxy, message::Type};

const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// playerctl's daemon repeats one of the others.
fn is_player(name: &str) -> bool {
    name.strip_prefix(ROOT)
        .is_some_and(|rest| rest.starts_with('.') && rest != ".playerctld")
}

enum Request {
    Watch(bool),
    Send(Option<String>, Command),
}

#[derive(Default)]
struct Shared {
    players: Players,
    changed: bool,
}

pub(super) struct Bus {
    shared: Arc<Mutex<Shared>>,
    requests: UnboundedSender<Request>,
}

impl Bus {
    pub fn start(
        handle: &LoopHandle<'_, ShellState>,
        services: &crate::services::Services,
    ) -> Result<Self> {
        let (wake, source) = ping::make_ping()?;
        handle
            .insert_source(source, |_, _, _| ())
            .map_err(|e| anyhow!("register media players: {e}"))?;
        let (requests, inbox) = unbounded_channel();
        let shared = Arc::<Mutex<Shared>>::default();
        let state = shared.clone();
        services.spawn(async move {
            if let Err(e) = follow(state, inbox, wake).await {
                tracing::warn!(%e, "media players");
            }
        });
        Ok(Self { shared, requests })
    }

    /// Whether a card is on the screen.
    pub fn watch(&self, on: bool) {
        let _ = self.requests.send(Request::Watch(on));
    }

    /// Without a name the best player gets it, as it is known then.
    pub fn send(&self, name: Option<String>, command: Command) {
        let _ = self.requests.send(Request::Send(name, command));
    }

    /// The player to show, if that may have changed since the last call.
    pub fn news(&self) -> Option<Option<Player>> {
        let mut shared = self.shared.lock().unwrap();
        std::mem::take(&mut shared.changed).then(|| shared.players.best().cloned())
    }
}

struct Known {
    /// The unique name. A question to it never starts a program.
    owner: String,
    asked: bool,
    /// Something has changed since the question.
    again: bool,
}

enum Answer {
    /// What a player says of itself. None if it does not answer.
    Player(String, String, Option<Box<Player>>),
    /// It has carried out a command.
    Done(String),
}

struct Follower {
    connection: Connection,
    shared: Arc<Mutex<Shared>>,
    wake: Ping,
    known: HashMap<String, Known>,
    watched: bool,
    answers: UnboundedSender<Answer>,
}

async fn follow(
    shared: Arc<Mutex<Shared>>,
    mut requests: UnboundedReceiver<Request>,
    wake: Ping,
) -> zbus::Result<()> {
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .build()
        .await?;
    let bus = DBusProxy::new(&connection).await?;
    let rule = || MatchRule::builder().msg_type(Type::Signal);
    let owners = rule()
        .sender("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns(ROOT)?
        .build();
    let properties = rule()
        .path(PATH)?
        .interface(PROPERTIES)?
        .member("PropertiesChanged")?
        .build();
    let seeked = rule()
        .path(PATH)?
        .interface(PLAYER)?
        .member("Seeked")?
        .build();
    let mut owners = MessageStream::for_match_rule(owners, &connection, None).await?;
    let mut properties = MessageStream::for_match_rule(properties, &connection, None).await?;
    let mut seeked = MessageStream::for_match_rule(seeked, &connection, None).await?;
    let (answers, mut replies) = unbounded_channel();
    let mut follower = Follower {
        connection: connection.clone(),
        shared,
        wake,
        known: HashMap::new(),
        watched: false,
        answers,
    };
    for name in bus.list_names().await? {
        if is_player(name.as_str())
            && let Ok(owner) = bus.get_name_owner(name.as_ref()).await
        {
            follower.adopt(name.to_string(), owner.to_string());
        }
    }
    loop {
        tokio::select! {
            Some(message) = owners.next() => follower.owner_changed(&message?),
            Some(message) = properties.next() => follower.properties_changed(&message?),
            Some(message) = seeked.next() => follower.changed(&message?, false),
            Some(answer) = replies.recv() => follower.answered(answer),
            request = requests.recv() => match request {
                Some(Request::Watch(on)) => follower.watch(on),
                Some(Request::Send(name, command)) => follower.send(name, command),
                None => return Ok(()),
            },
            else => return Ok(()),
        }
    }
}

impl Follower {
    fn owner_changed(&mut self, message: &Message) {
        let body = message.body();
        let Ok((name, _, owner)) = body.deserialize::<(String, String, String)>() else {
            return;
        };
        if !is_player(&name) {
            return;
        }
        if self.known.remove(&name).is_some() {
            self.shared.lock().unwrap().players.remove(&name);
            self.publish();
        }
        if !owner.is_empty() {
            self.adopt(name, owner);
        }
    }

    fn properties_changed(&mut self, message: &Message) {
        let body = message.body();
        let Ok((interface, changed, invalid)) = body.deserialize::<(
            String,
            HashMap<&str, zbus::zvariant::Value<'_>>,
            Vec<String>,
        )>() else {
            return;
        };
        if interface == PLAYER || interface == ROOT {
            const STATUS: &str = "PlaybackStatus";
            let status = changed.contains_key(STATUS) || invalid.iter().any(|p| p == STATUS);
            self.changed(message, status);
        }
    }

    /// Who plays decides which player gets the keys. Everything else has to be
    /// known only for the card.
    fn changed(&mut self, message: &Message, important: bool) {
        if !important && !self.watched {
            return;
        }
        let header = message.header();
        let Some(sender) = header.sender() else {
            return;
        };
        let of_sender = self
            .known
            .iter()
            .filter(|(_, k)| k.owner == sender.as_str());
        for name in of_sender.map(|(n, _)| n.clone()).collect::<Vec<_>>() {
            self.ask(&name);
        }
    }

    fn adopt(&mut self, name: String, owner: String) {
        let known = Known {
            owner,
            asked: false,
            again: false,
        };
        self.known.insert(name.clone(), known);
        self.ask(&name);
    }

    /// One question at a time. A player that hangs holds up nobody else.
    fn ask(&mut self, name: &str) {
        let Some(known) = self.known.get_mut(name) else {
            return;
        };
        if std::mem::replace(&mut known.asked, true) {
            known.again = true;
            return;
        }
        let (name, owner) = (name.to_owned(), known.owner.clone());
        let (connection, answers) = (self.connection.clone(), self.answers.clone());
        tokio::spawn(async move {
            let player = match read(&connection, &name, &owner).await {
                Ok(player) => Some(Box::new(player)),
                Err(e) => {
                    tracing::debug!(%e, name, "media player");
                    None
                }
            };
            let _ = answers.send(Answer::Player(name, owner, player));
        });
    }

    fn answered(&mut self, answer: Answer) {
        let (name, owner, player) = match answer {
            Answer::Player(name, owner, player) => (name, owner, player),
            Answer::Done(name) => {
                if self.watched {
                    self.ask(&name);
                }
                return;
            }
        };
        // Another program may have taken the name since.
        let Some(known) = self.known.get_mut(&name).filter(|k| k.owner == owner) else {
            return;
        };
        known.asked = false;
        let again = std::mem::take(&mut known.again);
        if let Some(player) = player {
            self.shared.lock().unwrap().players.set(*player);
            self.publish();
        }
        if again {
            self.ask(&name);
        }
    }

    fn watch(&mut self, on: bool) {
        self.watched = on;
        if on {
            for name in self.known.keys().cloned().collect::<Vec<_>>() {
                self.ask(&name);
            }
        }
    }

    fn publish(&self) {
        self.shared.lock().unwrap().changed = true;
        if self.watched {
            self.wake.ping();
        }
    }

    fn send(&self, name: Option<String>, command: Command) {
        let shared = self.shared.lock().unwrap();
        let players = &shared.players;
        let player = match &name {
            Some(name) => players.get(name),
            None => players.best(),
        };
        let Some(player) = player.cloned() else {
            tracing::debug!(?command, "no media player");
            return;
        };
        let Some(owner) = self.known.get(&player.name).map(|k| k.owner.clone()) else {
            return;
        };
        let (connection, answers) = (self.connection.clone(), self.answers.clone());
        tokio::spawn(async move {
            if let Err(e) = carry_out(&connection, &owner, &player, command).await {
                tracing::warn!(%e, ?command, name = player.name, "media player");
            }
            let _ = answers.send(Answer::Done(player.name));
        });
    }
}

async fn read(connection: &Connection, name: &str, owner: &str) -> zbus::Result<Player> {
    let all = async |interface: &str| {
        connection
            .call_method(Some(owner), PATH, Some(PROPERTIES), "GetAll", &interface)
            .await?
            .body()
            .deserialize::<Dict>()
    };
    // Without a name of its own the player still plays.
    let root = all(ROOT).await.unwrap_or_default();
    let player = all(PLAYER).await?;
    Ok(Player::parse(name, &root, &player, Instant::now()))
}

async fn carry_out(
    connection: &Connection,
    owner: &str,
    player: &Player,
    command: Command,
) -> zbus::Result<()> {
    let proxy = zbus::Proxy::new(connection, owner, PATH, PLAYER).await?;
    let us = |t: Duration| t.as_micros() as i64;
    let method = match command {
        Command::Toggle => "PlayPause",
        Command::Play => "Play",
        Command::Pause => "Pause",
        Command::Stop => "Stop",
        Command::Previous => "Previous",
        Command::Next => "Next",
        Command::Seek(to) => {
            // The track is named, so that a late answer does not move the next one.
            return match &player.track.id {
                Some(id) => proxy.call("SetPosition", &(id, us(to))).await,
                None => {
                    let by = us(to) - us(player.position(Instant::now()));
                    proxy.call("Seek", &(by,)).await
                }
            };
        }
    };
    proxy.call(method, &()).await
}
