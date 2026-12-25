//! The media player that the shell shows and that media keys reach. Applications
//! offer them on the session bus (docs/0026-media.md).
mod art;
mod bus;

use crate::{
    panel::{Rect, rect},
    services::Services,
    shell_ui::ShellUi,
    state::ShellState,
};
use smithay::{
    reexports::calloop::LoopHandle,
    utils::{Logical, Physical, Point, Rectangle},
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

type Dict = HashMap<String, OwnedValue>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Toggle,
    Play,
    Pause,
    Stop,
    Previous,
    Next,
    Seek(Duration),
}

impl Command {
    /// Of an evdev code. A headset sends what it wants, or one key for both.
    pub fn from_key(code: u32) -> Option<Self> {
        Some(match code {
            // KEY_PLAYPAUSE, and KEY_MEDIA of a wired headset.
            164 | 226 => Self::Toggle,
            // KEY_PLAYCD is what Bluetooth sends, KEY_PLAY what keyboards do.
            200 | 207 => Self::Play,
            201 => Self::Pause,
            166 => Self::Stop,
            165 => Self::Previous,
            163 => Self::Next,
            _ => return None,
        })
    }
}

/// Who is meant: the player on the card that was touched, or the best one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Card(Command),
    /// Go to this part of the track on the card.
    Line(f64),
    Key(Command),
}

/// By what the shell would rather show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    #[default]
    Stopped,
    Paused,
    Playing,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    id: Option<OwnedObjectPath>,
    pub title: String,
    pub artist: String,
    pub length: Option<Duration>,
    pub art: String,
}

impl Track {
    fn parse(metadata: &Dict) -> Self {
        let text = |key: &str| metadata.get(key).map(|v| words(v)).unwrap_or_default();
        Self {
            id: metadata
                .get("mpris:trackid")
                .and_then(|v| OwnedObjectPath::try_from(text_of(v)?).ok())
                .filter(|id| !id.as_str().ends_with("/NoTrack")),
            title: text("xesam:title"),
            artist: text("xesam:artist"),
            length: metadata
                .get("mpris:length")
                .and_then(|v| number(v))
                .and_then(length),
            art: text("mpris:artUrl"),
        }
    }
}

/// A live stream has none, or an absurd one.
fn length(us: i64) -> Option<Duration> {
    const WEEK: i64 = 7 * 24 * 3600 * 1_000_000;
    (1..=WEEK)
        .contains(&us)
        .then(|| Duration::from_micros(us as u64))
}

/// Players do not agree on the types of the numbers.
fn number(value: &Value<'_>) -> Option<i64> {
    match value {
        Value::I64(v) => Some(*v),
        Value::U64(v) => i64::try_from(*v).ok(),
        Value::I32(v) => Some(i64::from(*v)),
        Value::U32(v) => Some(i64::from(*v)),
        Value::F64(v) => Some(*v as i64),
        Value::Value(v) => number(v),
        _ => None,
    }
}

fn text_of<'a>(value: &'a Value<'_>) -> Option<&'a str> {
    match value {
        Value::Str(s) => Some(s),
        Value::ObjectPath(p) => Some(p),
        Value::Value(v) => text_of(v),
        _ => None,
    }
}

/// A line of text, or the names of a list side by side.
fn words(value: &Value<'_>) -> String {
    if let Value::Array(list) = value {
        let names: Vec<_> = list.iter().filter_map(text_of).collect();
        return names.join(", ");
    }
    text_of(value).unwrap_or_default().trim().to_owned()
}

/// Where a track was at a moment, and how fast it goes on from there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Position {
    at: Duration,
    /// 0 unless it plays.
    rate: f64,
    since: Instant,
}

impl Position {
    fn at(&self, now: Instant, length: Option<Duration>) -> Duration {
        let passed = now.saturating_duration_since(self.since).as_secs_f64();
        let at = (self.at.as_secs_f64() + passed * self.rate).max(0.);
        // A year is the end of a stream without one.
        let at = Duration::from_secs_f64(at.min(3e7));
        length.map_or(at, |length| at.min(length))
    }

    /// Until the text of the position changes, which is on whole seconds.
    fn next_second(&self, now: Instant, length: Option<Duration>) -> Option<Duration> {
        let at = self.at(now, length);
        if self.rate <= 0. || length.is_some_and(|length| at >= length) {
            return None;
        }
        let left = 1. - f64::from(at.subsec_nanos()) / 1e9;
        Some(Duration::from_secs_f64((left / self.rate).clamp(0.02, 60.)))
    }
}

/// What a player allows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Can {
    pub toggle: bool,
    pub previous: bool,
    pub next: bool,
    pub seek: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    /// On the bus.
    name: String,
    pub identity: String,
    pub desktop: String,
    status: Status,
    pub track: Track,
    pub can: Can,
    position: Position,
    /// Which of all starts was its last one, 0 for none.
    played: u64,
}

impl Player {
    /// From all properties of its two interfaces, read at `now`.
    fn parse(name: &str, root: &Dict, player: &Dict, now: Instant) -> Self {
        let text = |from: &Dict, key: &str| from.get(key).map(|v| words(v)).unwrap_or_default();
        let flag = |key: &str, missing: bool| {
            player
                .get(key)
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(missing)
        };
        let status = match text(player, "PlaybackStatus").as_str() {
            "Playing" => Status::Playing,
            "Paused" => Status::Paused,
            _ => Status::Stopped,
        };
        let track = player
            .get("Metadata")
            .and_then(|v| Dict::try_from(v.try_clone().ok()?).ok())
            .map(|metadata| Track::parse(&metadata))
            .unwrap_or_default();
        let rate = player.get("Rate").and_then(|v| f64::try_from(v).ok());
        let rate = rate.filter(|r| r.is_finite() && *r != 0.).unwrap_or(1.);
        let position = player.get("Position").and_then(|v| number(v)).unwrap_or(0);
        let control = flag("CanControl", true);
        Self {
            name: name.to_owned(),
            identity: text(root, "Identity"),
            desktop: text(root, "DesktopEntry"),
            status,
            can: Can {
                toggle: control && (flag("CanPlay", true) || flag("CanPause", true)),
                previous: control && flag("CanGoPrevious", false),
                next: control && flag("CanGoNext", false),
                seek: control && flag("CanSeek", false) && track.length.is_some(),
            },
            track,
            position: Position {
                at: Duration::from_micros(position.max(0) as u64),
                rate: if status == Status::Playing { rate } else { 0. },
                since: now,
            },
            played: 0,
        }
    }

    pub fn playing(&self) -> bool {
        self.status == Status::Playing
    }

    pub fn position(&self, now: Instant) -> Duration {
        self.position.at(now, self.track.length)
    }
}

#[derive(Default)]
struct Players {
    list: Vec<Player>,
    starts: u64,
}

impl Players {
    fn get(&self, name: &str) -> Option<&Player> {
        self.list.iter().find(|p| p.name == name)
    }

    fn set(&mut self, mut player: Player) {
        let old = self.list.iter().position(|p| p.name == player.name);
        let old = old.map(|i| self.list.swap_remove(i));
        player.played = old.as_ref().map_or(0, |p| p.played);
        if player.playing() && !old.is_some_and(|p| p.playing()) {
            self.starts += 1;
            player.played = self.starts;
        }
        self.list.push(player);
    }

    fn remove(&mut self, name: &str) {
        self.list.retain(|p| p.name != name);
    }

    /// The one that plays, else the one that played last. Several can play at
    /// once: the one that was started last is meant.
    fn best(&self) -> Option<&Player> {
        self.list.iter().max_by_key(|p| (p.status, p.played))
    }
}

/// What input knows of the card on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Model {
    pub shown: bool,
    pub can: Can,
    /// Another number for each player that comes on the card.
    pub turn: u64,
    /// The line of the card in the shade, in dp of the page.
    pub line: Rectangle<f64, Logical>,
    /// The part of the track where a finger holds the line.
    pub held: Option<f64>,
}

/// The card on the wake cover, in dp of the page. Slint paints it from the same
/// numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    /// Width of a button. The three end at the right edge of the card.
    pub key: f64,
}

impl Place {
    pub fn new(width: f64, height: f64) -> Self {
        let wide = width > height;
        let card = (width - 32.).min(if wide { 440. } else { 400. });
        let tall = if wide { 56. } else { 72. };
        Self {
            left: (width - card) / 2.,
            // Above the words about the swipe.
            top: height - 89. - if wide { 6. } else { 24. } - tall,
            width: card,
            height: tall,
            key: 48.,
        }
    }
}

/// The buttons of a displayed cover, in output pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Buttons {
    cells: [Rect; 3],
    can: Can,
    turn: u64,
}

/// A button that a frame has shown, and for which player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    pub command: Command,
    turn: u64,
}

impl Buttons {
    /// `cover` shows a page of `page` pixels.
    pub fn new(model: &Model, cover: Rect, page: (i32, i32), scale: f64) -> Option<Self> {
        if !model.shown {
            return None;
        }
        let place = Place::new(f64::from(page.0) / scale, f64::from(page.1) / scale);
        let ratio = [
            f64::from(cover.size.w) / f64::from(page.0),
            f64::from(cover.size.h) / f64::from(page.1),
        ];
        let px = |dp: f64, axis: usize| (dp * scale * ratio[axis]).round() as i32;
        let first = place.left + place.width - 3. * place.key;
        Some(Self {
            cells: std::array::from_fn(|i| {
                rect(
                    cover.loc.x + px(first + place.key * i as f64, 0),
                    cover.loc.y + px(place.top, 1),
                    px(place.key, 0),
                    px(place.height, 1),
                )
            }),
            can: model.can,
            turn: model.turn,
        })
    }

    pub fn cells(&self) -> [Rect; 3] {
        self.cells
    }

    pub fn hit(&self, p: Point<f64, Physical>) -> Option<Press> {
        let index = self.cells.iter().position(|r| r.to_f64().contains(p))?;
        let (command, can) = [
            (Command::Previous, self.can.previous),
            (Command::Toggle, self.can.toggle),
            (Command::Next, self.can.next),
        ][index];
        can.then_some(Press {
            command,
            turn: self.turn,
        })
    }
}

impl Model {
    /// The player that a frame has shown is still on the card.
    pub fn accepts(&self, press: Press) -> bool {
        self.shown && self.turn == press.turn
    }

    /// The part of the track under `x`, in dp.
    pub fn part(&self, x: f64) -> f64 {
        ((x - self.line.loc.x) / self.line.size.w.max(1.)).clamp(0., 1.)
    }
}

/// `1:05`, `1:02:03`.
fn clock(at: Duration) -> String {
    let s = at.as_secs();
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// The line of the card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub part: f32,
    pub position: String,
    pub length: String,
    /// By a finger.
    pub held: bool,
}

impl Progress {
    fn new(player: &Player, held: Option<f64>, now: Instant) -> Self {
        let Some(length) = player.track.length else {
            return Self::default();
        };
        let at = held.map_or_else(|| player.position(now), |part| length.mul_f64(part));
        Self {
            part: (at.as_secs_f64() / length.as_secs_f64()) as f32,
            position: clock(at),
            length: clock(length),
            held: held.is_some(),
        }
    }
}

/// Between the bus and the interface.
#[derive(Default)]
pub struct Media {
    bus: Option<bus::Bus>,
    /// The one on the card.
    player: Option<Player>,
    art: art::Art,
    visible: bool,
    /// What the card was painted for.
    painted: (Progress, (i32, i32)),
    next: Option<Instant>,
}

impl Media {
    pub fn start(handle: &LoopHandle<'_, ShellState>, services: &Services) -> anyhow::Result<Self> {
        Ok(Self {
            bus: Some(bus::Bus::start(handle, services)?),
            ..Self::default()
        })
    }

    /// The next step of the line. There is none without a card.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.next.map(|t| t.saturating_duration_since(now))
    }

    pub fn update(&mut self, input: &mut ShellState, ui: &mut ShellUi, services: &Services) {
        let orders = std::mem::take(&mut input.media_orders);
        let Some(bus) = &self.bus else {
            return;
        };
        let now = Instant::now();
        for order in orders {
            let (player, command) = match (order, &mut self.player) {
                (Order::Key(command), _) => (None, command),
                (_, None) => continue,
                (Order::Card(command), Some(player)) => (Some(&*player), command),
                (Order::Line(part), Some(player)) => {
                    let Some(length) = player.track.length else {
                        continue;
                    };
                    // The line stays where the finger has left it until the
                    // player has answered.
                    player.position.at = length.mul_f64(part);
                    player.position.since = now;
                    (Some(&*player), Command::Seek(player.position.at))
                }
            };
            bus.send(player.map(|p| p.name.clone()), command);
        }
        let visible = input.shows_media();
        if visible != self.visible {
            self.visible = visible;
            bus.watch(visible);
        }
        if !visible {
            self.next = None;
            return;
        }
        let mut fresh = false;
        if let Some(player) = bus.news() {
            let player = player.filter(|p| p.status != Status::Stopped);
            let name = |p: &Option<Player>| p.as_ref().map(|p| p.name.clone());
            if name(&player) != name(&self.player) {
                input.media_changed(input.motion_time(now));
                input.media.turn += 1;
            }
            fresh |= self.player != player;
            self.player = player;
        }
        let url = self.player.as_ref().map_or("", |p| &p.track.art);
        fresh |= self.art.follow(url, services);
        input.media.shown = self.player.is_some();
        input.media.can = self.player.as_ref().map(|p| p.can).unwrap_or_default();
        self.next = None;
        let mut progress = Progress::default();
        if let Some(player) = &self.player {
            // The cover has no line.
            if !input.covered() {
                progress = Progress::new(player, input.media.held, now);
                if input.media.held.is_none() && player.track.length.is_some() {
                    let wait = player.position.next_second(now, player.track.length);
                    self.next = wait.map(|t| now + t);
                }
            }
            // Its icon may have been loaded since.
            fresh |= ui.lacks_player_icon(player);
        }
        let painted = (progress, (ui.atlas.pw, ui.atlas.ph));
        if fresh || painted != self.painted {
            self.painted = painted;
            ui.show_player(self.player.as_ref(), self.art.picture(), &self.painted.0);
            input.requests.request(crate::scheduler::Reason::Shell);
        }
    }
}

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
