//! Single-CRTC state machine. Desired state may change at any point. Only a
//! completion can promote an accepted transaction to the displayed state.
use crate::dqe::Color;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeChange<M> {
    Keep,
    Enable(M),
    Switch(M),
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
    color_retry: Retry,
    mode_retry: Retry,
    pub frame_retry: Retry,
}

impl<M: Copy + Eq, B, F, P> Output<M, B, F, P> {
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
        let mode = match self.mode {
            None if !frame => return None, // never wake onto an old framebuffer
            None => Enable(self.target),
            Some(old) if old != self.target && self.mode_retry.ready(now) => Switch(self.target),
            Some(_) => Keep,
        };
        let color = self
            .desired_color
            .filter(|&c| self.color != Some(c) && self.color_retry.ready(now));
        let changes = Changes { mode, color };
        (frame || !changes.empty()).then_some(changes)
    }

    /// A rejected ioctl has no event. Isolate optional properties so a bad
    /// profile or rate cannot prevent a protected frame reaching the panel.
    pub fn attempt(
        &mut self,
        now: Instant,
        mut changes: Changes<M>,
        frame: bool,
        mut submit: impl FnMut(Changes<M>, Option<Color>) -> anyhow::Result<P>,
    ) -> anyhow::Result<Option<(Changes<M>, P)>> {
        loop {
            if changes.empty() && !frame {
                return Ok(None);
            }
            match submit(changes, self.color) {
                Ok(proof) => return Ok(Some((changes, proof))),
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
                Err(e) => {
                    if !self.frame_retry.failed(now) {
                        return Err(e.context("primary atomic request failed after retries"));
                    }
                    tracing::warn!(%e, "retry primary atomic request after backoff");
                    return Ok(None);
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
            ModeChange::Enable(mode) | ModeChange::Switch(mode) => {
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
        assert_eq!(result, None);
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
        let (sent, ()) = out
            .attempt(t, changes, true, |delta, _| {
                attempts.push(delta);
                anyhow::ensure!(delta.empty(), "invalid optional property");
                Ok(())
            })
            .unwrap()
            .unwrap();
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
            assert!(
                out.attempt(t, changes, false, |_, _| anyhow::bail!("bad profile"))
                    .unwrap()
                    .is_none()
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
        assert_eq!(sent, None);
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
}
