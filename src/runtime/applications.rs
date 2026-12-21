//! Reconcile the catalog, live roots and child processes once per dispatch.
//! Client hints also follow host presentation and KMS completion.
use super::Compositor;
use crate::{scene::Plan, scheduler::Reason};
use smithay::backend::renderer::Renderer as _;
use std::time::Instant;

impl Compositor {
    pub(super) fn sync_applications(&mut self) {
        let now = Instant::now();
        let shell = &mut self.shell;
        let changes = shell.apps.reconcile(
            &mut shell.wm,
            &self.server,
            &self.services,
            shell.opening.as_ref().map(|o| o.run),
            now,
        );
        if changes.deck {
            shell.tasks_changed(shell.motion_time(now));
        }
        if changes.association {
            // A scope check can complete after the animation stopped,
            // without either a Wayland commit or an input event.
            self.scheduler.request(Reason::Shell);
        }
        self.sync_visibility(changes.topology);
        let shell = &mut self.shell;
        let pressure = if self.frames.borrow().ready() {
            shell.apps.memory.take()
        } else {
            None
        };
        if let Some(level) = pressure {
            let shown = shell.shown();
            let plan = shown.as_deref().and_then(Plan::build);
            let bytes = self.bar.trim_hidden(plan.as_ref());
            shell.apps.memory.trimmed(bytes);
            if bytes > 0
                && let Err(e) = self.backend.renderer().cleanup_texture_cache()
            {
                tracing::warn!(%e,"retire unused shell textures");
            }
            tracing::info!(?level, bytes, "memory pressure");
        }
        shell
            .apps
            .memory_work(&shell.wm, &self.server, &self.services, now, pressure);
    }

    pub(super) fn sync_visibility(&mut self, topology: bool) {
        let now = self.shell.motion_time(Instant::now());
        if self.shell.sample_visibility(now) || topology {
            self.server.publish_visibility(&self.shell.apps.visibility);
            self.shell.apps.presented(&self.shell.wm, &self.services);
        }
    }
}
