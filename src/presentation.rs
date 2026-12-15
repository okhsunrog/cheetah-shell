//! One outstanding submission per output. The desired scene stays in the
//! shell until the backend is ready. Never queue a second pre-rendered scene.
use std::{cell::RefCell, rc::Rc};

use smithay::{
    output::Output,
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    wayland::{
        compositor::{Cacheable, SurfaceData, with_states},
        presentation::PresentationFeedbackCachedState as Feedback,
    },
};

#[derive(Default)]
struct Generation(std::cell::Cell<u64>);

pub fn generation(states: &SurfaceData) -> u64 {
    states
        .data_map
        .get::<Generation>()
        .map_or(0, |generation| generation.0.get())
}

/// Only a real wl_surface.commit marks the pending slot. Smithay also
/// applies synchronized children when a parent alone is committed. A
/// synthetic visit has no marker and cannot replace the child's requests.
#[derive(Default)]
struct Commit {
    version: u64,
    feedback: Option<Feedback>,
}

impl Cacheable for Commit {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        Self {
            version: self.version,
            feedback: self.feedback.take(),
        }
    }

    fn merge_into(self, current: &mut Self, _: &DisplayHandle) {
        if self.feedback.is_some() {
            // Feedback::drop discards the superseded commit, even if the
            // replacement has no presentation request of its own.
            *current = self;
        }
    }
}

pub fn capture(surface: &WlSurface) {
    with_states(surface, |states| {
        let feedback = std::mem::take(states.cached_state.get::<Feedback>().pending());
        let mut slot = states.cached_state.get::<Commit>();
        let pending = slot.pending();
        pending.version = pending.version.wrapping_add(1);
        pending.feedback = Some(feedback);
    });
}

pub fn version(states: &SurfaceData) -> u64 {
    states.cached_state.get::<Commit>().current().version
}

pub fn take(states: &SurfaceData, version: u64) -> Option<Feedback> {
    let mut slot = states.cached_state.get::<Commit>();
    let current = slot.current();
    if current.version == version {
        current.feedback.take().filter(|f| !f.callbacks.is_empty())
    } else {
        None
    }
}

pub fn forget(surface: &WlSurface) {
    with_states(surface, |states| {
        states.cached_state.get::<Commit>().current().feedback = None;
        let generation = states.data_map.get_or_insert(Generation::default);
        generation.0.set(generation.0.get().wrapping_add(1));
    });
}

pub type Batch = (Output, Vec<Feedback>);

#[cfg(any(feature = "phone", test))]
pub fn presented(
    (output, callbacks): Batch,
    time: smithay::utils::Time<smithay::utils::Monotonic>,
    refresh: smithay::wayland::presentation::Refresh,
    seq: u64,
    flags: smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
) {
    let clock = smithay::utils::Clock::<smithay::utils::Monotonic>::new().id() as u32;
    for mut feedback in callbacks {
        for callback in feedback.callbacks.drain(..) {
            if callback.clk_id() == clock {
                callback.presented(&output, time, refresh, seq, flags);
            } else {
                callback.discarded();
            }
        }
    }
}

pub type DisplayedScene = Rc<RefCell<Presentation<Rc<crate::snapshot::SceneSnapshot>>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameId(u64);
impl FrameId {
    pub fn raw(self) -> u64 {
        self.0
    }
}

pub struct Presentation<T> {
    next: u64,
    pending: Option<(FrameId, T)>,
    shown: Option<(FrameId, T)>,
}

impl<T> Default for Presentation<T> {
    fn default() -> Self {
        Self {
            next: 0,
            pending: None,
            shown: None,
        }
    }
}

impl<T> Presentation<T> {
    pub fn shown(&self) -> Option<&T> {
        self.shown.as_ref().map(|(_, snapshot)| snapshot)
    }

    pub fn shown_id(&self) -> Option<FrameId> {
        self.shown.as_ref().map(|(id, _)| *id)
    }

    pub fn ready(&self) -> bool {
        self.pending.is_none()
    }

    /// Publish input-only changes without manufacturing a completion.
    pub fn update_metadata(&mut self, snapshot: T) {
        assert!(self.ready());
        self.shown
            .as_mut()
            .expect("metadata requires a shown frame")
            .1 = snapshot;
    }

    pub fn begin(&mut self, snapshot: T) -> FrameId {
        assert!(self.ready(), "submission while a frame is in flight");
        let id = FrameId(self.next);
        self.next += 1;
        self.pending = Some((id, snapshot));
        id
    }

    /// An ioctl rejected before acceptance cannot produce a completion.
    #[cfg(any(feature = "phone", test))]
    pub fn reject(&mut self, id: FrameId) {
        assert_eq!(self.pending.as_ref().map(|(pending, _)| *pending), Some(id));
        self.pending = None;
    }

    /// The caller must establish completion. A timer or an unrelated CRTC
    /// change cannot publish geometry or acknowledge a session lock.
    #[must_use]
    pub fn complete(&mut self, id: FrameId) -> bool {
        if self
            .pending
            .as_ref()
            .is_none_or(|(current, _)| *current != id)
        {
            return false;
        }
        self.shown = self.pending.take();
        true
    }

    /// Only forget routing metadata. Scanout buffers are owned by the backend.
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.shown = None;
    }
}

#[cfg(test)]
#[test]
fn rejected_submission_keeps_the_old_route_and_cannot_confirm_a_retry() {
    let mut frames = Presentation::default();
    let first = frames.begin(0);
    assert!(frames.complete(first));
    let failure = frames.begin(1);
    frames.reject(failure);
    assert_eq!(frames.shown(), Some(&0));
    let retry = frames.begin(2);
    assert!(!frames.complete(failure));
    assert!(frames.complete(retry));
    assert_eq!(frames.shown(), Some(&2));
}
