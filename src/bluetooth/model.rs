//! What BlueZ has told us, what is under way and what may be shown of it.
//! No D-Bus and no clock in here: events go in, calls and a view come out.
use super::{Command, Look, Page, Question, Row, Trouble, View};
use crate::shell_ui::{
    BluetoothAsk, BluetoothFault, BluetoothKind, BluetoothPower, BluetoothState,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio::sync::oneshot;
use zbus::zvariant::{OwnedValue, Value};

pub(super) type Properties = HashMap<String, OwnedValue>;
pub(super) type Interfaces = HashMap<String, Properties>;

pub(super) const ADAPTER: &str = "org.bluez.Adapter1";
pub(super) const DEVICE: &str = "org.bluez.Device1";
pub(super) const BATTERY: &str = "org.bluez.Battery1";

/// What the agent is asked for a device. The answer is a text, empty where a
/// yes is enough. A dropped sender is a no.
pub(super) enum Ask {
    Compare(u32),
    Pair,
    Service,
    Number,
    Pin,
}

pub(super) enum Input {
    Objects(BTreeMap<String, Interfaces>),
    Gone,
    Added(String, Interfaces),
    Removed(String, Vec<String>),
    Changed {
        path: String,
        interface: String,
        values: Properties,
        dropped: Vec<String>,
    },
    Ask(String, Ask, oneshot::Sender<String>),
    /// A code to type on the other device, and how much of it is typed.
    Show(String, String, u16),
    Withdrawn,
    Command(Command),
    Done(Call, Result<(), Failure>),
}

/// One method of BlueZ on one object. Its reply comes back as `Input::Done`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Call {
    pub path: String,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum What {
    Power(bool),
    Discover(bool),
    Connect,
    Disconnect,
    Pair,
    CancelPairing,
    Forget,
    Trust(bool),
    Rename(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Failure {
    /// Somebody ended it on purpose.
    Canceled,
    /// It was so already.
    Nothing,
    Fault(BluetoothFault),
}

impl Failure {
    /// `name` and `message` of a D-Bus error. BlueZ puts the reason of a
    /// failed connection into the message.
    pub fn new(name: &str, message: &str) -> Self {
        use BluetoothFault as F;
        let reason = message
            .strip_prefix("br-connection-")
            .or_else(|| message.strip_prefix("le-connection-"));
        Self::Fault(match name.strip_prefix("org.bluez.Error.") {
            Some("AlreadyConnected" | "NotConnected" | "AlreadyExists" | "DoesNotExist") => {
                return Self::Nothing;
            }
            Some("AuthenticationCanceled") => F::Ended,
            Some("AuthenticationRejected") => F::Refused,
            Some("AuthenticationFailed") => F::Wrong,
            Some("AuthenticationTimeout") => F::Late,
            Some("ConnectionAttemptFailed") => F::Silent,
            Some("InProgress" | "Busy") => F::Busy,
            Some("NotReady") => F::Off,
            Some("Blocked") => F::Blocked,
            Some("BREDR.ProfileUnavailable") => F::Useless,
            _ => match reason {
                Some("already-connected") => return Self::Nothing,
                Some("canceled") => return Self::Canceled,
                Some("page-timeout" | "timeout" | "abort-by-local") => F::Silent,
                Some("refused" | "aborted-by-remote" | "abort-by-remote") => F::Refused,
                Some("key-missing") => F::Forgotten,
                Some("busy") => F::Busy,
                Some("adapter-not-powered") => F::Off,
                Some("not-supported") => F::Useless,
                _ => F::Other,
            },
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Connect,
    Disconnect,
    Pair,
}

/// What we do with a device now. `quiet` if its end is no news to the user.
#[derive(Clone, Copy)]
struct Job {
    work: Work,
    quiet: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Search {
    #[default]
    Off,
    /// A call to start or stop is under way.
    Turning,
    On,
    /// BlueZ did not want to start. Not again before the page is left.
    Failed,
}

struct Asked {
    path: String,
    question: Question,
    /// None if there is only something to show.
    reply: Option<oneshot::Sender<String>>,
}

#[derive(Default)]
pub(super) struct Model {
    objects: BTreeMap<String, Interfaces>,
    look: Look,
    search: Search,
    switching: Option<bool>,
    jobs: HashMap<String, Job>,
    asked: Option<Asked>,
    questions: u32,
    /// The user said yes to these, and they are still connected. They may use
    /// what they offer, and are trusted once they are paired.
    approved: HashSet<String>,
    found: Vec<Row>,
    trouble: Option<Trouble>,
}

fn flag(values: &Properties, name: &str) -> bool {
    values.get(name).and_then(|v| bool::try_from(v).ok()) == Some(true)
}

fn text<'a>(values: &'a Properties, name: &str) -> &'a str {
    values
        .get(name)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
}

/// Anybody in range chooses such a name.
fn clean(name: &str) -> String {
    let marks = ['\u{200e}', '\u{200f}', '\u{feff}'];
    let bidi =
        |c: char| ('\u{202a}'..='\u{202e}').contains(&c) || ('\u{2066}'..='\u{2069}').contains(&c);
    let plain: String = name
        .chars()
        .filter(|c| !marks.contains(c) && !bidi(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(60)
        .collect();
    plain.trim().to_owned()
}

fn kind(icon: &str) -> BluetoothKind {
    match icon {
        "audio-headset" | "audio-headphones" => BluetoothKind::Headphones,
        "audio-card" => BluetoothKind::Speaker,
        "phone" => BluetoothKind::Phone,
        "computer" => BluetoothKind::Computer,
        "input-keyboard" => BluetoothKind::Keyboard,
        "input-mouse" => BluetoothKind::Mouse,
        "input-gaming" => BluetoothKind::Gamepad,
        "video-display" => BluetoothKind::Display,
        _ => BluetoothKind::Other,
    }
}

/// Paired, or trusted without pairing as some gamepads are.
fn ours(device: &Properties) -> bool {
    flag(device, "Paired") || flag(device, "Trusted")
}

impl Model {
    fn adapter(&self) -> Option<(&String, &Properties)> {
        self.objects
            .iter()
            .find_map(|(path, all)| Some((path, all.get(ADAPTER)?)))
    }

    fn powered(&self) -> bool {
        self.adapter().is_some_and(|(_, a)| flag(a, "Powered"))
    }

    fn device(&self, path: &str) -> Option<&Properties> {
        self.objects.get(path)?.get(DEVICE)
    }

    fn name(&self, path: &str) -> String {
        self.device(path)
            .map(|d| clean(text(d, "Alias")))
            .unwrap_or_default()
    }

    /// The devices of our adapter.
    fn devices(&self) -> impl Iterator<Item = (&String, &Properties)> {
        let adapter = self.adapter().map(|(path, _)| path.as_str());
        self.objects
            .iter()
            .filter(move |(path, _)| path.rsplit_once('/').map(|(up, _)| up) == adapter)
            .filter_map(|(path, all)| Some((path, all.get(DEVICE)?)))
    }

    fn row(&self, path: &str, device: &Properties) -> Row {
        let connected = flag(device, "Connected");
        let state = match self.jobs.get(path).map(|j| j.work) {
            Some(Work::Connect) => BluetoothState::Connecting,
            Some(Work::Disconnect) => BluetoothState::Disconnecting,
            Some(Work::Pair) => BluetoothState::Pairing,
            None if connected => BluetoothState::Connected,
            None => BluetoothState::Idle,
        };
        let battery = self.objects[path]
            .get(BATTERY)
            .filter(|_| connected)
            .and_then(|b| u8::try_from(b.get("Percentage")?).ok());
        Row {
            key: path.to_owned(),
            name: clean(text(device, "Alias")),
            address: text(device, "Address").to_owned(),
            kind: kind(text(device, "Icon")),
            state,
            battery,
            trusted: flag(device, "Trusted"),
        }
    }

    /// A row keeps its place under the finger as long as the page is open,
    /// also when its device has gone. New ones come below.
    fn update_found(&mut self) {
        let mut found = std::mem::take(&mut self.found);
        found.retain_mut(|row| match self.device(&row.key) {
            Some(device) if ours(device) => false,
            Some(device) => {
                *row = self.row(&row.key, device);
                true
            }
            None => {
                row.state = BluetoothState::Away;
                true
            }
        });
        for (path, device) in self.devices() {
            // Only a search gives a signal strength. Without a name there is
            // nothing to recognize the device by.
            if !ours(device)
                && device.contains_key("RSSI")
                && !clean(text(device, "Name")).is_empty()
                && !found.iter().any(|row| row.key == *path)
            {
                found.push(self.row(path, device));
            }
        }
        self.found = found;
    }

    pub fn view(&self) -> View {
        let Some((_, adapter)) = self.adapter() else {
            return View::default();
        };
        let mut mine: Vec<_> = self
            .devices()
            .filter(|(_, device)| ours(device))
            .map(|(path, device)| self.row(path, device))
            .collect();
        mine.sort_by_cached_key(|row| (row.name.to_lowercase(), row.key.clone()));
        let power = match (self.switching, self.powered()) {
            (Some(true), false) => BluetoothPower::TurningOn,
            (Some(false), true) => BluetoothPower::TurningOff,
            (_, true) => BluetoothPower::On,
            (_, false) => BluetoothPower::Off,
        };
        View {
            power,
            connected: mine
                .iter()
                .filter(|row| row.state == BluetoothState::Connected)
                .map(|row| row.name.clone())
                .collect(),
            page: (self.look != Look::Away).then(|| Page {
                own: clean(text(adapter, "Alias")),
                searching: self.search == Search::On,
                mine,
                found: self.found.clone(),
                question: self.asked.as_ref().map(|a| a.question.clone()),
                trouble: self.trouble.clone(),
            }),
        }
    }

    pub fn handle(&mut self, input: Input) -> Vec<Call> {
        let mut calls = Vec::new();
        match input {
            Input::Objects(objects) => self.objects = objects,
            // BlueZ has forgotten the agent, the search and all calls.
            Input::Gone => {
                *self = Self {
                    look: self.look,
                    questions: self.questions,
                    ..Self::default()
                }
            }
            Input::Added(path, interfaces) => {
                self.objects.entry(path).or_default().extend(interfaces);
            }
            Input::Removed(path, interfaces) => {
                if let Some(all) = self.objects.get_mut(&path) {
                    all.retain(|name, _| !interfaces.contains(name));
                    if all.is_empty() {
                        self.objects.remove(&path);
                    }
                }
                if self.device(&path).is_none() {
                    self.parted(&path);
                }
            }
            Input::Changed {
                path,
                interface,
                values,
                dropped,
            } => {
                let Some(known) = self
                    .objects
                    .get_mut(&path)
                    .and_then(|all| all.get_mut(&interface))
                else {
                    return calls;
                };
                let told = |name| values.contains_key(name);
                let (pairing, link) = (told("Paired"), told("Connected"));
                known.retain(|name, _| !dropped.contains(name));
                known.extend(values);
                if interface == DEVICE {
                    if pairing {
                        self.paired(&path, &mut calls);
                    }
                    if link {
                        self.linked(&path);
                    }
                }
            }
            Input::Ask(path, ask, reply) => self.ask(path, ask, reply),
            Input::Show(path, code, typed) => self.show(path, code, typed),
            Input::Withdrawn => self.asked = None,
            Input::Command(command) => self.command(command, &mut calls),
            Input::Done(call, result) => self.done(call, result, &mut calls),
        }
        self.steer_search(&mut calls);
        if self.look != Look::Away {
            self.update_found();
        }
        calls
    }

    /// The link to the device is gone, and with it what depended on it.
    fn parted(&mut self, path: &str) {
        self.approved.remove(path);
        self.asked.take_if(|a| a.path == path);
    }

    fn linked(&mut self, path: &str) {
        let pairing = self.jobs.get(path).is_some_and(|j| j.work == Work::Pair);
        if !flag(&self.objects[path][DEVICE], "Connected") && !pairing {
            self.parted(path);
        }
    }

    fn paired(&mut self, path: &str, calls: &mut Vec<Call>) {
        if !flag(&self.objects[path][DEVICE], "Paired") {
            return;
        }
        // BlueZ does not say when a shown code has served.
        self.asked.take_if(|a| a.path == path && a.reply.is_none());
        // After a pairing of our own its reply does the same.
        let own = self.jobs.get(path).is_some_and(|j| j.work == Work::Pair);
        if self.approved.contains(path) && !own {
            calls.push(Call {
                path: path.to_owned(),
                what: What::Trust(true),
            });
        }
    }

    fn ask(&mut self, path: String, ask: Ask, reply: oneshot::Sender<String>) {
        if matches!(ask, Ask::Service) && self.approved.contains(&path) {
            let _ = reply.send(String::new());
            return;
        }
        let busy = self.asked.as_ref().is_some_and(|a| a.reply.is_some());
        if self.look == Look::Away || busy || self.device(&path).is_none() {
            tracing::info!("refused a Bluetooth request, nobody can answer it now");
            return;
        }
        let (ask, code) = match ask {
            Ask::Compare(number) => (BluetoothAsk::Compare, format!("{number:06}")),
            Ask::Pair => (BluetoothAsk::Pair, String::new()),
            Ask::Service => (BluetoothAsk::Service, String::new()),
            Ask::Number => (BluetoothAsk::Number, String::new()),
            Ask::Pin => (BluetoothAsk::Pin, String::new()),
        };
        self.questions += 1;
        self.asked = Some(Asked {
            question: Question {
                id: self.questions,
                ask,
                name: self.name(&path),
                code,
                typed: 0,
            },
            path,
            reply: Some(reply),
        });
    }

    fn show(&mut self, path: String, code: String, typed: u16) {
        if let Some(asked) = &mut self.asked {
            if asked.reply.is_some() {
                return;
            }
            if asked.path == path && asked.question.code == code {
                asked.question.typed = typed;
                return;
            }
        }
        self.questions += 1;
        self.asked = Some(Asked {
            question: Question {
                id: self.questions,
                ask: BluetoothAsk::Show,
                name: self.name(&path),
                code,
                typed,
            },
            path,
            reply: None,
        });
    }

    fn command(&mut self, command: Command, calls: &mut Vec<Call>) {
        let mut call = |path: String, what| calls.push(Call { path, what });
        if !matches!(command, Command::Look(_) | Command::Answer(..)) {
            self.trouble = None;
        }
        match command {
            Command::Dismiss => {}
            Command::Look(look) => {
                if self.look == Look::Away {
                    self.found.clear();
                    self.trouble = None;
                }
                self.look = look;
                if look == Look::Away
                    && let Some(asked) = self.asked.take_if(|a| a.reply.is_some())
                    && let Some(job) = self.jobs.get_mut(&asked.path)
                {
                    job.quiet = true;
                }
            }
            Command::Switch => {
                if self.switching.is_none()
                    && let Some((path, adapter)) = self.adapter()
                {
                    let on = !flag(adapter, "Powered");
                    call(path.clone(), What::Power(on));
                    self.switching = Some(on);
                }
            }
            Command::Connect(path) => {
                if self.start(&path, Work::Connect) {
                    call(path, What::Connect);
                }
            }
            Command::Disconnect(path) => {
                if self.start(&path, Work::Disconnect) {
                    call(path, What::Disconnect);
                }
            }
            Command::Pair(path) => {
                if self.start(&path, Work::Pair) {
                    self.approved.insert(path.clone());
                    call(path, What::Pair);
                }
            }
            Command::Stop(path) => {
                if let Some(job) = self.jobs.get_mut(&path) {
                    job.quiet = true;
                    match job.work {
                        // This is how BlueZ takes back a Connect.
                        Work::Connect => call(path, What::Disconnect),
                        Work::Pair => call(path, What::CancelPairing),
                        Work::Disconnect => {}
                    }
                }
            }
            Command::Trust(path, on) => call(path, What::Trust(on)),
            Command::Rename(path, name) => call(path, What::Rename(clean(&name))),
            Command::Forget(path) => call(path, What::Forget),
            Command::Answer(id, answer) => {
                let Some(asked) = self.asked.take_if(|a| a.question.id == id) else {
                    return;
                };
                let job = self.jobs.get_mut(&asked.path);
                match (answer, asked.reply) {
                    (Some(text), Some(reply)) => {
                        self.approved.insert(asked.path);
                        let _ = reply.send(text);
                    }
                    (None, reply) => {
                        let pairing = job.is_some_and(|job| {
                            job.quiet = true;
                            job.work == Work::Pair
                        });
                        // A shown code waits for no answer.
                        if reply.is_none() {
                            let what = if pairing {
                                What::CancelPairing
                            } else {
                                What::Disconnect
                            };
                            call(asked.path, what);
                        }
                    }
                    (Some(_), None) => {}
                }
            }
        }
    }

    fn start(&mut self, path: &str, work: Work) -> bool {
        let free = self.device(path).is_some() && !self.jobs.contains_key(path);
        if free {
            self.jobs
                .insert(path.to_owned(), Job { work, quiet: false });
        }
        free
    }

    fn done(&mut self, call: Call, result: Result<(), Failure>, calls: &mut Vec<Call>) {
        let Call { path, what } = call;
        // The end of something that was given up is no news.
        let mut news = true;
        let mut finish = |model: &mut Self, work| {
            let ours = model.jobs.get(&path).is_some_and(|j| j.work == work);
            news = ours && model.jobs.remove(&path).is_some_and(|j| !j.quiet);
        };
        match what {
            What::Power(_) => self.switching = None,
            What::Discover(on) => {
                self.search = match (on, result) {
                    // Busy: the one that we may have is running.
                    (true, Ok(()) | Err(Failure::Fault(BluetoothFault::Busy))) => Search::On,
                    (true, Err(_)) => Search::Failed,
                    // Whatever BlueZ says, there is no search of ours to stop.
                    (false, _) => Search::Off,
                };
                return;
            }
            What::Connect => finish(self, Work::Connect),
            What::Disconnect => finish(self, Work::Disconnect),
            What::Pair => {
                finish(self, Work::Pair);
                self.asked.take_if(|a| a.path == path);
                if news && matches!(result, Ok(()) | Err(Failure::Nothing)) {
                    // Without trust the device would ask for each of its services.
                    calls.push(Call {
                        path: path.clone(),
                        what: What::Trust(true),
                    });
                    // Many have nothing to connect, so a failure is no news.
                    self.jobs.insert(
                        path.clone(),
                        Job {
                            work: Work::Connect,
                            quiet: true,
                        },
                    );
                    calls.push(Call {
                        path,
                        what: What::Connect,
                    });
                    return;
                }
                self.approved.remove(&path);
            }
            What::CancelPairing | What::Forget | What::Trust(_) | What::Rename(_) => {}
        }
        if let Err(Failure::Fault(fault)) = result
            && news
        {
            let link = matches!(what, What::Connect | What::Disconnect | What::Pair);
            self.trouble = Some(Trouble {
                fault,
                pairing: what == What::Pair,
                name: if link {
                    self.name(&path)
                } else {
                    String::new()
                },
            });
        }
    }

    /// One search while the page is open. When the power goes it has ended
    /// already, and stopping it does no harm.
    fn steer_search(&mut self, calls: &mut Vec<Call>) {
        let wanted = self.look == Look::Page && self.powered() && self.switching.is_none();
        match (self.search, wanted) {
            (Search::Off, true) | (Search::On | Search::Failed, false) => {
                if let Some((path, _)) = self.adapter() {
                    calls.push(Call {
                        path: path.clone(),
                        what: What::Discover(wanted),
                    });
                    self.search = Search::Turning;
                } else {
                    self.search = Search::Off;
                }
            }
            _ => {}
        }
    }
}

/// The value of a `Set` call.
pub(super) fn value(what: &What) -> Option<(&'static str, &'static str, Value<'_>)> {
    Some(match what {
        What::Power(on) => (ADAPTER, "Powered", Value::from(*on)),
        What::Trust(on) => (DEVICE, "Trusted", Value::from(*on)),
        What::Rename(name) => (DEVICE, "Alias", Value::from(name.as_str())),
        _ => return None,
    })
}
