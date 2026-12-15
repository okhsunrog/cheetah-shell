//! Submit one prepared scene. Only accepted frames can signal callbacks or
//! arm a lock confirmation. Native completion remains in the DRM event path.
use super::{Compositor, frame::PreparedFrame};
#[cfg(feature = "phone")]
use crate::backend::Backend;
use crate::{
    input::control::Control,
    panel::Rotation,
    presentation::FrameId,
    scheduler::{FramePath, Reason},
    server::Lock,
};
use anyhow::Result;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{ExportMem, gles::GlesMapping},
    },
    desktop::utils::{OutputPresentationFeedback, take_presentation_feedback_surface_tree},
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
            self.scene.invalidate();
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
            && phone.try_scanout(id, root, output, touch)
        {
            self.scene.invalidate();
            return Ok(Submission::Direct);
        }
        let locked = snapshot.shell.is_none();
        let mode = self.backend.size();
        let full = Rectangle::from_size(mode);
        let (renderer, mut target, age) = self.backend.bind()?;
        let sync = if locked {
            Lock::draw(
                snapshot,
                renderer,
                &mut target,
                mode,
                self.output.transform().invert(),
                frame.panel.pixels_per_logical,
            )?
        } else {
            self.scene.age = age;
            self.scene
                .draw(renderer, &mut target, snapshot, &self.bar)?
        };
        let readback = !locked
            && (self.probes.control.as_ref().is_some_and(Control::capture)
                || (self.probes.capture.is_some()
                    && frame.requests.has(Reason::Client)
                    && !snapshot.windows.is_empty()));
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
        let mut feedback = OutputPresentationFeedback::new(output);
        for tree in snapshot.trees() {
            take_presentation_feedback_surface_tree(
                tree,
                &mut feedback,
                |_, _| Some(output.clone()),
                |_, _| {
                    smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::empty()
                },
            );
        }
        let damage = if locked || (self.output.native && self.output.rotation != Rotation::Upright)
        {
            std::slice::from_ref(&full)
        } else {
            &self.scene.damage
        };
        if !self.backend.submit(id, damage, sync, feedback, touch)? {
            return Ok(Submission::Rejected);
        }
        Ok(Submission::Composed(mapping))
    }
}
