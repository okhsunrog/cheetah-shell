//! Bluetooth through BlueZ. A task on the service runtime follows it and is
//! the agent that answers for the user; here is what the interface has of that.
mod bluez;
mod model;

use crate::{
    services::Services,
    shell_ui::{
        Action, BluetoothAsk, BluetoothDevice, BluetoothFault, BluetoothKind, BluetoothPower,
        BluetoothQuestion, BluetoothState, BluetoothUi, GestureBar, Preferences, Section, ShellUi,
    },
};
use slint::{ComponentHandle, Model as _, VecModel};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;

/// What of Bluetooth is on the screen, uncovered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    Away,
    /// The details of one device. No search.
    Device,
    Page,
}

/// Devices are named by their object path.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Look(Look),
    Switch,
    Connect(String),
    Disconnect(String),
    Pair(String),
    /// Give up what is under way with a device.
    Stop(String),
    Trust(String, bool),
    Rename(String, String),
    Forget(String),
    /// The error has been read.
    Dismiss,
    /// To the question with this number. None is a no.
    Answer(u32, Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    key: String,
    name: String,
    address: String,
    kind: BluetoothKind,
    state: BluetoothState,
    battery: Option<u8>,
    trusted: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Question {
    id: u32,
    ask: BluetoothAsk,
    name: String,
    code: String,
    typed: u16,
}

#[derive(Clone, Debug, PartialEq)]
struct Trouble {
    fault: BluetoothFault,
    pairing: bool,
    name: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Page {
    /// How others see this phone.
    own: String,
    searching: bool,
    mine: Vec<Row>,
    found: Vec<Row>,
    question: Option<Question>,
    trouble: Option<Trouble>,
}

/// The tile and the icon need little, the page all of it.
#[derive(Clone, Debug, Default, PartialEq)]
struct View {
    power: BluetoothPower,
    connected: Vec<String>,
    page: Option<Page>,
}

struct Link {
    commands: UnboundedSender<Command>,
    views: Receiver<View>,
}

/// What the interface has to paint again.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Changed {
    pub shade: bool,
    pub page: bool,
}

#[derive(Default)]
pub struct Controller {
    link: Option<Link>,
    look: Look,
    asked: Option<(u32, Instant)>,
    mine: Rc<VecModel<BluetoothDevice>>,
    found: Rc<VecModel<BluetoothDevice>>,
}

/// A question can come up under a finger that is on its way to something else.
const READ: Duration = Duration::from_millis(500);

impl From<&Row> for BluetoothDevice {
    fn from(row: &Row) -> Self {
        Self {
            key: row.key.as_str().into(),
            name: row.name.as_str().into(),
            address: row.address.as_str().into(),
            kind: row.kind,
            state: row.state,
            battery: row.battery.map_or(-1, i32::from),
            trusted: row.trusted,
        }
    }
}

/// Changes rows in place, so that a finger on one of them keeps it.
fn sync(model: &VecModel<BluetoothDevice>, rows: &[Row]) {
    for (i, row) in rows.iter().map(BluetoothDevice::from).enumerate() {
        match model.row_data(i) {
            Some(old) if old == row => {}
            Some(_) => model.set_row_data(i, row),
            None => model.push(row),
        }
    }
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
}

/// Puts what is tapped on the page and the tile into the queue of actions.
pub fn listen(bar: &GestureBar, actions: &Rc<RefCell<Vec<Action>>>) {
    let state = bar.global::<BluetoothUi>();
    macro_rules! on {
        ($name:ident($($arg:ident),*) => $command:expr) => {{
            let queue = actions.clone();
            state.$name(move |$($arg),*| {
                let command: Option<Command> = $command;
                queue.borrow_mut().extend(command.map(Action::Bluetooth));
            });
        }};
    }
    on!(on_switch() => Some(Command::Switch));
    // What the row says is what a tap changes, also if BlueZ is ahead of it.
    on!(on_tap(device) => {
        let key = device.key.to_string();
        match device.state {
            BluetoothState::Idle => Some(Command::Connect(key)),
            BluetoothState::Connected => Some(Command::Disconnect(key)),
            BluetoothState::Connecting | BluetoothState::Pairing => Some(Command::Stop(key)),
            BluetoothState::Disconnecting | BluetoothState::Away => None,
        }
    });
    on!(on_pair(device) => {
        let key = device.key.to_string();
        match device.state {
            BluetoothState::Idle | BluetoothState::Connected => Some(Command::Pair(key)),
            BluetoothState::Pairing | BluetoothState::Connecting => Some(Command::Stop(key)),
            BluetoothState::Disconnecting | BluetoothState::Away => None,
        }
    });
    on!(on_trust(key, on) => Some(Command::Trust(key.to_string(), on)));
    on!(on_rename(key, name) => Some(Command::Rename(key.to_string(), name.to_string())));
    on!(on_forget(key) => Some(Command::Forget(key.to_string())));
    on!(on_dismiss() => Some(Command::Dismiss));
    on!(on_answer(id, yes, text) => {
        Some(Command::Answer(id as u32, yes.then(|| text.to_string())))
    });
}

impl Controller {
    pub fn start(&mut self, services: &Services) {
        let (commands, inbox) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, views) = std::sync::mpsc::channel();
        let wake = services.waker();
        services.spawn(bluez::follow(inbox, move |view| {
            let _ = outbox.send(view);
            wake.ping();
        }));
        self.link = Some(Link { commands, views });
    }

    fn send(&self, command: Command) {
        if let Some(link) = &self.link {
            let _ = link.commands.send(command);
        }
    }

    pub fn act(&self, command: Command) {
        let hasty = self.asked.is_none_or(|(_, at)| at.elapsed() < READ);
        if matches!(command, Command::Answer(_, Some(_))) && hasty {
            return;
        }
        self.send(command);
    }

    /// Nothing of the session is on the screen.
    pub fn hide(&mut self) {
        self.look_at(Look::Away);
    }

    fn look_at(&mut self, look: Look) {
        if self.look != look {
            self.look = look;
            self.send(Command::Look(look));
        }
    }

    /// `visible` if Settings can be seen and touched.
    pub fn update(&mut self, ui: &ShellUi, visible: bool) -> Changed {
        let prefs = ui.bar.global::<Preferences>();
        self.look_at(match prefs.get_section() {
            Section::Bluetooth if visible => Look::Page,
            Section::BluetoothDevice if visible => Look::Device,
            _ => Look::Away,
        });
        let Some(view) = self.link.as_ref().and_then(|l| l.views.try_iter().last()) else {
            return Changed::default();
        };
        let state = ui.bar.global::<BluetoothUi>();
        let count = view.connected.len() as i32;
        let name = view.connected.into_iter().next().unwrap_or_default();
        let shade = (
            state.get_power(),
            state.get_count(),
            state.get_name().as_str(),
        ) != (view.power, count, name.as_str());
        state.set_power(view.power);
        state.set_count(count);
        state.set_name(name.into());
        if let Some(page) = &view.page {
            self.fill(&state, &prefs, page);
        }
        if view.page.is_none() || view.power != BluetoothPower::On {
            self.asked = None;
            state.set_question(BluetoothQuestion::default());
        }
        if prefs.get_section() == Section::BluetoothDevice {
            // The device may have been forgotten, here or by another program.
            let key = state.get_selected().key;
            match self.mine.iter().find(|row| row.key == key) {
                Some(row) => state.set_selected(row),
                None if view.page.is_some() => prefs.set_section(Section::Bluetooth),
                None => {}
            }
        }
        Changed {
            shade,
            page: shade || view.page.is_some(),
        }
    }

    fn fill(&mut self, state: &BluetoothUi<'_>, prefs: &Preferences<'_>, page: &Page) {
        sync(&self.mine, &page.mine);
        sync(&self.found, &page.found);
        state.set_mine(self.mine.clone().into());
        state.set_found(self.found.clone().into());
        state.set_own_name(page.own.as_str().into());
        state.set_searching(page.searching);
        let trouble = page.trouble.as_ref();
        state.set_fault(trouble.map_or(BluetoothFault::None, |t| t.fault));
        state.set_fault_pairing(trouble.is_some_and(|t| t.pairing));
        state.set_fault_name(trouble.map_or("", |t| &t.name).into());
        let question = page.question.as_ref();
        let id = question.map(|q| q.id);
        if self.asked.map(|(id, _)| id) != id {
            self.asked = id.map(|id| (id, Instant::now()));
            state.set_typed("".into());
            // The question stands at the top, whatever was scrolled to.
            prefs.set_scroll_y(0.);
        }
        state.set_question(
            question.map_or_else(Default::default, |q| BluetoothQuestion {
                id: q.id as i32,
                ask: q.ask,
                name: q.name.as_str().into(),
                code: q.code.as_str().into(),
                typed: q.typed.into(),
            }),
        );
    }
}

#[cfg(test)]
mod tests;
