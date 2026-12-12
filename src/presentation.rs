//! One outstanding submission per output. The desired scene stays in the
//! shell until the backend is ready. Never queue a second pre-rendered scene.
use std::{cell::RefCell, rc::Rc};

pub type DisplayedScene = Rc<RefCell<Presentation<Rc<crate::snapshot::SceneSnapshot>>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameId(u64);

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
