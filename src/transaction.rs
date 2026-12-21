//! Single-CRTC state machine. Desired state may change at any point. Only a
//! completion can promote an accepted transaction to the displayed state.
use crate::dqe::Color;
use std::time::{Duration, Instant};

/// Modes of one pixel size can replace each other under the same framebuffer.
pub trait Extent {
    fn extent(&self) -> (u16, u16);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeChange<M> {
    Keep,
    Enable(M),
    /// Another refresh rate at the displayed size.
    Switch(M),
    /// Another pixel size on the active CRTC. Only a frame of that size can
    /// carry it.
    Resize(M),
    /// Enable or change to this mode after the panel failed the previous
    /// one, and set the connector's link-status back to GOOD. Only legacy
    /// setCrtc resets that property in the kernel. Writing it makes the
    /// request a full modeset.
    Retrain(M),
    Disable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changes<M> {
    pub mode: ModeChange<M>,
    pub color: Option<Color>,
}

impl<M> Changes<M> {
    pub fn empty(&self) -> bool {
        matches!(self.mode, ModeChange::Keep) && self.color.is_none()
    }
}

pub struct OutputTransaction<M, B, F> {
    pub changes: Changes<M>,
    pub frame: Option<(B, F)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Attempt<M, P> {
    /// The kernel took these changes. Record them and the proof of the
    /// request with [`Output::accepted`].
    Sent(Changes<M>, P),
    /// Nothing is in flight. A required part waits for its retry time.
    Deferred,
    /// The kernel refused the mode of another size. The frame drawn for it
    /// fits no other mode and the panel still shows the previous one.
    Refused,
}

#[derive(Default)]
pub struct Retry {
    attempts: usize,
    due: Option<Instant>,
}

impl Retry {
    pub fn failed(&mut self, now: Instant) -> bool {
        self.due = [50, 250, 1000]
            .get(self.attempts)
            .map(|&ms| now + Duration::from_millis(ms));
        self.attempts += 1;
        self.due.is_some()
    }

    pub fn ready(&self, now: Instant) -> bool {
        self.attempts == 0 || self.due.is_some_and(|t| t <= now)
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.due.map(|t| t.saturating_duration_since(now))
    }
}

// Ten times the normal gs-decon flip timeout. Recheck a slow out-fence
// twice without turning an unresponsive CRTC into a polling loop.
const WATCH: Duration = Duration::from_secs(1);

struct Pending<M, B, F, P> {
    tx: OutputTransaction<M, B, F>,
    proof: P,
    since: Instant,
    check: Option<Instant>,
    attempts: usize,
}

pub struct Output<M, B, F, P = ()> {
    pub powered: bool,
    target: M,
    desired_color: Option<Color>,
    pub mode: Option<M>,
    pub color: Option<Color>,
    known_off: bool,
    pub displayed: Option<B>,
    pending: Option<Pending<M, B, F, P>>,
    // The flip was retired without a usable event. Hold both candidate
    // buffers until a fresh modeset completes.
    retained: Option<B>,
    stale: bool,
    retrain: bool,
    color_retry: Retry,
    mode_retry: Retry,
    pub frame_retry: Retry,
}

impl<M: Copy + Eq + Extent, B, F, P> Output<M, B, F, P> {
    pub fn new(target: M) -> Self {
        Self {
            powered: true,
            target,
            desired_color: None,
            mode: None,
            color: None,
            known_off: false,
            displayed: None,
            pending: None,
            retained: None,
            stale: false,
            retrain: false,
            color_retry: Retry::default(),
            mode_retry: Retry::default(),
            frame_retry: Retry::default(),
        }
    }

    pub fn configure(&mut self, target: M, color: Option<Color>) {
        if self.target != target {
            self.mode_retry = Retry::default();
            self.target = target;
        }
        if self.desired_color != color {
            self.color_retry = Retry::default();
            self.desired_color = color;
        }
    }

    /// The connector reported a failed link. The next frame also resets
    /// link-status. This survives power and seat changes until it is sent.
    pub fn retrain(&mut self) {
        self.retrain = true;
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if let Some(pending) = &self.pending {
            return pending
                .check
                .map(|deadline| deadline.saturating_duration_since(now));
        }
        if !self.frame_retry.ready(now) {
            return self.frame_retry.timeout(now);
        }
        if !self.powered {
            return None;
        }
        [self.mode_retry.timeout(now), self.color_retry.timeout(now)]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn plan(&self, now: Instant, frame: bool) -> Option<Changes<M>> {
        use ModeChange::*;
        if self.busy() || !self.frame_retry.ready(now) {
            return None;
        }
        if !self.powered {
            return (!frame && !self.known_off).then_some(Changes {
                mode: Disable,
                color: None,
            });
        }
        if self.mode.is_none() && !frame {
            return None; // never wake onto an old framebuffer
        }
        let mode = if self.retrain && frame {
            Retrain(self.target)
        } else {
            self.change(now, frame)
        };
        let color = self
            .desired_color
            .filter(|&c| self.color != Some(c) && self.color_retry.ready(now));
        let changes = Changes { mode, color };
        (frame || !changes.empty()).then_some(changes)
    }

    fn change(&self, now: Instant, frame: bool) -> ModeChange<M> {
        use ModeChange::*;
        match self.mode {
            None => Enable(self.target),
            // The backend draws every frame for the target size. That frame
            // cannot be shown without the mode, nor the mode without it.
            Some(old) if old.extent() != self.target.extent() => {
                if frame {
                    Resize(self.target)
                } else {
                    Keep
                }
            }
            Some(old) if old != self.target && self.mode_retry.ready(now) => Switch(self.target),
            Some(_) => Keep,
        }
    }

    /// A rejected ioctl has no event. Isolate optional properties so a bad
    /// profile or rate cannot prevent a protected frame reaching the panel.
    /// A refused size leaves the displayed state untouched. The backend
    /// must return to that size before it draws again.
    pub fn attempt(
        &mut self,
        now: Instant,
        mut changes: Changes<M>,
        frame: bool,
        mut submit: impl FnMut(Changes<M>, Option<Color>) -> anyhow::Result<P>,
    ) -> anyhow::Result<Attempt<M, P>> {
        loop {
            if changes.empty() && !frame {
                return Ok(Attempt::Deferred);
            }
            match submit(changes, self.color) {
                Ok(proof) => return Ok(Attempt::Sent(changes, proof)),
                Err(e) if changes.color.is_some() => {
                    let retry = self.color_retry.failed(now);
                    tracing::warn!(%e, retry, "atomic update rejected, deferring DQE");
                    changes.color = None;
                }
                Err(e) if matches!(changes.mode, ModeChange::Switch(_)) => {
                    let retry = self.mode_retry.failed(now);
                    tracing::warn!(%e, retry, "atomic update rejected, retaining displayed mode");
                    changes.mode = ModeChange::Keep;
                }
                Err(e) if matches!(changes.mode, ModeChange::Retrain(_)) => {
                    // Without the link reset this is the ordinary change. Its
                    // completion leads to another look at link-status.
                    tracing::error!(%e, "atomic link recovery rejected, sending the mode alone");
                    self.retrain = false;
                    changes.mode = self.change(now, frame);
                }
                Err(e) if matches!(changes.mode, ModeChange::Resize(_)) => {
                    tracing::error!(%e, "atomic resolution switch rejected, retaining displayed mode");
                    return Ok(Attempt::Refused);
                }
                Err(e) => {
                    if !self.frame_retry.failed(now) {
                        return Err(e.context("primary atomic request failed after retries"));
                    }
                    tracing::warn!(%e, "retry primary atomic request after backoff");
                    return Ok(Attempt::Deferred);
                }
            }
        }
    }

    pub fn accepted(&mut self, now: Instant, proof: P, tx: OutputTransaction<M, B, F>) {
        assert!(!self.busy());
        self.frame_retry = Retry::default();
        self.pending = Some(Pending {
            tx,
            proof,
            since: now,
            check: Some(now + WATCH),
            attempts: 0,
        });
    }

    /// Probe after dispatch. Only a signalled CRTC fence followed by a
    /// drained DRM queue can retire a missing event. Never infer display
    /// from a timeout, return feedback or complete the presentation here.
    pub fn recover(
        &mut self,
        now: Instant,
        retired: impl FnOnce(&P) -> anyhow::Result<bool>,
    ) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        if pending.check.is_none_or(|t| t > now) {
            return false;
        }
        let waited_ms = now.saturating_duration_since(pending.since).as_millis() as u64;
        if self.retained.is_some() {
            pending.check = None;
            tracing::error!(
                waited_ms,
                "recovery flip still missing, keeping all buffers pinned"
            );
            return false;
        }
        pending.check = [2, 5]
            .get(pending.attempts)
            .map(|&seconds| now + Duration::from_secs(seconds));
        pending.attempts += 1;
        match retired(&pending.proof) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    waited_ms,
                    frame = pending.tx.frame.is_some(),
                    stale = self.stale,
                    retry = pending.check.is_some(),
                    "missing CRTC event without a signalled out-fence"
                );
                return false;
            }
            Err(error) => {
                tracing::warn!(%error,waited_ms,retry=pending.check.is_some(),"cannot establish CRTC retirement");
                return false;
            }
        }
        let pending = self.pending.take().unwrap();
        self.retained = pending.tx.frame.map(|(buffer, _)| buffer);
        self.reset();
        tracing::warn!(
            waited_ms,
            "retired missing CRTC event, requesting a fresh modeset"
        );
        true
    }

    pub fn complete(&mut self) -> Option<F> {
        let tx = self.pending.take()?.tx;
        if tx.frame.is_some() {
            self.retained = None;
        }
        if std::mem::take(&mut self.stale) {
            // The old flip still retires its previous buffer. The new one
            // stays pinned until a fresh enable or disable completes.
            if let Some((buffer, _)) = tx.frame {
                self.displayed = Some(buffer);
            }
            return None;
        }
        match tx.changes.mode {
            ModeChange::Keep => {}
            ModeChange::Enable(mode)
            | ModeChange::Switch(mode)
            | ModeChange::Resize(mode)
            | ModeChange::Retrain(mode) => {
                self.retrain &= !matches!(tx.changes.mode, ModeChange::Retrain(_));
                self.mode = Some(mode);
                self.known_off = false;
                self.mode_retry = Retry::default();
            }
            ModeChange::Disable => self.disabled(),
        }
        if let Some(color) = tx.changes.color {
            self.color = Some(color);
            self.color_retry = Retry::default();
        }
        let (buffer, feedback) = tx.frame?;
        self.displayed = Some(buffer);
        Some(feedback)
    }

    pub fn disabled(&mut self) {
        assert!(!self.busy());
        self.reset();
        self.known_off = true;
        self.displayed = None;
        self.retained = None;
    }

    /// The DRM notifier identifies only the CRTC. Keep the outstanding slot
    /// occupied across seat loss until completion or proven retirement.
    pub fn reset(&mut self) {
        self.stale = self.busy();
        if let Some(pending) = &mut self.pending {
            // Resume may restore permission to verify a stalled output.
            pending.attempts = 0;
            pending.check = Some(pending.since + WATCH);
        }
        self.known_off = false;
        self.mode = None;
        self.color = None;
        self.color_retry = Retry::default();
        self.mode_retry = Retry::default();
        self.frame_retry = Retry::default();
    }
}

#[cfg(test)]
mod tests {
    use super::{ModeChange::*, *};
    type TestOutput = Output<u16, &'static str, u32>;
    // Width and refresh rate.
    type Timing = (u16, u16);
    type SizedOutput = Output<Timing, &'static str, u32>;

    impl Extent for u16 {
        fn extent(&self) -> (u16, u16) {
            (1440, 3120)
        }
    }

    impl Extent for Timing {
        fn extent(&self) -> (u16, u16) {
            (self.0, self.0 / 6 * 13)
        }
    }

    fn color(profile: i32) -> Color {
        Color::new(&crate::display::parse(&format!("profile={profile}")), 12)
    }

    fn active(now: Instant) -> TestOutput {
        let mut output = TestOutput::new(60);
        output.configure(60, Some(color(1)));
        assert_eq!(output.plan(now, false), None);
        let changes = output.plan(now, true).unwrap();
        assert_eq!(changes.mode, Enable(60));
        assert_eq!(changes.color, Some(color(1)));
        output.accepted(
            now,
            (),
            OutputTransaction {
                changes,
                frame: Some(("direct", 1)),
            },
        );
        assert_eq!(output.mode, None);
        assert_eq!(output.color, None);
        assert_eq!(output.complete(), Some(1));
        assert_eq!(output.plan(now, false), None);
        assert_eq!(output.timeout(now), None);
        output
    }

    #[test]
    fn rate_and_color_can_share_a_frame_and_a_reversal_survives_the_flip() {
        let t = Instant::now();
        let mut out = active(t);
        out.configure(120, Some(color(0)));
        let changes = out.plan(t, true).unwrap();
        assert_eq!(
            changes,
            Changes {
                mode: Switch(120),
                color: Some(color(0))
            }
        );
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("gbm", 2)),
            },
        );
        out.configure(60, Some(color(1)));
        assert_eq!(out.plan(t, true), None);
        assert_eq!(out.displayed, Some("direct"));
        assert_eq!(out.mode, Some(60));
        assert_eq!(out.complete(), Some(2));
        assert_eq!(out.displayed, Some("gbm"));
        assert_eq!(out.mode, Some(120));
        let changes = out.plan(t, false).unwrap();
        assert_eq!(
            changes,
            Changes {
                mode: Switch(60),
                color: Some(color(1))
            }
        );
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: None,
            },
        );
        assert_eq!(out.complete(), None);
        assert_eq!(out.mode, Some(60));
        assert_eq!(out.displayed, Some("gbm"));
        assert_eq!(out.plan(t, false), None);
    }

    #[test]
    fn color_only_retry_does_not_replace_the_direct_buffer_or_send_feedback() {
        let t = Instant::now();
        let mut out = active(t);
        out.configure(60, Some(color(2)));
        let changes = out.plan(t, false).unwrap();
        assert_eq!(changes.mode, Keep);
        let result = out
            .attempt(t, changes, false, |_, _| anyhow::bail!("busy"))
            .unwrap();
        assert_eq!(result, Attempt::Deferred);
        assert_eq!(out.color, Some(color(1)));
        assert!(!out.busy());
        assert_eq!(out.plan(t, false), None);
        let wait = out.timeout(t).unwrap();
        assert!(!wait.is_zero());
        let next = out.plan(t + wait, false).unwrap();
        assert_eq!(next, changes);
        out.accepted(
            t + wait,
            (),
            OutputTransaction {
                changes: next,
                frame: None,
            },
        );
        assert_eq!(out.timeout(t + wait), Some(WATCH));
        assert_eq!(out.plan(t + wait, true), None);
        assert_eq!(out.complete(), None);
        assert_eq!(out.color, Some(color(2)));
        assert_eq!(out.displayed, Some("direct"));
        assert_eq!(out.timeout(t + wait), None);
    }

    #[test]
    fn bad_optional_properties_do_not_block_a_lock_frame() {
        let t = Instant::now();
        let mut out = active(t);
        out.configure(120, Some(color(2)));
        let mut attempts = vec![];
        let changes = out.plan(t, true).unwrap();
        let result = out
            .attempt(t, changes, true, |delta, _| {
                attempts.push(delta);
                anyhow::ensure!(delta.empty(), "invalid optional property");
                Ok(())
            })
            .unwrap();
        let Attempt::Sent(sent, ()) = result else {
            panic!("{result:?}")
        };
        assert_eq!(attempts.len(), 3);
        assert!(sent.empty());
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: sent,
                frame: Some(("black", 2)),
            },
        );
        assert_eq!(out.complete(), Some(2));
        assert_eq!(out.displayed, Some("black"));
        assert_eq!(out.mode, Some(60));
        assert_eq!(out.color, Some(color(1)));
        assert_eq!(out.plan(t, false), None);
        assert_eq!(out.plan(t + Duration::from_secs(1), false), Some(changes));
    }

    #[test]
    fn persistent_rejection_stops_until_a_new_request_or_reset() {
        let mut t = Instant::now();
        let mut out = active(t);
        out.configure(60, Some(color(2)));
        for delay in [Some(50), Some(250), Some(1000), None] {
            let changes = out.plan(t, false).unwrap();
            assert_eq!(
                out.attempt(t, changes, false, |_, _| anyhow::bail!("bad profile"))
                    .unwrap(),
                Attempt::Deferred
            );
            assert_eq!(out.timeout(t), delay.map(Duration::from_millis));
            t += Duration::from_millis(delay.unwrap_or(5000));
        }
        assert_eq!(out.plan(t, false), None);
        out.configure(60, Some(color(0)));
        assert!(out.plan(t, false).is_some());
    }

    #[test]
    fn rejected_primary_request_keeps_the_old_frame_and_schedules_one_retry() {
        let t = Instant::now();
        let mut out = active(t);
        let changes = out.plan(t, true).unwrap();
        let sent = out
            .attempt(t, changes, true, |_, _| anyhow::bail!("busy"))
            .unwrap();
        assert_eq!(sent, Attempt::Deferred);
        assert!(!out.busy());
        assert_eq!(out.displayed, Some("direct"));
        let wake = t + out.timeout(t).unwrap();
        assert_eq!(out.plan(wake - Duration::from_nanos(1), true), None);
        assert_eq!(out.plan(wake, true), Some(changes));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("retry", 3)),
            },
        );
        assert_eq!(out.complete(), Some(3));
        assert_eq!(out.timeout(wake), None);
    }

    #[test]
    fn dpms_waits_for_the_frame_and_replays_calibration_on_wake() {
        let t = Instant::now();
        let mut out = active(t);
        let changes = out.plan(t, true).unwrap();
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("gbm", 2)),
            },
        );
        out.powered = false;
        assert_eq!(out.plan(t, false), None);
        assert_eq!(out.complete(), Some(2));
        let off = out.plan(t, false).unwrap();
        assert_eq!(off.mode, Disable);
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: off,
                frame: None,
            },
        );
        assert_eq!(out.displayed, Some("gbm"));
        assert_eq!(out.complete(), None);
        assert_eq!(out.displayed, None);
        assert_eq!(out.color, None);
        assert_eq!(out.plan(t, false), None);
        out.powered = true;
        assert_eq!(out.plan(t, false), None);
        assert_eq!(
            out.plan(t, true),
            Some(Changes {
                mode: Enable(60),
                color: Some(color(1))
            })
        );
    }

    #[test]
    fn a_deadline_alone_never_confirms_or_releases_a_frame() {
        let t = Instant::now();
        let mut out = active(t);
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: out.plan(t, true).unwrap(),
                frame: Some(("protected", 2)),
            },
        );
        assert_eq!(out.timeout(t), Some(WATCH));
        assert!(
            !out.recover(t + WATCH - Duration::from_nanos(1), |_| panic!(
                "premature probe"
            ))
        );
        assert!(!out.recover(t + WATCH, |_| Ok(false)));
        assert_eq!(out.timeout(t + WATCH), Some(Duration::from_secs(2)));
        assert!(!out.recover(t + Duration::from_secs(3), |_| anyhow::bail!(
            "queue not drained"
        )));
        assert!(!out.recover(t + Duration::from_secs(8), |_| Ok(false)));
        assert_eq!(out.timeout(t + Duration::from_secs(9)), None);
        assert!(out.busy());
        assert_eq!(out.displayed, Some("direct"));
        assert_eq!(out.plan(t + Duration::from_secs(10), true), None);
        assert_eq!(out.complete(), Some(2));
        assert!(!out.recover(t + Duration::from_secs(20), |_| panic!("already completed")));
    }

    #[test]
    fn lost_flip_discards_feedback_and_retains_both_buffers_until_replacement() {
        use std::rc::Rc;
        let t = Instant::now();
        let mut out = Output::<u16, _, _, u64>::new(120);
        let feedback = Rc::new(1);
        let buffer = Rc::new("unconfirmed");
        let previous = Rc::new("confirmed");
        out.accepted(
            t,
            12,
            OutputTransaction {
                changes: out.plan(t, true).unwrap(),
                frame: Some((previous.clone(), Rc::new(0))),
            },
        );
        assert_eq!(*out.complete().unwrap(), 0);
        out.accepted(
            t,
            13,
            OutputTransaction {
                changes: out.plan(t, true).unwrap(),
                frame: Some((buffer.clone(), feedback.clone())),
            },
        );
        out.configure(60, Some(color(1)));
        assert!(out.recover(t + WATCH, |proof| {
            assert_eq!(*proof, 13);
            Ok(true)
        }));
        assert_eq!(out.mode, None);
        assert_eq!(out.color, None);
        assert_eq!(out.complete(), None);
        assert_eq!(Rc::strong_count(&feedback), 1);
        assert_eq!(Rc::strong_count(&buffer), 2);
        assert_eq!(Rc::strong_count(&previous), 2);
        assert_eq!(out.plan(t + WATCH, false), None);
        let changes = out.plan(t + WATCH, true).unwrap();
        assert_eq!(changes.mode, Enable(60));
        assert_eq!(changes.color, Some(color(1)));
        out.accepted(
            t + WATCH,
            14,
            OutputTransaction {
                changes,
                frame: Some((Rc::new("new"), Rc::new(2))),
            },
        );
        // Another lost event must not release either old candidate or
        // consume an unbounded number of swapchain slots.
        assert!(!out.recover(t + WATCH * 2, |_| panic!("no second forced retirement")));
        assert!(out.busy());
        assert_eq!(out.timeout(t + WATCH * 2), None);
        assert_eq!(Rc::strong_count(&buffer), 2);
        assert_eq!(Rc::strong_count(&previous), 2);
        assert_eq!(*out.complete().unwrap(), 2);
        assert_eq!(Rc::strong_count(&buffer), 1);
        assert_eq!(Rc::strong_count(&previous), 1);
        assert_eq!(out.mode, Some(60));
    }

    #[test]
    fn resume_can_recheck_a_stale_property_change_before_disabling() {
        let t = Instant::now();
        let mut out = active(t);
        out.configure(120, None);
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: out.plan(t, false).unwrap(),
                frame: None,
            },
        );
        out.powered = false;
        out.reset();
        assert!(out.recover(t + WATCH, |_| Ok(true)));
        assert_eq!(out.displayed, Some("direct"));
        assert_eq!(out.mode, None);
        let changes = out.plan(t + WATCH, false).unwrap();
        assert_eq!(changes.mode, Disable);
        out.accepted(
            t + WATCH,
            (),
            OutputTransaction {
                changes,
                frame: None,
            },
        );
        assert_eq!(out.complete(), None);
        assert_eq!(out.displayed, None);
        assert_eq!(out.plan(t + WATCH, false), None);
    }

    #[test]
    fn seat_reset_quarantines_old_event_and_keeps_scanout_pinned() {
        let t = Instant::now();
        let mut out = active(t);
        let changes = out.plan(t, true).unwrap();
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("old seat", 2)),
            },
        );
        out.reset();
        assert_eq!(out.plan(t, true), None);
        assert_eq!(out.complete(), None);
        assert_eq!(out.displayed, Some("old seat"));
        let changes = out.plan(t, true).unwrap();
        assert_eq!(changes.mode, Enable(60));
        assert!(changes.color.is_some());
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("protected", 3)),
            },
        );
        assert_eq!(out.complete(), Some(3));
        assert_eq!(out.displayed, Some("protected"));
    }

    const FULL: Timing = (1440, 60);
    const SMALL: Timing = (1080, 60);
    const SMALL_FAST: Timing = (1080, 120);

    fn full(now: Instant) -> SizedOutput {
        let mut output = SizedOutput::new(FULL);
        output.configure(FULL, Some(color(1)));
        let changes = output.plan(now, true).unwrap();
        assert_eq!(changes.mode, Enable(FULL));
        output.accepted(
            now,
            (),
            OutputTransaction {
                changes,
                frame: Some(("full", 1)),
            },
        );
        assert_eq!(output.complete(), Some(1));
        output
    }

    #[test]
    fn resolution_rides_on_a_frame_of_the_new_size_and_then_releases_the_old_buffer() {
        let t = Instant::now();
        let mut out = full(t);
        out.configure(SMALL_FAST, Some(color(1)));
        // The current framebuffer cannot take a mode of another size.
        assert_eq!(out.plan(t, false), None);
        assert_eq!(out.timeout(t), None);
        out.configure(SMALL_FAST, Some(color(2)));
        assert_eq!(
            out.plan(t, false),
            Some(Changes {
                mode: Keep,
                color: Some(color(2))
            })
        );
        let changes = out.plan(t, true).unwrap();
        assert_eq!(
            changes,
            Changes {
                mode: Resize(SMALL_FAST),
                color: Some(color(2))
            }
        );
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("small", 2)),
            },
        );
        // Both sizes stay allocated only until the switch completes.
        assert_eq!(out.displayed, Some("full"));
        assert_eq!(out.mode, Some(FULL));
        assert_eq!(out.plan(t, true), None);
        assert_eq!(out.complete(), Some(2));
        assert_eq!(out.displayed, Some("small"));
        assert_eq!(out.mode, Some(SMALL_FAST));
        assert_eq!(out.color, Some(color(2)));
        assert_eq!(out.plan(t, false), None);
        // A rate at the new size is again a property of the same framebuffer.
        out.configure(SMALL, Some(color(2)));
        let changes = out.plan(t, false).unwrap();
        assert_eq!(changes.mode, Switch(SMALL));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: None,
            },
        );
        assert_eq!(out.complete(), None);
        assert_eq!(out.mode, Some(SMALL));
        assert_eq!(out.displayed, Some("small"));
    }

    #[test]
    fn refused_resolution_changes_nothing_and_does_not_delay_the_next_frame() {
        let t = Instant::now();
        let mut out = full(t);
        out.configure(SMALL, Some(color(2)));
        let changes = out.plan(t, true).unwrap();
        let mut attempts = vec![];
        let result = out
            .attempt(t, changes, true, |delta, _| {
                attempts.push(delta);
                anyhow::bail!("no seamless switch")
            })
            .unwrap();
        assert_eq!(result, Attempt::Refused);
        // Never offer the frame of the new size to the old mode.
        assert_eq!(
            attempts,
            [
                changes,
                Changes {
                    mode: Resize(SMALL),
                    color: None
                }
            ]
        );
        assert!(!out.busy());
        assert_eq!(out.mode, Some(FULL));
        assert_eq!(out.color, Some(color(1)));
        assert_eq!(out.displayed, Some("full"));
        // The backend returns to the displayed size and draws again at once.
        out.configure(FULL, Some(color(2)));
        assert_eq!(
            out.plan(t, true),
            Some(Changes {
                mode: Keep,
                color: None
            })
        );
        let wait = out.timeout(t).unwrap();
        assert_eq!(
            out.plan(t + wait, false),
            Some(Changes {
                mode: Keep,
                color: Some(color(2))
            })
        );
    }

    #[test]
    fn selected_resolution_survives_dpms_and_seat_loss() {
        let t = Instant::now();
        let mut out = full(t);
        out.configure(SMALL, Some(color(1)));
        let changes = out.plan(t, true).unwrap();
        assert_eq!(changes.mode, Resize(SMALL));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("small", 2)),
            },
        );
        // The old event still retires the full-size buffer.
        out.reset();
        assert_eq!(out.complete(), None);
        assert_eq!(out.displayed, Some("small"));
        assert_eq!(out.mode, None);
        assert_eq!(out.plan(t, false), None);
        let changes = out.plan(t, true).unwrap();
        assert_eq!(changes.mode, Enable(SMALL));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("resumed", 3)),
            },
        );
        assert_eq!(out.complete(), Some(3));
        out.powered = false;
        let off = out.plan(t, false).unwrap();
        assert_eq!(off.mode, Disable);
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: off,
                frame: None,
            },
        );
        assert_eq!(out.complete(), None);
        assert_eq!(out.displayed, None);
        out.powered = true;
        out.configure(SMALL_FAST, Some(color(1)));
        assert_eq!(out.plan(t, true).unwrap().mode, Enable(SMALL_FAST));
    }

    fn small(now: Instant) -> SizedOutput {
        let mut out = full(now);
        out.configure(SMALL, Some(color(1)));
        let changes = out.plan(now, true).unwrap();
        // A requested switch never writes link-status.
        assert_eq!(changes.mode, Resize(SMALL));
        out.accepted(
            now,
            (),
            OutputTransaction {
                changes,
                frame: Some(("small", 2)),
            },
        );
        assert_eq!(out.complete(), Some(2));
        out
    }

    #[test]
    fn only_the_way_back_from_a_failed_link_resets_it_and_only_once() {
        let t = Instant::now();
        let mut out = small(t);
        // The panel failed SMALL. The backend draws for FULL again.
        out.retrain();
        out.configure(FULL, Some(color(1)));
        // The reset needs the modeset, and that needs a frame of its size.
        assert_eq!(out.plan(t, false), None);
        let changes = out.plan(t, true).unwrap();
        assert_eq!(changes.mode, Retrain(FULL));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes,
                frame: Some(("back", 3)),
            },
        );
        assert_eq!(out.mode, Some(SMALL));
        assert_eq!(out.complete(), Some(3));
        assert_eq!(out.mode, Some(FULL));
        assert_eq!(out.displayed, Some("back"));
        assert_eq!(out.plan(t, true).unwrap().mode, Keep);
        out.configure(SMALL, Some(color(1)));
        assert_eq!(out.plan(t, true).unwrap().mode, Resize(SMALL));
        // A reset that has not been sent yet survives sleep. Waking is then
        // the modeset that carries it.
        let mut out = small(t);
        out.retrain();
        out.configure(FULL, Some(color(1)));
        out.powered = false;
        let off = out.plan(t, false).unwrap();
        assert_eq!(off.mode, Disable);
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: off,
                frame: None,
            },
        );
        assert_eq!(out.complete(), None);
        out.powered = true;
        assert_eq!(out.plan(t, false), None);
        assert_eq!(out.plan(t, true).unwrap().mode, Retrain(FULL));
    }

    #[test]
    fn a_refused_link_reset_still_returns_to_the_previous_size() {
        let t = Instant::now();
        let mut out = small(t);
        out.retrain();
        out.configure(FULL, Some(color(1)));
        let changes = out.plan(t, true).unwrap();
        let mut attempts = vec![];
        let result = out
            .attempt(t, changes, true, |delta, _| {
                attempts.push(delta.mode);
                anyhow::ensure!(!matches!(delta.mode, Retrain(_)), "full modeset refused");
                Ok(())
            })
            .unwrap();
        assert_eq!(attempts, [Retrain(FULL), Resize(FULL)]);
        let Attempt::Sent(sent, ()) = result else {
            panic!("{result:?}")
        };
        assert_eq!(sent.mode, Resize(FULL));
        out.accepted(
            t,
            (),
            OutputTransaction {
                changes: sent,
                frame: Some(("back", 3)),
            },
        );
        assert_eq!(out.complete(), Some(3));
        assert_eq!(out.mode, Some(FULL));
        // The reset is not offered again with every frame.
        assert_eq!(out.plan(t, true).unwrap().mode, Keep);
    }
}
