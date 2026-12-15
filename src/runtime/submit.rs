//! Submit one prepared scene. Only accepted frames can signal callbacks or
//! arm a lock confirmation. Native completion remains in the DRM event path.
use super::{Compositor, frame::PreparedFrame};
#[cfg(feature = "phone")]
use crate::backend::Backend;
use crate::{
    panel::Rotation,
    presentation::FrameId,
    render,
    scheduler::{FramePath, Reason},
};
use anyhow::Result;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{ExportMem, gles::GlesMapping},
    },
    utils::Rectangle,
};
use std::time::Instant;

enum Submission {
    Rejected,
    #[cfg(feature = "phone")]
    Direct,
    Composed(Option<GlesMapping>),
}
impl Compositor {
    pub(super) fn submit(&mut self, frame: PreparedFrame) -> Result<()> {
        let snapshot = &frame.snapshot;
        let locked = snapshot.shell.is_none();
        let Some(id) = self.scheduler.begin(
            &self.frames,
            snapshot,
            frame.requests,
            locked,
            self.backend.refresh(),
        ) else {
            self.sync_layer_focus();
            if self.scheduler.take_callbacks(Instant::now()) {
                snapshot.send_callbacks(self.start.elapsed());
            }
            return Ok(());
        };
        let started = Instant::now();
        let submission = self.submit_pixels(&frame, id)?;
        if matches!(submission, Submission::Rejected) {
            self.composition.invalidate();
            self.scheduler.invalidate();
            return Ok(());
        }
        let path = match &submission {
            #[cfg(feature = "phone")]
            Submission::Direct => FramePath::Direct,
            _ if self.output.native => FramePath::Composed,
            _ => FramePath::Host,
        };
        self.scheduler
            .submitted(frame.started, Instant::now(), path);
        if !self.output.native {
            assert!(self.frames.borrow_mut().complete(id));
            self.sync_layer_focus();
            self.bar.access.update(&self.shell);
            self.server.update_inhibitors();
        }
        if locked {
            self.server.lock.submitted(id);
        } else if let Submission::Composed(mapping) = submission {
            if self.probes.trace {
                tracing::info!(
                    submit_us = started.elapsed().as_micros() as u64,
                    "scene submitted"
                );
            }
            self.after_composition(&frame, mapping)?;
        }
        snapshot.send_callbacks(self.start.elapsed());
        Ok(())
    }

    fn submit_pixels(&mut self, frame: &PreparedFrame, id: FrameId) -> Result<Submission> {
        let snapshot = &frame.snapshot;
        let output = &self.output.wayland;
        let touch = self.shell.router.touch_time_us.take();
        #[cfg(feature = "phone")]
        if snapshot.shell.as_ref().is_some_and(|s| {
            s.immersive && s.banner.is_none() && s.volume.is_none() && s.cover.is_none()
        }) && self.output.rotation == Rotation::Upright
            && !self.probes.bench
            && self.probes.capture.is_none()
            && let (Some(root), Backend::Phone(phone)) =
                (snapshot.scanout_candidate(), &mut self.backend)
            && phone.try_scanout(id, root, || snapshot.feedback(output, &[]), touch)
        {
            self.composition.invalidate();
            return Ok(Submission::Direct);
        }
        let locked = snapshot.shell.is_none();
        let mode = self.backend.size();
        let full = Rectangle::from_size(mode);
        let transform = if self.output.native {
            self.output.transform().invert()
        } else {
            self.backend.transform()
        };
        let overlay = self.shell.diagnostic_overlay(snapshot);
        let (renderer, mut target, age) = self.backend.bind()?;
        let render::Painted {
            sync,
            damage,
            logical_damage,
            omitted,
        } = self.composition.draw(
            renderer,
            &mut target,
            render::Request {
                snapshot,
                plan: frame.paint.as_ref(),
                textures: &self.bar,
                transform,
                mode,
                scale: frame.panel.pixels_per_logical,
                age,
                overlay,
            },
        )?;
        let readback = !locked
            && self.probes.capture.is_some()
            && frame.requests.has(Reason::Client)
            && !snapshot.windows.is_empty();
        let size = frame.panel.output_size;
        let mapping = if readback {
            Some(renderer.copy_framebuffer(
                &target,
                Rectangle::from_size((size.w, size.h).into()),
                Fourcc::Abgr8888,
            )?)
        } else {
            None
        };
        drop(target);
        let feedback = || snapshot.feedback(output, &omitted);
        let damage = if locked || (self.output.native && self.output.rotation != Rotation::Upright)
        {
            std::slice::from_ref(&full)
        } else {
            damage.as_slice()
        };
        if !self.backend.submit(id, damage, sync, feedback, touch)? {
            return Ok(Submission::Rejected);
        }
        if let Some(ctl) = &mut self.probes.control {
            ctl.damage(id, damage, logical_damage.as_deref());
        }
        Ok(Submission::Composed(mapping))
    }
}
