//! Task identity and navigation policy. Only layout uses positional indices.
//! W is a surface handle in the compositor and a small value in model tests.
use crate::gesture::Lift;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct WindowId(pub u64);

/// Positive for the lifetime of the process. Slint reserves -1 for no selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TaskId(pub i32);

#[derive(Clone, Debug)]
pub enum Content<W> {
    Window(WindowId, W),
    Settings,
}

#[derive(Clone, Debug)]
pub struct Task<W> {
    pub id: TaskId,
    pub content: Content<W>,
}
impl<W> Task<W> {
    pub fn surface(&self) -> Option<&W> {
        match &self.content {
            Content::Window(_, w) => Some(w),
            Content::Settings => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Home,
    Application(TaskId),
    Overview,
    Transition,
}

pub struct WindowManager<W> {
    tasks: Vec<Task<W>>,
    next: i32,
    close: Option<TaskId>,
    pub lift: Lift,
}
impl<W> Default for WindowManager<W> {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            next: 1,
            close: None,
            lift: Lift::default(),
        }
    }
}

impl<W> WindowManager<W> {
    pub fn tasks(&self) -> &[Task<W>] {
        &self.tasks
    }
    pub fn index(&self, id: TaskId) -> Option<usize> {
        self.tasks.iter().position(|t| t.id == id)
    }
    pub fn settings_index(&self) -> Option<usize> {
        self.tasks
            .iter()
            .position(|t| matches!(t.content, Content::Settings))
    }
    pub fn view(&self) -> View {
        if let Some(task) = self.active() {
            View::Application(task.id)
        } else if self.lift.in_overview() {
            View::Overview
        } else if self.lift.home_visible() {
            View::Home
        } else {
            View::Transition
        }
    }
    pub fn active(&self) -> Option<&Task<W>> {
        self.tasks.get(self.lift.active_index()?)
    }
    pub fn find_window(&self, mut pred: impl FnMut(&W) -> bool) -> Option<TaskId> {
        self.tasks
            .iter()
            .find(|t| t.surface().is_some_and(&mut pred))
            .map(|t| t.id)
    }
    pub fn activate(&mut self, id: TaskId, now: Instant) -> bool {
        let Some(i) = self.index(id) else {
            return false;
        };
        self.lift.open_app(i, now);
        true
    }
    pub fn show_settings(&mut self, now: Instant) {
        let index = self.settings_index().unwrap_or_else(|| {
            let id = self.allocate();
            let index = self.tasks.len();
            self.tasks.push(Task {
                id,
                content: Content::Settings,
            });
            let progress = self.lift.progress;
            self.lift.remap(self.tasks.len(), 0., Some);
            self.lift.progress = progress;
            index
        });
        self.lift.open_app(index, now);
    }
    pub fn request_close(&mut self, id: TaskId) {
        if self.index(id).is_some() {
            self.close = Some(id);
        }
    }
    /// A client may reject close. Only remove built-ins synchronously.
    pub fn take_close(&mut self) -> Option<Content<W>>
    where
        W: Clone,
    {
        let swipe = self
            .lift
            .close_request
            .take()
            .and_then(|i| self.tasks.get(i))
            .map(|t| t.id);
        let id = self.close.take().or(swipe)?;
        let i = self.index(id)?;
        match &self.tasks[i].content {
            Content::Settings => {
                self.tasks.remove(i);
                self.lift
                    .remap(self.tasks.len(), 0., |old| (old != i).then_some(old));
                Some(Content::Settings)
            }
            window => Some(window.clone()),
        }
    }
    fn allocate(&mut self) -> TaskId {
        let id = TaskId(self.next);
        self.next = self.next.checked_add(1).expect("exhausted task IDs");
        id
    }
    /// Keep surviving tasks, including the built-in Settings card at the end.
    /// The nearest surviving card anchors a drag. A spring's target and a
    /// dismissal can belong to different cards and are remapped independently.
    pub fn sync(&mut self, roots: Vec<(WindowId, W)>) -> bool
    where
        W: Clone,
    {
        let old_windows = self.tasks.iter().filter_map(|t| match t.content {
            Content::Window(id, _) => Some(id),
            Content::Settings => None,
        });
        if old_windows.eq(roots.iter().map(|(id, _)| *id)) {
            return false;
        }
        let mut next = Vec::with_capacity(roots.len() + 1);
        for (window, surface) in roots {
            let id = self
                .tasks
                .iter()
                .find(|t| matches!(t.content,Content::Window(w,_) if w==window))
                .map(|t| t.id)
                .unwrap_or_else(|| self.allocate());
            next.push(Task {
                id,
                content: Content::Window(window, surface),
            });
        }
        if let Some(i) = self.settings_index() {
            next.push(self.tasks[i].clone());
        }
        let locate = |i: usize| {
            let task = self.tasks.get(i)?;
            next.iter().position(|t| t.id == task.id)
        };
        let row = self.lift.row;
        let shift = (0..self.tasks.len())
            .filter_map(|i| Some((i, locate(i)?)))
            .min_by(|(a, _), (b, _)| (*a as f64 - row).abs().total_cmp(&(*b as f64 - row).abs()))
            .map_or(0., |(old, new)| new as f64 - old as f64);
        self.lift.remap(next.len(), shift, locate);
        self.tasks = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::{collections::HashSet, time::Duration};

    type Model = WindowManager<u8>;
    fn roots(ids: &[u8]) -> Vec<(WindowId, u8)> {
        ids.iter().map(|&i| (WindowId(i.into()), i)).collect()
    }
    fn settle(wm: &mut Model, t: Instant) {
        wm.lift.animate(t + Duration::from_secs(2));
    }

    #[test]
    fn settings_survives_changes_and_gets_a_new_identity_on_reopen() {
        let mut wm = Model::default();
        let now = Instant::now();
        wm.show_settings(now);
        settle(&mut wm, now);
        let id = wm.active().unwrap().id;
        for windows in [&[1, 2][..], &[2, 3], &[3], &[]] {
            wm.sync(roots(windows));
            assert_eq!(wm.view(), View::Application(id));
            assert_eq!(wm.settings_index(), Some(windows.len()));
        }
        wm.request_close(id);
        assert!(matches!(wm.take_close(), Some(Content::Settings)));
        assert_eq!(wm.view(), View::Home);
        wm.show_settings(now);
        assert!(!wm.activate(id, now));
        wm.request_close(id);
        assert!(wm.take_close().is_none());
        assert_ne!(wm.tasks()[0].id, id);
    }

    #[test]
    fn close_follows_task_even_if_client_refuses_or_neighbor_disappears() {
        let mut wm = Model::default();
        wm.sync(roots(&[1, 2, 3]));
        let id = wm.tasks()[1].id;
        wm.request_close(id);
        wm.sync(roots(&[2, 3]));
        assert!(matches!(wm.take_close(), Some(Content::Window(_, 2))));
        assert_eq!(wm.index(id), Some(0));
        wm.request_close(id);
        wm.sync(roots(&[3, 4]));
        assert!(wm.take_close().is_none());
        assert!(!wm.activate(id, Instant::now()));
    }

    #[test]
    fn dismissal_tracks_the_dragged_card_through_mapping_changes() {
        for keep in [true, false] {
            let mut wm = Model::default();
            let start = Instant::now();
            wm.sync(roots(&[1, 2, 3]));
            wm.lift.center_card(1, start);
            settle(&mut wm, start);
            let t = start + Duration::from_secs(3);
            wm.lift.down(0.5, 0.5, 850., t);
            wm.lift.motion(0.5, 0.22, t + Duration::from_millis(100));
            wm.lift.up(t + Duration::from_millis(180));
            wm.sync(roots(if keep { &[2, 3] } else { &[1, 3] }));
            settle(&mut wm, t);
            if keep {
                assert!(matches!(wm.take_close(), Some(Content::Window(_, 2))));
            } else {
                assert!(wm.take_close().is_none());
            }
        }
    }

    #[test]
    fn tap_cannot_activate_a_replacement() {
        let mut wm = Model::default();
        let start = Instant::now();
        wm.sync(roots(&[1, 2]));
        wm.lift.center_card(0, start);
        settle(&mut wm, start);
        let t = start + Duration::from_secs(3);
        wm.lift.down(0.5, 0.5, 850., t);
        wm.sync(roots(&[2]));
        wm.lift.up(t + Duration::from_millis(40));
        settle(&mut wm, t);
        assert_eq!(wm.view(), View::Overview);
    }

    proptest! {
        #[test]
        fn identity_survives_topology_changes(ops in prop::collection::vec(0u8..=12,1..100)){
            verify(&ops)?;
        }
    }

    fn verify(ops: &[u8]) -> Result<(), TestCaseError> {
        let mut wm = Model::default();
        let mut seen = HashSet::new();
        let mut live = Vec::new();
        let mut now = Instant::now();
        for &op in ops {
            let before = wm.tasks().to_vec();
            match op {
                0..=7 => {
                    if let Some(i) = live.iter().position(|v| *v == op) {
                        live.remove(i);
                    } else {
                        live.push(op);
                    }
                    wm.sync(roots(&live));
                }
                8 => wm.show_settings(now),
                9 => {
                    if let Some(i) = wm.settings_index() {
                        wm.request_close(wm.tasks()[i].id);
                        wm.take_close();
                    }
                }
                10 => {
                    live.reverse();
                    wm.sync(roots(&live));
                }
                11 => {
                    if let Some(last) = wm.tasks().last() {
                        wm.activate(last.id, now);
                    }
                }
                _ => wm.lift.go_home(now),
            }
            now += Duration::from_millis(20);
            wm.lift.animate(now);
            let mut unique = HashSet::new();
            for task in wm.tasks() {
                prop_assert!(unique.insert(task.id));
                if let Some(old) = before.iter().find(|t| t.surface() == task.surface()) {
                    prop_assert_eq!(old.id, task.id);
                } else {
                    prop_assert!(seen.insert(task.id));
                }
            }
            prop_assert_eq!(
                wm.tasks()
                    .iter()
                    .filter_map(Task::surface)
                    .copied()
                    .collect::<Vec<_>>(),
                live.clone()
            );
            prop_assert!(wm.lift.active_index().is_none_or(|i| i < wm.tasks().len()));
        }
        Ok(())
    }
}
