//! Coordinate client layout replies before composing an output. Unlike KMS
//! transactions, these may time out. They never retire a buffer or publish a frame.
use crate::scheduler::Requests;
use smithay::utils::{Logical, Serial, Size};
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_millis(300);

pub struct LayoutTransaction<K> {
    pending: HashMap<K, Serial>,
    layers: HashMap<K, Size<i32, Logical>>,
    waiting_layers: HashSet<K>,
    requested: HashSet<K>,
    fullscreen: HashSet<K>,
    deadline: Option<Instant>,
    deferred: Requests,
}

impl<K> Default for LayoutTransaction<K> {
    fn default() -> Self {
        Self {
            pending: HashMap::new(),
            layers: HashMap::new(),
            waiting_layers: HashSet::new(),
            requested: HashSet::new(),
            fullscreen: HashSet::new(),
            deadline: None,
            deferred: Requests::default(),
        }
    }
}

impl<K: Eq + Hash + Clone> LayoutTransaction<K> {
    pub fn request_fullscreen(&mut self, key: &K, value: bool) {
        if value {
            self.requested.insert(key.clone());
        } else {
            self.requested.remove(key);
        }
    }
    pub fn requested(&self, key: &K) -> bool {
        self.requested.contains(key)
    }
    pub fn fullscreen(&self, key: &K) -> bool {
        self.fullscreen.contains(key)
    }

    pub fn configure(&mut self, key: &K, serial: Serial) {
        self.pending.insert(key.clone(), serial);
    }
    // Called only from the commit hook. An ack on its own does not count.
    pub fn committed(&mut self, key: &K, serial: Option<Serial>) {
        if let Some(serial) = serial
            && self
                .pending
                .get(key)
                .is_some_and(|target| serial.is_no_older_than(target))
        {
            self.pending.remove(key);
        }
    }
    // Smithay sends layer configures inside LayerMap::arrange. Compare its
    // requested size with the state applied by the layer's post-commit hook.
    pub fn layer(
        &mut self,
        key: &K,
        target: Size<i32, Logical>,
        current: Option<Size<i32, Logical>>,
    ) {
        if self.layers.insert(key.clone(), target) != Some(target) {
            self.waiting_layers.insert(key.clone());
        }
        if current == Some(target) {
            self.waiting_layers.remove(key);
        }
    }
    pub fn remove(&mut self, key: &K) {
        self.pending.remove(key);
        self.layers.remove(key);
        self.waiting_layers.remove(key);
        self.requested.remove(key);
        self.fullscreen.remove(key);
    }
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.deadline.map(|d| d.saturating_duration_since(now))
    }
    pub fn cancel_wait(&mut self) {
        self.deadline = None;
        self.deferred = Requests::default();
    }

    /// The deadline belongs to the whole batch. New serials (including a
    /// reversal) replace old expectations without restarting that deadline.
    pub fn ready(
        &mut self,
        now: Instant,
        requests: &mut Requests,
        visible: impl Fn(&K) -> bool,
        interactive: bool,
    ) -> bool {
        let waiting = !self.waiting_layers.is_empty() || self.pending.keys().any(&visible);
        if waiting {
            let deadline = *self.deadline.get_or_insert(now + LIMIT);
            if now >= deadline {
                tracing::warn!(
                    windows = self.pending.keys().filter(|k| visible(k)).count(),
                    layers = self.waiting_layers.len(),
                    "layout deadline reached"
                );
                self.pending.retain(|key, _| !visible(key));
                self.waiting_layers.clear();
                self.deadline = None;
            } else if !interactive {
                self.deferred.merge(*requests);
                return false;
            }
            // Let a navigation gesture move the available buffers. Keep the
            // original deadline, even when the last input event is a release.
        } else {
            self.deadline = None;
        }
        requests.merge(std::mem::take(&mut self.deferred));
        self.fullscreen
            .retain(|k| self.pending.contains_key(k) || self.requested.contains(k));
        for key in &self.requested {
            if !self.pending.contains_key(key) {
                self.fullscreen.insert(key.clone());
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::Reason;
    #[test]
    fn visible_participants_publish_together() {
        let mut batch = LayoutTransaction::default();
        let now = Instant::now();
        let mut work = Requests::default();
        work.request(Reason::Output);
        for id in 1..=3 {
            batch.request_fullscreen(&id, true);
            batch.configure(&id, 10.into());
        }
        batch.layer(&4, (800, 240).into(), Some((400, 240).into()));
        let visible = |id: &i32| *id != 3;
        assert!(!batch.ready(now, &mut work, visible, false));
        let mut work = Requests::default();
        batch.committed(&1, Some(11.into()));
        batch.committed(&2, Some(10.into()));
        assert!(!batch.ready(now, &mut work, visible, false));
        assert!(!batch.fullscreen(&1));
        batch.layer(&4, (800, 240).into(), Some((800, 240).into()));
        assert!(batch.ready(now, &mut work, visible, false));
        assert!(work.has(Reason::Output));
        assert!(batch.fullscreen(&1) && batch.fullscreen(&2) && !batch.fullscreen(&3));
        assert!(batch.timeout(now).is_none());
    }
    #[test]
    fn superseded_and_unresponsive_participants_do_not_extend_deadline() {
        let mut b = LayoutTransaction::default();
        let t = Instant::now();
        let mut w = Requests::default();
        b.configure(&1, u32::MAX.into());
        b.request_fullscreen(&1, true);
        b.layer(&2, (100, 200).into(), None);
        assert!(!b.ready(t, &mut w, |_| true, false));
        b.configure(&1, 2.into());
        b.committed(&1, Some(u32::MAX.into()));
        b.committed(&1, None);
        assert!(!b.ready(t + LIMIT / 2, &mut w, |_| true, false));
        assert_eq!(b.timeout(t + LIMIT / 2), Some(LIMIT / 2));
        assert!(b.ready(t + LIMIT, &mut w, |_| true, false));
        assert!(b.fullscreen(&1));
        b.layer(&2, (100, 200).into(), None);
        assert!(b.ready(t + LIMIT, &mut w, |_| true, false));
        assert!(b.timeout(t + LIMIT).is_none());
    }
    #[test]
    fn disappearance_and_interaction_release_the_frame() {
        let mut b = LayoutTransaction::default();
        let t = Instant::now();
        let mut w = Requests::default();
        b.configure(&1, 7.into());
        b.request_fullscreen(&1, true);
        assert!(!b.ready(t, &mut w, |_| true, false));
        assert!(b.ready(t, &mut w, |_| true, true));
        assert!(!b.fullscreen(&1));
        assert_eq!(b.timeout(t), Some(LIMIT));
        b.remove(&1);
        assert!(b.ready(t, &mut w, |_| true, false));
        assert!(!b.requested(&1));
    }
}
