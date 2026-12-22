//! Optional frame instrumentation. The scheduler never consumes debug timings.
mod gpu;
use crate::{presentation::FrameId, scheduler::Requests};
use cheetah_shell::timing::{Event, Frame, MARKER, Path, Report};
use smithay::backend::renderer::gles::ffi::Gles2;
use std::time::Instant;

pub struct Measurement {
    pub id: FrameId,
    pub path: Path,
    pub requests: Requests,
    pub start: Instant,
    pub prepared: Instant,
    pub rendered: Instant,
    pub submitted: Instant,
    pub refresh: i32,
    pub output_px: u64,
    pub repair_px: u64,
}

pub struct Timeline {
    trace: bool,
    start: Instant,
    pub report: Report,
    timer: gpu::Timer,
}

fn emit(trace: bool, report: &mut Report, event: Event) {
    if trace && let Ok(json) = serde_json::to_string(&event) {
        tracing::info!("{MARKER}{json}");
    }
    report.apply(event);
}

impl Timeline {
    pub fn new(start: Instant, trace: bool) -> Self {
        Self {
            trace,
            start,
            report: Report::default(),
            timer: Default::default(),
        }
    }

    pub fn event(&mut self, event: Event) {
        emit(self.trace, &mut self.report, event)
    }
    fn timestamp(&self, instant: Instant) -> u64 {
        instant.saturating_duration_since(self.start).as_micros() as u64
    }

    pub fn record(&mut self, m: Measurement) {
        self.event(Event::Frame {
            row: Frame {
                id: m.id.raw(),
                path: m.path,
                reasons: m.requests.reasons(),
                start_us: self.timestamp(m.start),
                prepare_us: m.prepared.duration_since(m.start).as_micros() as u64,
                render_us: m.rendered.duration_since(m.prepared).as_micros() as u64,
                submit_us: m.submitted.duration_since(m.rendered).as_micros() as u64,
                refresh_millihz: m.refresh,
                output_px: m.output_px,
                repair_px: m.repair_px,
                gpu_ns: None,
                completion: None,
            },
        });
    }

    #[cfg(feature = "phone")]
    pub fn completed(&mut self, flip: &crate::phone::Flip) {
        let present_us = self.timestamp(flip.presented);
        self.event(Event::Completion {
            id: flip.id.raw(),
            timing: cheetah_shell::timing::Completion {
                present_us,
                ready_us: flip
                    .ready
                    .map(|t| self.timestamp(t))
                    .filter(|&t| t <= present_us),
                touch_to_present_us: flip.latency_us,
                sequence: flip.sequence,
                hw_clock: flip.hw_clock,
            },
        });
    }

    pub fn begin(&mut self, gl: &Gles2) -> Option<u32> {
        self.poll(gl);
        let query = self.timer.begin(gl);
        if self.report.gpu_timer.is_none()
            && let Some(timer) = self.timer.supported()
        {
            self.event(Event::Capabilities { timer });
        }
        query
    }

    pub fn end(&mut self, gl: &Gles2, frame: FrameId, query: u32) {
        self.timer.end(gl, frame, query);
    }

    /// A duration measured by another renderer.
    #[cfg(feature = "phone")]
    pub fn gpu(&mut self, id: u64, ns: u64) {
        if self.report.gpu_timer.is_none() {
            self.event(Event::Capabilities { timer: true });
        }
        self.event(Event::Gpu { id, ns });
    }

    pub fn poll(&mut self, gl: &Gles2) {
        let trace = self.trace;
        let report = &mut self.report;
        self.timer.poll(gl, |id, ns| {
            emit(trace, report, Event::Gpu { id: id.raw(), ns })
        });
        if self.timer.lost != self.report.totals.missing_queries {
            self.event(Event::QueryLoss {
                count: self.timer.lost,
            });
        }
    }
}
