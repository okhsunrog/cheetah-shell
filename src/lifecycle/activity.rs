//! The union of the displayed and upcoming scene protects both sides of a
//! page flip. A dialog has its root's visibility. Keyboard focus is irrelevant.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::{
    state::ShellState,
    wm::{Content, View, WindowId},
};

pub const IDLE_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Foreground,
    Visible,
    Background { since: Instant },
}

impl Activity {
    /// A process can own many roots and one application can have many
    /// processes. The last background transition starts the idle interval.
    pub(super) fn combined(self, other: Self) -> Self {
        use Activity::*;
        match (self, other) {
            (Foreground, _) | (_, Foreground) => Foreground,
            (Visible, _) | (_, Visible) => Visible,
            (Background { since: a }, Background { since: b }) => Background { since: a.max(b) },
        }
    }

    pub fn hidden(self) -> bool {
        matches!(self, Self::Background { .. })
    }

    pub fn idle_since(self, now: Instant) -> Option<Instant> {
        match self {
            Self::Background { since } if now.saturating_duration_since(since) >= IDLE_AFTER => {
                Some(since)
            }
            _ => None,
        }
    }

    pub fn name(self, now: Instant) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Visible => "visible",
            Self::Background { .. } if self.idle_since(now).is_some() => "idle",
            Self::Background { .. } => "background",
        }
    }
}

#[derive(Default)]
pub struct Visibility {
    windows: HashMap<WindowId, Activity>,
}

impl Visibility {
    pub(super) fn foreground(&self) -> Option<WindowId> {
        self.windows
            .iter()
            .find_map(|(id, a)| matches!(a, Activity::Foreground).then_some(*id))
    }
    pub fn get(&self, id: WindowId) -> Option<Activity> {
        self.windows.get(&id).copied()
    }

    pub(super) fn sample(
        &mut self,
        id: WindowId,
        foreground: bool,
        visible: bool,
        now: Instant,
    ) -> bool {
        let previous = self.get(id);
        let next = if foreground {
            Activity::Foreground
        } else if visible {
            Activity::Visible
        } else if let Some(old @ Activity::Background { .. }) = previous {
            old
        } else {
            Activity::Background { since: now }
        };
        if previous != Some(next) {
            self.windows.insert(id, next);
            return true;
        }
        false
    }
}

impl ShellState {
    /// A hidden task has neither a displayed card nor one about to be drawn.
    /// On a blank display or lock we can withdraw immediately. During a
    /// layout wait wake the next client early enough to answer its configure.
    /// `asked` is a window that waits to come to the front.
    pub fn sample_visibility(&mut self, asked: Option<WindowId>, now: Instant) -> bool {
        let shown = self.shown();
        let presented = shown.as_deref().and_then(|s| s.shell.as_ref());
        let awake = !self.dark() && !self.lock.held();
        let desktop = self.policy().view().is_some();
        let mut count = 0;
        let mut changed = false;
        for (index, task) in self.wm.tasks().iter().enumerate() {
            let &Content::Window(id, ref surface) = &task.content else {
                continue;
            };
            count += 1;
            let shown =
                awake && presented.is_some_and(|f| f.placements.iter().any(|p| p.task == task.id));
            let foreground = shown
                && presented.is_some_and(|f| f.policy.view() == Some(View::Application(task.id)));
            // The shade and the drawer are for a moment. The application in
            // use goes on under them.
            let front = desktop && self.wm.lift.app_target() == Some(index);
            let card = shown || desktop && self.card_visible(index);
            // Android stops the application of a hidden window and starts it
            // again. Its card has the last picture, so do that only for the
            // one that the user goes to, not for each that passes by.
            let left = self.apps.visibility.get(id).is_some_and(Activity::hidden);
            let card = card && !(left && crate::server::android(surface));
            let visible = foreground || front || card || desktop && asked == Some(id);
            changed |= self.apps.visibility.sample(id, foreground, visible, now);
        }
        if self.apps.visibility.windows.len() != count {
            self.apps.visibility.windows.retain(|id, _| {
                self.wm
                    .tasks()
                    .iter()
                    .any(|t| matches!(t.content,Content::Window(w,_) if w==*id))
            });
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_continuous_background_time_counts() {
        let mut v = Visibility::default();
        let id = WindowId(4);
        let start = Instant::now();
        assert!(v.sample(id, false, false, start));
        let t = start + IDLE_AFTER;
        assert!(!v.sample(id, false, false, t));
        assert_eq!(v.get(id).unwrap().idle_since(t), Some(start));
        assert!(v.sample(id, false, true, t));
        assert!(v.sample(id, false, false, t));
        assert_eq!(v.get(id).unwrap().name(t), "background");
        assert!(v.sample(id, true, true, t));
        assert_eq!(v.get(id), Some(Activity::Foreground));
    }
}
