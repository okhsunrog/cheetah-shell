//! Optional readback, test socket and benchmark bookkeeping.
use super::{Compositor, frame::PreparedFrame};
use crate::{capture::Capture, input::control::Control, scheduler::Reason};
use anyhow::{Context as _, Result, ensure};
use smithay::backend::renderer::gles::GlesMapping;
use std::time::{Duration, Instant};
pub(super) struct Probes {
    pub control: Option<Control>,
    pub capture: Option<Capture>,
    pub bench: bool,
    pub intervals: Vec<u128>,
    previous_submit: Option<Instant>,
    test_mode: bool,
    pub trace: bool,
    pub timeline: Option<crate::timeline::Timeline>,
}

impl Probes {
    pub fn new(start: Instant, test_mode: bool, bench: bool, capture: Option<Capture>) -> Self {
        let trace = std::env::var_os("CHEETAH_TRACE_FRAMES").is_some();
        Self {
            test_mode,
            bench,
            capture,
            control: None,
            intervals: Vec::new(),
            previous_submit: None,
            trace,
            timeline: (test_mode || trace).then(|| crate::timeline::Timeline::new(start, trace)),
        }
    }
    pub fn count(&mut self, event: cheetah_shell::timing::Event) {
        if let Some(timeline) = &mut self.timeline {
            timeline.event(event);
        }
    }
    pub fn check_timeout(&self, start: Instant) -> Result<()> {
        ensure!(
            !self.bench || start.elapsed() < Duration::from_secs(90),
            "benchmark timed out waiting for live client frames"
        );
        ensure!(
            self.capture.is_none() || start.elapsed() < Duration::from_secs(15),
            "timed out waiting for animated frame-client"
        );
        Ok(())
    }
    pub fn done(&self) -> bool {
        self.intervals.len() == 360 || self.capture.as_ref().is_some_and(Capture::done)
    }
}

impl Compositor {
    pub(super) fn after_composition(
        &mut self,
        frame: &PreparedFrame,
        mapping: Option<GlesMapping>,
    ) -> Result<()> {
        let panel = frame.panel();
        let size = panel.output_size;
        let visible = &frame.snapshot().windows;
        let committed = frame.requests.has(Reason::Client);
        if self.probes.bench && committed && !visible.is_empty() {
            let now = Instant::now();
            if let Some(last) = self.probes.previous_submit.replace(now) {
                self.probes
                    .intervals
                    .push(now.duration_since(last).as_micros());
            }
            if self.probes.intervals.len() == 360 {
                println!(
                    "nested_size={}x{} submit_intervals_us={:?}",
                    size.w,
                    size.h,
                    &self.probes.intervals[120..]
                );
                return Ok(());
            }
        }
        // Mapping a readback makes the EGL context surfaceless. Do it only
        // after submitting the window surface.
        if let Some(ctl) = &mut self.probes.control {
            ctl.finish(&self.shell, &self.server, self.output.rotation, &self.bar);
        } else if let (Some(c), Some(mapping)) = (&mut self.probes.capture, mapping) {
            let first = c.first();
            c.record(
                self.backend.renderer().context("no GLES renderer")?,
                &mapping,
                size,
                &panel,
                visible[0].edge_to_edge,
            )?;
            if first {
                self.shell
                    .wm
                    .lift
                    .down(0.5, 0.98, self.shell.height_dp, Instant::now());
                // Hold at the detent. A slow PNG readback can otherwise span
                // the hold timer and change geometry between the two frames.
                let y =
                    0.98 - (1. - self.shell.wm.lift.card_scale() + self.shell.wm.lift.shelf) * 0.5;
                self.shell.wm.lift.motion(0.5, y, Instant::now());
            }
        }

        if self.probes.test_mode && self.probes.control.is_none() {
            self.probes.control = Some(Control::listen(
                &self.events.handle(),
                self.start,
                self.socket.to_string_lossy().into_owned(),
            )?);
        }
        if self.probes.capture.as_ref().is_some_and(Capture::done) {
            tracing::info!("frame check passed");
        }
        Ok(())
    }
}
