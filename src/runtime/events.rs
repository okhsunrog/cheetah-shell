//! Dispatch device events, run shell actions, then process client commits.
use super::Compositor;
#[cfg(feature = "phone")]
use crate::backend::Backend;
use crate::{
    display,
    input::{self, control::Control},
    scheduler::Reason,
    shell_ui, wm,
};
use anyhow::Result;
use slint::ComponentHandle as _;
use std::time::{Duration, Instant};

impl Compositor {
    pub(super) fn dispatch(&mut self) -> Result<()> {
        #[cfg(feature = "phone")]
        if let Backend::Phone(phone) = &self.backend {
            phone.flush_state()?;
        }
        let now = Instant::now();
        if self.bar.update_icons(&self.services) {
            self.scheduler.request(Reason::Layout);
        }
        self.collect_requests();
        self.monitor.update(&mut self.shell);
        let timeout = self.next_timeout(now);
        self.events.dispatch(timeout, &mut self.shell)?;
        self.after_dispatch()
    }
    fn next_timeout(&self, now: Instant) -> Option<Duration> {
        [
            self.sleep.timeout(now, self.session.sleep_requested),
            self.locker
                .as_ref()
                .and_then(|l| l.timeout(now, &self.server)),
            #[cfg(feature = "phone")]
            match &self.backend {
                Backend::Phone(phone) => phone.timeout(now),
                Backend::Nested(_) | Backend::Headless(_) => None,
            },
            self.server
                .layout
                .timeout(now)
                .filter(|_| self.backend.ready()),
            self.backend.frame_wait(now),
            self.scheduler.timeout(
                now,
                self.backend.ready(),
                self.backend.refresh(),
                self.shell.animating(&self.bar),
            ),
            self.shell.hold_wait(now),
            self.probes.capture.as_ref().map(|_| Duration::from_secs(1)),
            (!self.shell.locked)
                .then(slint::platform::duration_until_next_timer_update)
                .flatten(),
            self.notices.timeout(),
            self.shell
                .router
                .volume_key
                .map(|(_, due, _)| due.saturating_duration_since(now)),
            self.shell
                .volume_until
                .filter(|_| !self.shell.audio_held())
                .map(|t| t.saturating_duration_since(now)),
            self.shell
                .opening
                .as_ref()
                .filter(|o| o.waiting())
                .map(|o| o.deadline().saturating_duration_since(now)),
            if self.shell.locked {
                None
            } else {
                self.session.timeout(now)
            },
        ]
        .into_iter()
        .flatten()
        .min()
    }
    fn after_dispatch(&mut self) -> Result<()> {
        #[cfg(feature = "phone")]
        if let Backend::Phone(phone) = &mut self.backend
            && phone.recover_stall(Instant::now())
        {
            self.shell.cancel(Instant::now());
            self.shell.router.discard_pointer_targets();
            self.server.cancel_touch();
            self.server.layout.cancel_wait();
            self.composition.invalidate();
            self.scheduler.invalidate();
        }
        #[cfg(feature = "phone")]
        if let Some(flip) = self.shell.presented.take() {
            self.scheduler.presented(flip.presented, flip.ready);
            if let Some(timeline) = &mut self.probes.timeline {
                timeline.completed(&flip);
            }
            if self.probes.trace {
                tracing::info!(
                    budget_us = self.scheduler.preparation().as_micros() as u64,
                    "render budget"
                );
            }
        }
        if let Some(ctl) = &mut self.probes.control {
            Control::dispatch(
                ctl,
                &mut self.shell,
                &mut self.backend,
                &mut self.output.forced_rotation,
                &mut self.bar,
                &self.server,
                self.probes.timeline.as_ref().map(|t| &t.report),
            );
        }
        if std::mem::take(&mut self.shell.lock_requested)
            && self.locker.is_some()
            && !self.server.lock.held()
        {
            self.server.seal();
            self.sync_lock(false);
        }
        self.update_power();
        self.sync_layer_focus();
        self.route_events()
    }
    fn update_power(&mut self) {
        let power = std::mem::take(&mut self.shell.router.power_toggle);
        let request = std::mem::take(&mut self.session.sleep_requested);
        let toggle = self.sleep.step(
            Instant::now(),
            self.output.native && request && !self.server.lock.held() && !self.shell.covered,
            power,
            self.shell.dark,
            |op| op.request(&self.services),
        );
        if self.bar.bar.get_sleep_failed() != self.sleep.failed() {
            self.bar.bar.set_sleep_failed(self.sleep.failed());
            self.bar.invalidate_chrome();
            self.scheduler.request(Reason::Shell);
        }
        if toggle {
            if !self.shell.dark && !self.server.lock.held() {
                self.shell.volume_until = None;
                self.shell.cancel(Instant::now());
                self.shell.router.events.clear();
                self.shell.router.reset_client();
                self.shell.shade = Default::default();
                self.shell.cards = Default::default();
                self.server.clear_focus();
            }
            if self.server.lock.held() {
                self.shell.cancel(Instant::now());
                self.shell.router.client_events.clear();
                self.server.cancel_touch();
            }
            self.server.layout.cancel_wait();
            self.backend.toggle_power();
            self.frames.borrow_mut().invalidate();
            self.shell.toggle_screen_power(self.server.lock.held());
            if self.sleep.failed() && !self.shell.covered && !self.server.lock.held() {
                self.shell.shade.open(Instant::now());
            }
            self.scheduler.invalidate();
        }
        self.server
            .lock
            .confirm_shown(self.frames.borrow().shown_id());
        self.shell.repeat_volume(Instant::now());
        if self.covered != self.shell.covered {
            self.covered = self.shell.covered;
            self.bar
                .bar
                .global::<shell_ui::SystemUi>()
                .set_covered(self.covered);
            self.bar.invalidate_chrome();
            self.composition.invalidate();
            self.scheduler.request(Reason::Shell);
        }
        if !self.shell.audio_held() && self.shell.volume_until.is_some_and(|t| Instant::now() >= t)
        {
            self.shell.volume_until = None;
            self.composition.invalidate();
            self.scheduler.request(Reason::Shell);
        }
    }
    fn route_events(&mut self) -> Result<()> {
        self.protocol_events
            .dispatch(Duration::ZERO, &mut self.server)?;
        self.server.update_inhibitors();
        let activity = self.shell.router.activity;
        if activity {
            self.server.notify_activity();
        }
        self.bar.access.update(&self.shell);
        for e in self.shell.router.access.drain(..) {
            self.bar
                .access_event(e, self.server.lock.held() || self.covered);
        }
        for event in self.shell.router.client_events.drain(..) {
            if !self.covered || self.server.lock.held() {
                self.server
                    .client_event(event, self.start.elapsed().as_millis() as u32);
            }
        }

        Ok(())
    }
    pub(super) fn update_shell(&mut self) {
        let updates = std::mem::take(&mut self.shell.updates);
        if let Some(status) = updates.status {
            self.output.hour = display::current_hour();
            self.server.expire_tokens();
            if self.bar.refresh_status(status) {
                self.scheduler.request(Reason::Layout);
            }
        }
        if let Some(memory) = updates.memory
            && self.shell.wm.lift.in_overview()
            && self.bar.refresh_memory(memory)
        {
            self.bar.invalidate_sprites();
            self.scheduler.request(Reason::Layout);
        }
        if let Some(rules) = updates.rules
            && self.server.set_edge_apps(rules)
        {
            self.scheduler.request(Reason::Layout);
        }
        let now = Instant::now();
        let animate = self.shell.take_step()
            || self.backend.ready()
                && self.shell.animating(&self.bar)
                && self.scheduler.sample_animation(now, self.backend.refresh());
        if animate {
            let now = self.shell.motion_time(now);
            self.shell.drawer.tick_on_output(now, self.bar.atlas.ph);
            self.shell.shade.tick_on_output(now, self.bar.atlas.ph);
        }
        if self.covered {
            self.shell.router.events.retain(|e| {
                matches!(
                    e,
                    input::ShellEvent::Volume(_)
                        | input::ShellEvent::VolumeTo(_)
                        | input::ShellEvent::Mute
                )
            });
            self.bar.actions.borrow_mut().clear();
        }
        if !self.server.lock.held()
            && self.session.update(
                &mut self.bar,
                &mut self.shell,
                &self.socket,
                &mut self.server.activation,
                &self.services,
            )
        {
            self.scheduler.request(Reason::Shell);
        }
        self.notices
            .update(&mut self.shell, &mut self.bar, &self.services);
        let now = Instant::now();
        if (animate || self.shell.hold_wait(now) == Some(Duration::ZERO))
            && self.shell.wm.lift.animate(self.shell.motion_time(now))
        {
            self.scheduler.request(Reason::Animation);
        }
        #[cfg(feature = "phone")]
        if let Some(h) = &mut self.feedback {
            h.update(&self.shell);
        }

        match self.shell.wm.take_close() {
            Some(wm::Content::Settings) => {
                self.shell
                    .tasks_changed(self.shell.motion_time(Instant::now()));
                self.bar.reset_settings();
                self.scheduler.request(Reason::Shell);
            }
            Some(wm::Content::Window(_, surface)) => self.server.request_close(&surface),
            None => {}
        }
    }
    pub(super) fn sync_layer_focus(&mut self) {
        self.server
            .sync_layer_focus(&mut self.shell, self.start.elapsed().as_millis() as u32);
    }

    fn sync_lock(&mut self, lost: bool) {
        if lost || self.shell.locked != self.server.lock.held() {
            self.bar.reset_settings();
            self.bar.invalidate_settings();
            self.shell.opening = None;
            self.composition.invalidate();
            self.shell.cancel(Instant::now());
            self.shell.router.events.clear();
            self.shell.router.access.clear();
            self.shell.router.volume_key = None;
            self.shell.volume_until = None;
            self.bar.actions.borrow_mut().clear();
            self.shell.notice_actions.clear();
            self.shell.router.reset_client();
            self.shell.locked = self.server.lock.held();
            self.bar.access.update(&self.shell);
            self.scheduler.request(Reason::Output);
        }
    }
    pub(super) fn dispatch_clients(&mut self) -> Result<()> {
        self.server.accept(&self.listener)?;
        self.display.dispatch_clients(&mut self.server)?;
        // Revoke stale modal grants even during an output or layout wait.
        if !self.server.lock.held() {
            let expanding = self
                .shell
                .opening
                .as_ref()
                .is_some_and(crate::launcher::Opening::expanding);
            if self.server.sync_tasks(&mut self.shell.wm, expanding) {
                self.shell
                    .tasks_changed(self.shell.motion_time(Instant::now()));
                self.scheduler.request(Reason::Layout);
            }
        }
        if std::mem::take(&mut self.server.touch_revoked) {
            self.shell.router.forget_client_touch();
        }
        let lost = self.server.reap_locker();
        self.sync_lock(lost);
        self.sync_layer_focus();
        if let Some(locker) = &mut self.locker {
            locker.update(&mut self.server, lost, &self.socket, &self.services);
        }
        self.server.import_buffers(self.backend.renderer());
        self.display.flush_clients()?;
        self.collect_requests();

        Ok(())
    }
}
