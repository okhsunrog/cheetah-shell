//! The fingerprint sensor under the panel (docs/0028-finger.md). A service of
//! the system looks for a finger while a connection to it is open, and says
//! what it saw. Whether a finger may open the session is its decision. The
//! shell decides when to look, and shows it.
use crate::pin::Digits;
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

/// How long the mark tells what was wrong with a touch.
const TELLS: Duration = Duration::from_millis(1500);

/// Why only the PIN opens now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    /// It has not been typed since the phone started, or for days.
    Restart,
    Old,
    /// Too many other fingers.
    Tired,
    Broken,
    /// No finger is known.
    Nobody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Said {
    Wait,
    Seen,
    Again,
    No,
    Open,
    Pin,
}

/// A line of the service. Which fields it has depends on the request.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Line {
    finger: Option<Said>,
    why: Option<Why>,
    at: Option<[i32; 3]>,
    ready: Option<bool>,
    fingers: Option<Vec<i32>>,
    left: Option<u32>,
    added: Option<i32>,
    ok: Option<bool>,
    refused: Option<bool>,
    error: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Request {
    Status,
    Look,
    Add { pin: Digits },
    Forget { id: i32, pin: Digits },
}

/// A conversation. The service hears of its end when this is dropped.
pub struct Talk {
    lines: Receiver<Result<Line>>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

/// What the mark on the sensor tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    /// The sensor does not look.
    #[default]
    None,
    Waits,
    Sees,
    /// Not enough of the finger.
    Again,
    No,
}

/// A finger that is being added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adding {
    pub left: u32,
    pub of: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub mark: Mark,
    pub at: [i32; 3],
    pub adding: Option<Adding>,
    /// Said on the cover, because a finger does nothing.
    pub why: Option<Why>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Known {
    /// There is no such service.
    #[default]
    Missing,
    Broken,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Status,
    Look,
    Add,
    Forget,
}

#[derive(Default)]
pub struct Finger {
    socket: Option<PathBuf>,
    known: Known,
    fingers: Vec<i32>,
    talk: Option<(Doing, Talk)>,
    next: Option<Request>,
    view: View,
    /// Until when the mark tells something else than that it waits.
    tells: Option<Instant>,
    /// The cover has had its answer. The next one asks again.
    over: bool,
    /// Fingers that were right, and those that were not, for the motor.
    pub rights: u64,
    pub refusals: u64,
}

impl Finger {
    pub fn load() -> Self {
        Self {
            socket: std::env::var_os("CHEETAH_FINGER_SOCKET").map(PathBuf::from),
            ..Self::default()
        }
    }

    pub fn socket(&self) -> Option<PathBuf> {
        self.socket.clone()
    }

    pub fn known(&self) -> Known {
        self.known
    }

    pub fn fingers(&self) -> &[i32] {
        &self.fingers
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// The page of a new finger is on the screen.
    pub fn adding(&self) -> bool {
        self.view.adding.is_some()
    }

    /// Settings want to know what there is.
    pub fn refresh(&mut self) {
        if self.socket.is_some() && self.talk.is_none() && self.next.is_none() {
            self.next = Some(Request::Status);
        }
    }

    /// The PIN has just been right.
    pub fn add(&mut self, pin: Digits) {
        self.close();
        self.view.adding = Some(Adding { left: 0, of: 0 });
        self.next = Some(Request::Add { pin });
    }

    pub fn forget(&mut self, id: i32, pin: Digits) {
        self.close();
        self.next = Some(Request::Forget { id, pin });
    }

    /// Whatever goes on ends, and the sensor with it.
    pub fn close(&mut self) {
        self.talk = None;
        self.next = None;
        self.over = false;
        self.view = View::default();
        self.tells = None;
    }

    /// Something is to be asked, and no event will come to say so.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.talk.is_none() && self.next.is_some() {
            return Some(Duration::ZERO);
        }
        self.tells.map(|t| t.saturating_duration_since(now))
    }

    /// Nothing goes on that a look at the cover would end.
    fn free(&self) -> bool {
        self.next.is_none() && !matches!(self.talk, Some((Doing::Add | Doing::Forget, _)))
    }

    /// `look`: the cover is lit, and a finger could open it. True if one did.
    pub fn update(
        &mut self,
        look: bool,
        now: Instant,
        start: impl FnOnce(Request) -> Talk,
    ) -> bool {
        if self.socket.is_none() {
            return false;
        }
        let looks = matches!(self.talk, Some((Doing::Look, _)));
        if look && !looks && !self.over && self.free() {
            self.talk = None;
            self.next = Some(Request::Look);
        } else if !look && (looks || self.over || matches!(self.next, Some(Request::Look))) {
            self.close();
        }
        if self.talk.is_none()
            && let Some(request) = self.next.take()
        {
            let doing = match request {
                Request::Status => Doing::Status,
                Request::Look => Doing::Look,
                Request::Add { .. } => Doing::Add,
                Request::Forget { .. } => Doing::Forget,
            };
            self.talk = Some((doing, start(request)));
        }
        if self.tells.is_some_and(|t| t <= now) {
            self.tells = None;
            self.view.mark = Mark::Waits;
        }
        let mut open = false;
        while let Some((doing, talk)) = &self.talk {
            let doing = *doing;
            let line = match talk.lines.try_recv() {
                Ok(line) => line,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.ended(doing);
                    break;
                }
            };
            match line {
                Ok(line) => open |= self.heard(doing, line, now),
                Err(e) => {
                    tracing::warn!(%e, "fingerprint service");
                    self.known = Known::Broken;
                    self.ended(doing);
                }
            }
        }
        open
    }

    /// The service has nothing more to say.
    fn ended(&mut self, doing: Doing) {
        self.talk = None;
        self.view.mark = Mark::None;
        self.tells = None;
        match doing {
            Doing::Look => self.over = true,
            Doing::Add | Doing::Forget => {
                self.view = View::default();
                self.refresh();
            }
            Doing::Status => {}
        }
    }

    fn heard(&mut self, doing: Doing, line: Line, now: Instant) -> bool {
        if let Some(at) = line.at {
            self.view.at = at;
        }
        if let Some(ready) = line.ready {
            self.known = if ready { Known::Ready } else { Known::Broken };
            self.fingers = line.fingers.unwrap_or_default();
        }
        if let Some(error) = line.error {
            tracing::warn!(error, "fingerprint service");
            self.refusals += u64::from(doing != Doing::Look);
        }
        if let (Some(left), Some(adding)) = (line.left, &mut self.view.adding) {
            // The first touch counts too. It has been taken away already.
            adding.of = adding.of.max(left + 2);
            adding.left = left;
            self.rights += 1;
            self.view.mark = Mark::Waits;
        }
        if line.finger.is_some() || line.left.is_some() {
            self.tells = matches!(line.finger, Some(Said::Again | Said::No)).then_some(now + TELLS);
        }
        match line.finger {
            None => {}
            Some(Said::Wait) => self.view.mark = Mark::Waits,
            Some(Said::Seen) => self.view.mark = Mark::Sees,
            Some(Said::Again) => self.view.mark = Mark::Again,
            Some(Said::No) => {
                self.view.mark = Mark::No;
                self.refusals += 1;
            }
            Some(Said::Pin) => {
                self.view.mark = Mark::None;
                // The others are nothing new, or nothing to be said there.
                self.view.why = line.why.filter(|w| matches!(w, Why::Tired | Why::Old));
            }
            Some(Said::Open) => {
                self.view.mark = Mark::None;
                self.rights += 1;
                return doing == Doing::Look;
            }
        }
        false
    }
}

/// Talks to the service until either side has had enough.
pub fn start(services: &crate::services::Services, socket: PathBuf, request: Request) -> Talk {
    let (tx, lines) = std::sync::mpsc::channel();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let wake = services.waker();
    services.spawn(async move {
        let ping = wake.clone();
        let talk = async {
            let mut stream = Stream::connect(&socket).await?;
            stream.send(&request).await?;
            drop(request);
            while let Some(line) = stream.line().await? {
                if tx.send(Ok(line)).is_err() {
                    break;
                }
                ping.ping();
            }
            Ok(())
        };
        let done: Result<()> = tokio::select! {
            done = talk => done,
            _ = stopped => Ok(()),
        };
        if let Err(e) = done {
            let _ = tx.send(Err(e));
        }
        drop(tx);
        wake.ping();
    });
    Talk { lines, _stop: stop }
}

struct Stream {
    socket: tokio::net::UnixStream,
    buffer: Vec<u8>,
}

impl Stream {
    async fn connect(path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            socket: tokio::net::UnixStream::connect(path).await?,
            buffer: Vec::new(),
        })
    }

    async fn send(&self, request: &Request) -> Result<()> {
        // Room for the longest one: a buffer that grows leaves copies of a PIN.
        let mut line = zeroize::Zeroizing::new(Vec::with_capacity(256));
        serde_json::to_writer(&mut *line, request)?;
        line.push(b'\n');
        let mut rest = &line[..];
        while !rest.is_empty() {
            self.socket.writable().await?;
            match self.socket.try_write(rest) {
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    async fn line(&mut self) -> Result<Option<Line>> {
        loop {
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                return Ok(Some(serde_json::from_slice(&line)?));
            }
            anyhow::ensure!(self.buffer.len() < 4096, "a line without an end");
            self.socket.readable().await?;
            let mut chunk = [0; 512];
            match self.socket.try_read(&mut chunk) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
#[path = "finger/tests.rs"]
mod tests;
