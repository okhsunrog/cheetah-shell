//! When the on-screen keyboard is shown. A text field with focus alone does not
//! ask for it: applications focus one at start. The keyboard opens when the user
//! taps and a field of that window answers, or when the user asks for it.
use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

/// An answer still belongs to a tap this long after the finger lifted. A
/// browser asks another process what was tapped.
const ANSWER: Duration = Duration::from_secs(1);
/// A field that goes away often makes room for the next one.
const GAP: Duration = Duration::from_millis(250);
/// The tapped field may have had the focus before. Chromium says nothing then,
/// and Firefox the same for a tap on a button next to it. Give the field the
/// time to lose the focus.
const TRIAL: Duration = Duration::from_millis(150);
/// Logical pixels a tap may wander.
const SLOP: f64 = 16.;
/// How far above and below the caret a tap still means its field. The caret
/// follows a tap into the text, but stays in the last line for one under it.
const ABOVE: f64 = 12.;
const BELOW: f64 = 48.;

/// What a client says about its text field with focus.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Field {
    /// The only thing to do in a fresh terminal is to type.
    pub terminal: bool,
    /// The application brings its own keys, as a calculator does.
    pub quiet: bool,
    /// The client says in words when it wants the keyboard, so its silence means
    /// that it does not.
    pub outspoken: bool,
    /// Top and bottom of the caret in the surface that has the focus, if known.
    pub caret: Option<[f64; 2]>,
}

/// A wish of the user, from a gesture of the shell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    Toggle,
    Dismiss,
    /// Go on to the next layout.
    Turn,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Window {
    Closed,
    /// Shown while a field has focus.
    Open,
    /// Shown without a field that wants it, until the user closes it.
    Asked,
}

struct Tap<K> {
    root: K,
    start: [f64; 2],
    /// Height in the surface that has the focus, to compare with the caret.
    line: f64,
    released: Option<Instant>,
    /// A field answered before the finger lifted. This may still be a scroll.
    answered: bool,
}

/// `K` names a window with its dialogs and popups. Each keeps its keyboard while
/// the user is elsewhere, so closing the shade brings it back.
pub struct Osk<K> {
    windows: HashMap<K, Window>,
    root: Option<K>,
    field: Option<Field>,
    /// Until when a missing field counts as present, and whether its client
    /// took it away.
    gap: Option<(Instant, bool)>,
    tap: Option<Tap<K>>,
    /// When a field that had the focus before the tap has kept it, and whether
    /// it said that the tap was for it.
    trial: Option<(Instant, bool)>,
    /// There are real keys to type on.
    hardware: bool,
    shown: bool,
}

impl<K> Default for Osk<K> {
    fn default() -> Self {
        Self {
            windows: HashMap::new(),
            root: None,
            field: None,
            gap: None,
            tap: None,
            trial: None,
            hardware: false,
            shown: false,
        }
    }
}

impl<K: Eq + Hash + Clone> Osk<K> {
    /// The decision as of the last `refresh`.
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// The window under the keyboard.
    pub fn typing(&self) -> Option<&K> {
        self.root.as_ref().filter(|_| self.shown)
    }

    /// There is a field, but no keyboard for it.
    pub fn offered(&self) -> bool {
        self.field.is_some() && !self.shown
    }

    /// Without one the windows are as before it was attached.
    pub fn hardware(&mut self, present: bool) {
        self.hardware = present;
    }

    /// Nobody will activate the keyboard for this window.
    pub fn without_field(&self) -> bool {
        self.field.is_none() && self.gap.is_none()
    }

    /// The seat's focus moved. Its client says again which field it has.
    pub fn focus(&mut self, root: Option<K>, now: Instant) {
        self.root = root;
        self.field = None;
        self.trial = None;
        self.gap = Some((now + GAP, false));
    }

    pub fn forget(&mut self, root: &K) {
        self.windows.remove(root);
        if self.root.as_ref() == Some(root) {
            self.root = None;
            self.field = None;
        }
        if self.tap.as_ref().is_some_and(|tap| &tap.root == root) {
            self.tap = None;
        }
    }

    pub fn press(&mut self, root: K, start: [f64; 2], line: f64) {
        self.trial = None;
        self.tap = Some(Tap {
            root,
            start,
            line,
            released: None,
            answered: false,
        });
    }

    pub fn motion(&mut self, p: [f64; 2]) {
        self.tap.take_if(|tap| {
            tap.released.is_none() && (p[0] - tap.start[0]).hypot(p[1] - tap.start[1]) > SLOP
        });
    }

    /// A second finger, or a gesture of the shell that took the first.
    pub fn cancel(&mut self) {
        self.tap.take_if(|tap| tap.released.is_none());
    }

    pub fn release(&mut self, now: Instant) {
        let Some(tap) = self.tap.as_mut().filter(|tap| tap.released.is_none()) else {
            return;
        };
        tap.released = Some(now);
        if tap.answered {
            self.open("tap");
        } else if self.field.is_some_and(|f| f.terminal) && self.tapped() {
            self.open("terminal");
        } else if self.on_caret() {
            self.trial = Some((now + TRIAL, false));
        }
    }

    /// The client committed the state of its field. `enabled` says that it
    /// asked for text input again and did not just move the caret.
    pub fn field(&mut self, field: Field, enabled: bool, now: Instant) {
        let Some(root) = &self.root else { return };
        let window = self.windows.get(root).copied();
        let same = self.field.replace(field).is_some();
        self.gap = None;
        if field.quiet {
            if window == Some(Window::Open) {
                self.windows.insert(root.clone(), Window::Closed);
            }
            return;
        }
        if window == Some(Window::Asked) && !self.hardware {
            self.windows.insert(root.clone(), Window::Open);
        } else if window.is_none() && enabled && field.terminal {
            self.open("new terminal");
        } else if window != Some(Window::Open)
            && (enabled || self.on_caret())
            && let Some(tap) = self.tap.as_mut().filter(|tap| &tap.root == root)
        {
            match tap.released {
                None => tap.answered |= enabled,
                Some(at) if now.saturating_duration_since(at) > ANSWER => {}
                Some(_) if same => {
                    let (_, answered) = self.trial.get_or_insert((now + TRIAL, false));
                    *answered |= enabled;
                }
                Some(_) => self.open("tap"),
            }
        }
    }

    /// The client asks for the keyboard for the field it has. Qt does that for
    /// every field that gets the focus, so it still takes a tap.
    pub fn wanted(&mut self, now: Instant) {
        if self.field.is_none_or(|f| f.quiet) || !self.tapped() {
            return;
        }
        match self
            .tap
            .as_mut()
            .map(|tap| (tap.released, &mut tap.answered))
        {
            Some((None, answered)) => *answered = true,
            Some((Some(at), _)) if now.saturating_duration_since(at) <= ANSWER => self.open("tap"),
            _ => {}
        }
    }

    /// The client has no more use for the keyboard.
    pub fn unwanted(&mut self) {
        if let Some(window) = self.root.as_ref().and_then(|k| self.windows.get_mut(k))
            && *window == Window::Open
        {
            *window = Window::Closed;
        }
        self.tap = None;
        self.trial = None;
    }

    /// The client gave up its field, or left it for the next one.
    pub fn no_field(&mut self, now: Instant) {
        self.field = None;
        self.trial = None;
        self.gap = Some((now + GAP, true));
    }

    /// The user wants it, whatever the client says.
    pub fn ask(&mut self) {
        if let Some(root) = &self.root {
            let window = match self.field {
                Some(field) if !field.quiet && !self.hardware => Window::Open,
                _ => Window::Asked,
            };
            tracing::info!(why = "request", "on-screen keyboard opened");
            self.windows.insert(root.clone(), window);
        }
    }

    pub fn dismiss(&mut self) {
        if let Some(root) = &self.root {
            tracing::info!("on-screen keyboard dismissed");
            self.windows.insert(root.clone(), Window::Closed);
        }
        self.tap = None;
        self.trial = None;
    }

    /// True if the decision changed.
    pub fn refresh(&mut self, now: Instant) -> bool {
        if let Some((_, answered)) = self.trial.take_if(|(at, _)| now >= *at)
            && (answered || self.on_caret())
        {
            self.open("tap into the same field");
        }
        if let Some((until, given_up)) = self.gap
            && now >= until
        {
            self.gap = None;
            if given_up
                && let Some(window) = self.root.as_ref().and_then(|k| self.windows.get_mut(k))
                && *window == Window::Open
            {
                *window = Window::Closed;
            }
        }
        let shown = match self.root.as_ref().and_then(|k| self.windows.get(k)) {
            Some(Window::Open) => !self.hardware && (self.field.is_some() || self.gap.is_some()),
            Some(Window::Asked) => true,
            Some(Window::Closed) | None => false,
        };
        std::mem::replace(&mut self.shown, shown) != shown
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.gap
            .map(|(until, _)| until)
            .into_iter()
            .chain(self.trial.map(|(at, _)| at))
            .min()
            .map(|at| at.saturating_duration_since(now))
    }

    fn open(&mut self, why: &str) {
        if let Some(root) = &self.root {
            tracing::info!(why, "on-screen keyboard opened");
            self.windows.insert(root.clone(), Window::Open);
        }
        self.tap = None;
        self.trial = None;
    }

    fn tapped(&self) -> bool {
        self.tap
            .as_ref()
            .is_some_and(|tap| Some(&tap.root) == self.root.as_ref())
    }

    /// A client that does not say where its caret is, as Chromium for an empty
    /// text area, gets the benefit of the doubt.
    fn on_caret(&self) -> bool {
        self.tapped()
            && self
                .field
                .filter(|f| !f.quiet && !f.outspoken)
                .zip(self.tap.as_ref())
                .is_some_and(|(field, tap)| {
                    field.caret.is_none_or(|[top, bottom]| {
                        (top - ABOVE..=bottom + BELOW).contains(&tap.line)
                    })
                })
    }
}

#[cfg(test)]
mod tests;
