//! Submit one prepared scene. Only accepted frames can signal callbacks or
//! arm a lock confirmation. Native completion remains in the DRM event path.
use super::{Compositor, frame::PreparedFrame};
use crate::backend::Backend;
use crate::{
    panel::Rotation,
    presentation::FrameId,
    render,
    scheduler::{FramePath, Reason},
};
use anyhow::{Context as _, Result};
use cheetah_shell::timing::{Event, Path};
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
    Composed {
        mapping: Option<GlesMapping>,
        rendered: Instant,
        repair_px: u64,
    },
}
impl Compositor {
    pub(super) fn submit(&mut self, frame: PreparedFrame) -> Result<()> {
        let snapshot = frame.snapshot();
        let locked = frame.paint().is_none();
        let Some(id) = self.scheduler.begin(
            &self.frames,
            snapshot,
            frame.requests,
            locked,
            self.backend.refresh(),
        ) else {
            self.sync_layer_focus();
            self.sync_visibility(false);
            self.probes.count(Event::MetadataOnly);
            if self.scheduler.take_callbacks(Instant::now()) {
                self.probes.count(Event::CallbackOnly);
                snapshot.send_callbacks(self.start.elapsed());
            }
            return Ok(());
        };
        let started = Instant::now();
        let submission = self.submit_pixels(&frame, id)?;
        let submitted = Instant::now();
        if let Some(timeline) = &mut self.probes.timeline {
            let (path, rendered, repair_px) = match &submission {
                Submission::Rejected => (Path::Rejected, started, 0),
                #[cfg(feature = "phone")]
                Submission::Direct => (Path::Direct, started, 0),
                Submission::Composed {
                    rendered,
                    repair_px,
                    ..
                } => {
                    let path = match self.backend {
                        Backend::Headless(_) => Path::Headless,
                        Backend::Nested(_) => Path::Nested,
                        #[cfg(feature = "phone")]
                        Backend::Phone(_) if locked => Path::Protected,
                        #[cfg(feature = "phone")]
                        Backend::Phone(_) => Path::Composed,
                    };
                    (path, *rendered, *repair_px)
                }
            };
            let size = frame.panel().output_size;
            timeline.record(crate::timeline::Measurement {
                id,
                path,
                requests: frame.requests,
                start: frame.started,
                prepared: started,
                rendered,
                submitted,
                refresh: self.backend.refresh(),
                output_px: size.w as u64 * size.h as u64,
                repair_px,
            });
            // The test backend already waits for its own texture. Collect
            // available results even if no subsequent frame is requested.
            if matches!(self.backend, Backend::Headless(_)) {
                let _ = self.backend.renderer().with_context(|gl| timeline.poll(gl));
            }
        }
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
        self.scheduler.submitted(frame.started, submitted, path);
        if !self.output.native {
            assert!(self.frames.borrow_mut().complete(id));
            self.sync_layer_focus();
            self.bar.access.update(&self.shell);
            self.sync_visibility(false);
            self.server.update_inhibitors();
        }
        if locked {
            self.server.lock.submitted(id);
        } else if let Submission::Composed { mapping, .. } = submission {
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
        let snapshot = frame.snapshot();
        let output = &self.output.wayland;
        let touch = self.shell.router.touch_time_us.take();
        #[cfg(feature = "phone")]
        if self.output.rotation == Rotation::Upright
            && !self.probes.bench
            && self.probes.capture.is_none()
            && let (Some(root), Backend::Phone(phone)) = (frame.direct(), &mut self.backend)
            && phone.try_scanout(id, root, || snapshot.feedback(output, &[]), touch)
        {
            self.composition.invalidate();
            return Ok(Submission::Direct);
        }
        let locked = frame.paint().is_none();
        let mode = self.backend.size();
        let full = Rectangle::from_size(mode);
        let transform = if self.output.native {
            self.output.transform().invert()
        } else {
            self.backend.transform()
        };
        let mut request = render::Request {
            snapshot,
            plan: frame.paint(),
            textures: &self.bar,
            transform,
            mode,
            scale: frame.panel().pixels_per_logical,
            age: 0,
            timing: self.probes.timeline.as_mut().map(|t| (t, id)),
        };
        let (painted, mut target) = match &mut self.composition {
            render::Composer::Gles(composition) => {
                let (renderer, mut target, age) = self.backend.bind()?;
                request.age = age;
                let painted = composition.draw(renderer, &mut target, request)?;
                (painted, Some((renderer, target)))
            }
            #[cfg(feature = "phone")]
            render::Composer::Vulkan(composition, comparison) => {
                let Backend::Phone(phone) = &mut self.backend else {
                    anyhow::bail!("Vulkan composes only the phone's screen")
                };
                let (renderer, target, age) = phone.bind_vulkan()?.context("no Vulkan renderer")?;
                request.age = age;
                let painted = composition.draw(renderer, target, request)?;
                if !locked
                    && let Some(comparison) = comparison
                    && comparison.due()
                {
                    let request = render::Request {
                        snapshot,
                        plan: frame.paint(),
                        textures: &self.bar,
                        transform,
                        mode,
                        scale: frame.panel().pixels_per_logical,
                        age: 0,
                        timing: None,
                    };
                    let handle = frame.panel().handle;
                    let (renderer, target) = phone.compared().context("no bound buffer")?;
                    comparison.run(renderer, target, &painted.sync, request, handle)?;
                }
                (painted, None)
            }
        };
        let render::Painted {
            sync,
            damage,
            logical_damage,
            omitted,
        } = painted;
        let rendered = Instant::now();
        let repair_px = if self.probes.timeline.is_some() {
            damage
                .iter()
                .map(|r| r.size.w as u64 * r.size.h as u64)
                .sum()
        } else {
            0
        };
        let readback = !locked
            && self.probes.capture.is_some()
            && frame.requests.has(Reason::Client)
            && !snapshot.windows.is_empty();
        let size = frame.panel().output_size;
        let mapping = if readback && let Some((renderer, target)) = &mut target {
            Some(renderer.copy_framebuffer(
                target,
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
        Ok(Submission::Composed {
            mapping,
            rendered,
            repair_px,
        })
    }
}
