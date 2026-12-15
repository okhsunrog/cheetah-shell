//! Developer-only geometric input capture. Use the same motion clock as
//! gesture recognition, including slow playback and explicit steps.
use super::{Playground, ShellState, Touch};
use anyhow::{Result, bail, ensure};
use cheetah_shell::recording::{Event, MAX_EVENTS, MAX_TIME_US, Recording, Sample, Scene, VERSION};
use std::time::Instant;

pub(super) enum Recorder {
    Off,
    Armed,
    Recording { start: Instant, trace: Recording },
    Overflow,
}

impl Playground {
    pub fn arm(&mut self) {
        self.recorder = Recorder::Armed;
    }
    pub(super) fn capturing(&self) -> bool {
        !matches!(self.recorder, Recorder::Off)
    }
    pub(super) fn add(&mut self, now: Instant, event: Event) {
        let Recorder::Recording { start, trace } = &mut self.recorder else {
            return;
        };
        let us = now.saturating_duration_since(*start).as_micros() as u64;
        if trace.samples.len() >= MAX_EVENTS || us > MAX_TIME_US {
            self.recorder = Recorder::Overflow;
            return;
        }
        trace.duration_us = trace.duration_us.max(us);
        trace.samples.push(Sample {
            us: trace.duration_us,
            event,
        });
    }
    pub fn stop(&mut self, wall: Instant) -> Result<Recording> {
        let now = self.at(wall);
        match std::mem::replace(&mut self.recorder, Recorder::Off) {
            Recorder::Recording { start, mut trace } => {
                trace.duration_us = trace
                    .duration_us
                    .max(now.saturating_duration_since(start).as_micros() as u64);
                trace.validate()?;
                Ok(trace)
            }
            Recorder::Overflow => bail!("recording limit reached"),
            Recorder::Armed => bail!("no recorded input"),
            Recorder::Off => bail!("no active recording"),
        }
    }
}

impl ShellState {
    pub(super) fn start_recording(&mut self, now: Instant) -> Result<()> {
        ensure!(
            !self.router.touching() && self.router.contact.is_none(),
            "finish the active contact first"
        );
        let scene = if self.settings_active() {
            Scene::Settings
        } else if self.wm.lift.in_overview() {
            Scene::Overview
        } else if self.wm.active().is_some() {
            Scene::App
        } else {
            Scene::Home
        };
        let trace = Recording {
            version: VERSION,
            scene,
            rotation: self.playground.as_ref().map_or(0, |p| p.rotation.degrees()),
            shade_open: self.shade.engaged(),
            drawer_open: self.drawer.engaged(),
            tuning: self.wm.lift.tuning.values(),
            row: self.wm.lift.row.round() as usize,
            tasks: self.wm.tasks().len(),
            duration_us: 0,
            samples: Vec::new(),
        };
        let Some(p) = &mut self.playground else {
            bail!("requires playground");
        };
        ensure!(
            matches!(p.recorder, Recorder::Off | Recorder::Armed),
            "already recording"
        );
        p.recorder = Recorder::Recording { start: now, trace };
        Ok(())
    }

    pub(super) fn record_touch(&mut self, now: Instant, sample: Touch) {
        if matches!(sample, Touch::Frame)
            || !self.playground.as_ref().is_some_and(Playground::capturing)
        {
            return;
        }
        if matches!(self.playground.as_ref().unwrap().recorder, Recorder::Armed)
            && (!matches!(sample, Touch::Down(..)) || self.start_recording(now).is_err())
        {
            return;
        }
        let slot = |id: super::TouchSlot| match i32::from(id) {
            -1 | i32::MAX => 0,
            id => u8::try_from(id).unwrap_or(u8::MAX),
        };
        let event = match sample {
            Touch::Down(id, p) => Event::Down(slot(id), p),
            Touch::Motion(id, p) => Event::Move(slot(id), p),
            Touch::Up(id) => Event::Up(slot(id)),
            Touch::Cancel => Event::Cancel,
            Touch::Frame => return,
        };
        self.playground.as_mut().unwrap().add(now, event);
    }
}
