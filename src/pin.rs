//! The PIN behind the wake cover. The digits go to a service of the system
//! that asks a security chip (docs/0022-pin.md). The shell learns whether they
//! were right and keeps nothing. Until the service has answered, and when it
//! does not, the cover stays closed.
use crate::panel::{Rect, rect};
use anyhow::{Context, Result, ensure};
use smithay::utils::{Physical, Point};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub const DIGITS: usize = 6;
/// Longer than the chip and the key derivation take together.
const PATIENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(2);

pub type Digits = Zeroizing<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Cancel,
    Erase,
}

impl Key {
    const ALL: [Self; 12] = [
        Self::Digit(1),
        Self::Digit(2),
        Self::Digit(3),
        Self::Digit(4),
        Self::Digit(5),
        Self::Digit(6),
        Self::Digit(7),
        Self::Digit(8),
        Self::Digit(9),
        Self::Cancel,
        Self::Digit(0),
        Self::Erase,
    ];
}

/// Where the keys are in a page, in dp. Slint paints them from the same
/// numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub left: f64,
    pub top: f64,
    pub key: f64,
    pub gap: f64,
}

impl Place {
    pub fn new(width: f64, height: f64) -> Self {
        let wide = width > height;
        let gap = if wide { 8. } else { 14. };
        let room = if wide {
            (height - 24.).min(width * 0.45)
        } else {
            (height * 0.56).min(width * 1.1)
        };
        let key = ((room - 3. * gap) / 4.).clamp(8., 78.);
        let (w, h) = (3. * key + 2. * gap, 4. * key + 3. * gap);
        Self {
            left: if wide {
                width * 0.74 - w / 2.
            } else {
                (width - w) / 2.
            },
            top: if wide {
                (height - h) / 2.
            } else {
                height - h - 64.
            },
            key,
            gap,
        }
    }
}

/// The keys of a displayed frame, in output pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid([Rect; 12]);

impl Grid {
    /// `cover` shows a page of `page` pixels.
    pub fn new(cover: Rect, page: (i32, i32), scale: f64) -> Self {
        let place = Place::new(f64::from(page.0) / scale, f64::from(page.1) / scale);
        let ratio = [
            f64::from(cover.size.w) / f64::from(page.0),
            f64::from(cover.size.h) / f64::from(page.1),
        ];
        let px = |dp: f64, axis: usize| (dp * scale * ratio[axis]).round() as i32;
        let step = place.key + place.gap;
        Self(std::array::from_fn(|i| {
            rect(
                cover.loc.x + px(place.left + step * (i % 3) as f64, 0),
                cover.loc.y + px(place.top + step * (i / 3) as f64, 1),
                px(place.key, 0),
                px(place.key, 1),
            )
        }))
    }

    pub fn cells(&self) -> [Rect; 12] {
        self.0
    }

    /// There is nothing between the keys: the nearest one gets the finger.
    pub fn hit(&self, p: Point<f64, Physical>) -> Option<Key> {
        let gap = (self.0[1].loc.x - self.0[0].loc.x - self.0[0].size.w + 1) / 2;
        let near = |r: &Rect| {
            rect(
                r.loc.x - gap,
                r.loc.y - gap,
                r.size.w + 2 * gap,
                r.size.h + 2 * gap,
            )
            .to_f64()
            .contains(p)
        };
        self.0.iter().position(near).map(|i| Key::ALL[i])
    }
}

/// What the owner wants from Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Set,
    Remove,
    /// The PIN is asked for, and stays.
    AddFinger,
    ForgetFinger(i32),
}

impl Change {
    fn of_pin(self) -> bool {
        matches!(self, Self::Set | Self::Remove)
    }
}

enum Step {
    Unlock,
    Old(Change),
    New { old: Option<Digits> },
    Repeat { old: Option<Digits>, new: Digits },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Title {
    #[default]
    Enter,
    Old,
    New,
    Repeat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Note {
    #[default]
    None,
    Wrong,
    Wait,
    Different,
    Easy,
    Unavailable,
}

/// Everything that the page shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub open: bool,
    pub title: Title,
    pub typed: usize,
    pub note: Note,
    pub seconds: u64,
    pub pressed: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Known {
    /// There is no service, or no PIN.
    #[default]
    Off,
    On,
    /// The service has not said. The cover stays closed.
    Unknown,
}

#[derive(serde::Serialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Request {
    Status,
    Check { pin: Digits },
    Set { old: Option<Digits>, new: Digits },
    Remove { old: Digits },
}

#[derive(Clone, Default, serde::Deserialize)]
pub struct Answer {
    pub ok: bool,
    /// There is a PIN.
    pub pin: bool,
    /// Seconds until another one is looked at.
    pub wait: u64,
    #[serde(default)]
    pub weak: bool,
    pub error: Option<String>,
}

pub type Reply = Receiver<Result<Answer>>;

enum Asked {
    Status,
    Unlock,
    Old(Change, Digits),
    Change(Option<Digits>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// The PIN was right, or there is none any more.
    Open,
    /// It was right for something else. `take_proof` has it.
    Proved(Change),
}

#[derive(Default)]
pub struct Pin {
    socket: Option<PathBuf>,
    known: Known,
    step: Option<Step>,
    typed: Digits,
    note: Note,
    wait: Option<Instant>,
    pressed: Option<Key>,
    outbox: Option<(Request, Asked)>,
    asked: Option<(Asked, Reply)>,
    retry: Option<Instant>,
    proof: Option<Digits>,
    /// Keys pressed and PINs refused so far, for the vibration motor.
    pub keys: u64,
    pub refusals: u64,
}

impl Pin {
    /// Asks before the first frame, so that a session with a PIN never shows
    /// its desktop, and one without does not blink.
    pub fn load() -> Self {
        let Some(socket) = std::env::var_os("CHEETAH_PIN_SOCKET").map(PathBuf::from) else {
            return Self::default();
        };
        let mut pin = Self {
            known: Known::Unknown,
            ..Self::default()
        };
        match exchange(&socket, &Request::Status, Duration::from_secs(3)) {
            Ok(answer) => pin.learn(&answer, Instant::now()),
            Err(e) => {
                tracing::warn!(%e, "PIN service");
                pin.retry = Some(Instant::now() + RETRY);
            }
        }
        pin.socket = Some(socket);
        pin
    }

    pub fn socket(&self) -> Option<PathBuf> {
        self.socket.clone()
    }

    pub fn known(&self) -> Known {
        self.known
    }

    /// Whether the cover takes more than a swipe.
    pub fn required(&self) -> bool {
        self.known != Known::Off
    }

    pub fn open(&self) -> bool {
        self.step.is_some()
    }

    /// The keys are there for Settings, not for the cover.
    pub fn changing(&self) -> bool {
        !matches!(self.step, None | Some(Step::Unlock))
    }

    /// The PIN of `Outcome::Proved`, once.
    pub fn take_proof(&mut self) -> Digits {
        self.proof.take().unwrap_or_default()
    }

    pub fn show(&mut self) {
        self.close();
        self.step = Some(Step::Unlock);
        if self.known == Known::Unknown {
            self.ask(Request::Status, Asked::Status);
        }
    }

    pub fn change(&mut self, change: Change) {
        self.close();
        self.step = match (self.known, change) {
            (Known::On, _) => Some(Step::Old(change)),
            (Known::Off, Change::Set) if self.socket.is_some() => Some(Step::New { old: None }),
            _ => None,
        };
    }

    /// Forgets what was typed and whatever answer is on its way.
    pub fn close(&mut self) {
        self.step = None;
        self.clear();
        self.note = Note::None;
        self.pressed = None;
        self.outbox = None;
        self.asked = None;
        self.proof = None;
    }

    /// Somebody else may have set or removed the PIN.
    pub fn refresh(&mut self) {
        if self.socket.is_some() {
            self.ask(Request::Status, Asked::Status);
        }
    }

    fn ask(&mut self, request: Request, asked: Asked) {
        self.retry = None;
        self.outbox = Some((request, asked));
    }

    fn clear(&mut self) {
        // The old text is wiped as it is dropped, and never grows.
        self.typed = Zeroizing::new(String::with_capacity(DIGITS));
    }

    fn busy(&self) -> bool {
        let checks = |asked: &Asked| !matches!(asked, Asked::Status);
        self.outbox.as_ref().is_some_and(|(_, a)| checks(a))
            || self.asked.as_ref().is_some_and(|(a, _)| checks(a))
    }

    pub fn press(&mut self, key: Key, now: Instant) {
        if self.step.is_none() {
            return;
        }
        self.pressed = Some(key);
        self.keys += 1;
        if key == Key::Cancel {
            self.close();
            return;
        }
        if self.busy() || self.wait.is_some_and(|t| t > now) {
            return;
        }
        if self.note != Note::Unavailable || self.known == Known::On {
            self.note = Note::None;
        }
        match key {
            Key::Digit(d) => self.typed.push(char::from(b'0' + d)),
            Key::Erase => {
                self.typed.pop();
            }
            Key::Cancel => unreachable!(),
        }
        if self.typed.len() == DIGITS {
            self.submit();
        }
    }

    pub fn release(&mut self) {
        self.pressed = None;
    }

    fn submit(&mut self) {
        let typed = self.typed.clone();
        match self.step.take() {
            None => {}
            Some(Step::Unlock) => {
                self.step = Some(Step::Unlock);
                self.ask(Request::Check { pin: typed }, Asked::Unlock);
            }
            Some(Step::Old(change)) => {
                self.step = Some(Step::Old(change));
                let request = match change {
                    Change::Remove => Request::Remove { old: typed.clone() },
                    _ => Request::Check { pin: typed.clone() },
                };
                self.ask(request, Asked::Old(change, typed));
            }
            Some(Step::New { old }) => {
                self.step = Some(Step::Repeat { old, new: typed });
                self.clear();
            }
            Some(Step::Repeat { old, new }) if *new != *typed => {
                self.step = Some(Step::New { old });
                self.refuse(Note::Different);
            }
            Some(Step::Repeat { old, new }) => {
                let request = Request::Set {
                    old: old.clone(),
                    new: new.clone(),
                };
                self.ask(request, Asked::Change(old.clone()));
                self.step = Some(Step::Repeat { old, new });
            }
        }
    }

    fn refuse(&mut self, note: Note) {
        self.note = note;
        self.refusals += 1;
        self.clear();
    }

    fn learn(&mut self, answer: &Answer, now: Instant) {
        self.known = if answer.pin { Known::On } else { Known::Off };
        self.wait = (answer.wait > 0).then(|| now + Duration::from_secs(answer.wait));
    }

    /// Sends what is to be asked and takes the answer.
    pub fn update(&mut self, now: Instant, send: impl FnOnce(Request) -> Reply) -> Outcome {
        if self.wait.is_some_and(|t| t <= now) {
            self.wait = None;
            if self.note == Note::Wait {
                self.note = Note::None;
            }
        }
        if self.retry.is_some_and(|t| t <= now) {
            self.refresh();
        }
        if self.asked.is_none()
            && let Some((request, asked)) = self.outbox.take()
        {
            self.asked = Some((asked, send(request)));
        }
        let result = match self.asked.as_ref().map(|(_, reply)| reply.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return Outcome::Nothing,
            Some(Err(TryRecvError::Disconnected)) => Err(anyhow::anyhow!("stopped")),
            Some(Ok(result)) => result,
        };
        let (asked, _) = self.asked.take().expect("just looked at");
        self.answered(asked, result, now)
    }

    fn answered(&mut self, asked: Asked, result: Result<Answer>, now: Instant) -> Outcome {
        let answer = match result {
            Ok(answer) => answer,
            Err(e) => {
                tracing::warn!(%e, "PIN service");
                self.retry = (self.known == Known::Unknown).then_some(now + RETRY);
                if self.open() {
                    self.refuse(Note::Unavailable);
                }
                return Outcome::Nothing;
            }
        };
        self.learn(&answer, now);
        if self.known == Known::Off && matches!(self.step, Some(Step::Unlock)) {
            self.close();
            return Outcome::Open;
        }
        match asked {
            Asked::Status => {
                if self.wait.is_some() && self.open() {
                    self.note = Note::Wait;
                } else if self.note == Note::Unavailable {
                    self.note = Note::None;
                }
            }
            Asked::Unlock if answer.ok => {
                self.close();
                return Outcome::Open;
            }
            Asked::Old(Change::Set, old) if answer.ok => {
                self.step = Some(Step::New { old: Some(old) });
                self.clear();
            }
            Asked::Old(Change::Remove, _) | Asked::Change(_) if answer.ok => self.close(),
            Asked::Old(change, pin) if answer.ok => {
                self.close();
                self.proof = Some(pin);
                return Outcome::Proved(change);
            }
            Asked::Change(old) => {
                self.step = Some(Step::New { old });
                self.refuse(if answer.weak {
                    Note::Easy
                } else {
                    Note::Unavailable
                });
            }
            Asked::Unlock | Asked::Old(..) => self.refuse(if answer.error.is_some() {
                Note::Unavailable
            } else if self.wait.is_some() {
                Note::Wait
            } else {
                Note::Wrong
            }),
        }
        Outcome::Nothing
    }

    /// When to look again without an event.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        let second = self.wait.filter(|_| self.open()).map(|t| {
            let left = t.saturating_duration_since(now);
            // To the next change of the number.
            Duration::from_nanos(left.as_nanos().wrapping_sub(1) as u64 % 1_000_000_000 + 1)
                .min(left)
        });
        let send = (self.asked.is_none() && self.outbox.is_some()).then_some(Duration::ZERO);
        let retry = self.retry.map(|t| t.saturating_duration_since(now));
        [second, send, retry].into_iter().flatten().min()
    }

    pub fn view(&self, now: Instant) -> View {
        let Some(step) = &self.step else {
            return View::default();
        };
        let left = self.wait.map(|t| t.saturating_duration_since(now));
        View {
            open: true,
            title: match step {
                Step::Old(change) if change.of_pin() => Title::Old,
                Step::Unlock | Step::Old(_) => Title::Enter,
                Step::New { .. } => Title::New,
                Step::Repeat { .. } => Title::Repeat,
            },
            typed: self.typed.len(),
            note: if left.is_some() {
                Note::Wait
            } else {
                self.note
            },
            seconds: left.map_or(0, |t| t.as_millis().div_ceil(1000) as u64),
            pressed: self
                .pressed
                .and_then(|key| Key::ALL.iter().position(|k| *k == key)),
        }
    }
}

fn line(request: &Request) -> Result<Zeroizing<Vec<u8>>> {
    // Room for the longest request: a buffer that grows leaves copies.
    let mut line = Zeroizing::new(Vec::with_capacity(256));
    serde_json::to_writer(&mut *line, request)?;
    line.push(b'\n');
    Ok(line)
}

fn exchange(socket: &std::path::Path, request: &Request, patience: Duration) -> Result<Answer> {
    let mut stream = UnixStream::connect(socket).context("connect")?;
    stream.set_read_timeout(Some(patience))?;
    stream.set_write_timeout(Some(patience))?;
    stream.write_all(&line(request)?)?;
    let mut reply = String::new();
    stream.take(4096).read_to_string(&mut reply)?;
    parse(&reply)
}

fn parse(reply: &str) -> Result<Answer> {
    ensure!(!reply.is_empty(), "no answer");
    let answer: Answer = serde_json::from_str(reply).context("answer")?;
    if let Some(error) = &answer.error {
        tracing::warn!(error, "PIN service");
    }
    Ok(answer)
}

/// The same for the event loop, on a thread of the service runtime.
pub fn ask(services: &crate::services::Services, socket: PathBuf, request: Request) -> Reply {
    services.request(move |_| async move {
        tokio::task::spawn_blocking(move || exchange(&socket, &request, PATIENCE)).await?
    })
}

#[cfg(test)]
impl Pin {
    /// There is one, and a service that nobody asks.
    pub fn set_for_test() -> Self {
        Self {
            socket: Some("/unused".into()),
            known: Known::On,
            ..Self::default()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
