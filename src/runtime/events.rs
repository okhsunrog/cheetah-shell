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
        self.rest_accelerometer();
        let timeout = self.next_timeout(now);
        self.events.dispatch(timeout, &mut self.shell)?;
        self.after_dispatch()
    }
    fn next_timeout(&mut self, now: Instant) -> Option<Duration> {
        [
            self.sleep
                .timeout(now, self.session.power_requested.is_some()),
            self.idle_sleep.timeout(now),
            self.shutdown.timeout(now),
            self.rest_timeout(now),
            self.shell.pin.timeout(now),
            self.shell.finger.timeout(now),
            self.server.hung_timeout(now),
            self.shell
                .motion_running()
                .then(|| {
                    self.shell
                        .router
                        .power_key
                        .timeout(self.shell.motion_time(now))
                })
                .flatten(),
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
            self.shell.router.key_timeout(self.shell.motion_time(now)),
            self.server.keyboard_timeout(now),
            self.keyboard.as_ref().and_then(|k| k.timeout(now)),
            self.probes.capture.as_ref().map(|_| Duration::from_secs(1)),
            (!self.shell.lock.held())
                .then(slint::platform::duration_until_next_timer_update)
                .flatten(),
            self.notices.timeout(),
            self.media.timeout(now),
            self.shell.light_up.then_some(Duration::ZERO),
            self.shell
                .glance_end(now)
                .map(|t| t.saturating_duration_since(now)),
            self.shell
                .router
                .volume_key
                .map(|(_, due, _)| due.saturating_duration_since(now)),
            self.shell
                .overlays
                .volume_until
                .filter(|_| !self.shell.audio_held() && self.shell.motion_running())
                .map(|t| t.saturating_duration_since(self.shell.motion_time(now))),
            self.shell
                .opening
                .as_ref()
                .filter(|o| o.waiting())
                .and_then(|o| self.shell.apps.deadline(o))
                .map(|t| t.saturating_duration_since(now)),
            if self.shell.lock.held() {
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
        let lock = std::mem::take(&mut self.shell.lock_requested);
        let unlock = std::mem::take(&mut self.shell.unlock_requested);
        if self.server.lock.held() {
            // Only the locker opens what it has closed.
        } else if !lock {
            if unlock {
                self.shell.open();
                self.scheduler.request(Reason::Shell);
            }
        } else if self.locker.is_some() {
            self.server.seal();
            self.sync_lock(false);
        } else {
            self.shell.cover();
        }
        self.update_pin();
        self.update_finger();
        self.update_power();
        self.sync_layer_focus();
        let now = self.shell.motion_time(Instant::now());
        self.shell.router.poll_key(now);
        self.route_events()?;
        self.sync_keyboard();
        Ok(())
    }
    /// Whatever held a finger or the keyboard on the desktop lets go.
    fn leave_desktop(&mut self) {
        self.shell.overlays.volume_until = None;
        self.shell.cancel(Instant::now());
        self.shell.router.events.clear();
        self.shell.router.reset_client();
        self.shell.shade = Default::default();
        self.shell.cards = Default::default();
        self.server.clear_focus();
    }
    fn update_pin(&mut self) {
        use crate::pin::{Change, Known, Outcome};
        let now = Instant::now();
        if let Some(socket) = self.shell.pin.socket() {
            let services = &self.services;
            let outcome = self
                .shell
                .pin
                .update(now, |request| crate::pin::ask(services, socket, request));
            match outcome {
                Outcome::Nothing => {}
                // The display may have gone dark while the chip was asked.
                Outcome::Open if self.shell.dark() => {}
                Outcome::Open => self.shell.open(),
                Outcome::Proved(change) => {
                    let pin = self.shell.pin.take_proof();
                    match change {
                        Change::AddFinger => self.shell.finger.add(pin),
                        Change::ForgetFinger(id) => self.shell.finger.forget(id, pin),
                        Change::Set | Change::Remove => {}
                    }
                }
            }
        }
        let prefs = self.bar.bar.global::<shell_ui::Preferences>();
        let state = match (self.shell.pin.socket(), self.shell.pin.known()) {
            (None, _) => shell_ui::PinState::Missing,
            (_, Known::Off) => shell_ui::PinState::Off,
            (_, Known::On) => shell_ui::PinState::On,
            (_, Known::Unknown) => shell_ui::PinState::Unknown,
        };
        if prefs.get_pin() != state {
            prefs.set_pin(state);
            self.bar.invalidate_settings();
            self.scheduler.request(Reason::Shell);
        }
        let view = self.shell.pin.view(now);
        let shown = (view, (self.bar.atlas.pw, self.bar.atlas.ph));
        if self.pin_shown != shown {
            self.pin_shown = shown;
            self.bar.show_pin(view);
            self.scheduler.request(Reason::Shell);
        }
    }
    fn update_finger(&mut self) {
        use crate::finger::{Known, start};
        use shell_ui::{FingerState, Preferences, Section};
        let Some(socket) = self.shell.finger.socket() else {
            return;
        };
        let look = self.shell.looks_for_finger();
        let services = &self.services;
        let opened = self.shell.finger.update(look, Instant::now(), |request| {
            start(services, socket, request)
        });
        if opened && look {
            self.shell.open();
        }
        let prefs = self.bar.bar.global::<Preferences>();
        let looking = self.shell.settings_active()
            && matches!(prefs.get_section(), Section::Security | Section::Fingers);
        if looking && !std::mem::replace(&mut self.session.fingers_asked, true) {
            self.shell.finger.refresh();
        } else if !looking {
            self.session.fingers_asked = false;
        }
        let state = match self.shell.finger.known() {
            Known::Missing => FingerState::Missing,
            Known::Broken => FingerState::Broken,
            Known::Ready => FingerState::Ready,
        };
        let ids = self.shell.finger.fingers();
        let listed = prefs.get_fingers();
        if prefs.get_finger_state() != state || !slint::Model::iter(&listed).eq(ids.iter().copied())
        {
            prefs.set_finger_state(state);
            prefs.set_fingers(slint::ModelRc::new(slint::VecModel::from(ids.to_vec())));
            self.bar.invalidate_settings();
            self.scheduler.request(Reason::Shell);
        }
        // On the page of the cover, wherever the phone is turned.
        let view = self.shell.finger.view();
        let panel = self.output.panel(self.session.beside_camera);
        let glass = crate::panel::Glass::new(panel.output_size, panel.rotation);
        let [x, y, r] = view.at;
        let mut at = glass.project(x - r, y - r, x + r, y + r);
        at.loc -= panel.app.loc;
        let shown = Some((view, at, panel.pixels_per_logical));
        if self.finger_shown != shown {
            self.finger_shown = shown;
            self.bar.show_finger(view, at, panel.pixels_per_logical);
            self.scheduler.request(Reason::Shell);
        }
    }
    fn update_power(&mut self) {
        use crate::{power_menu::Choice, state::Switch};
        let now = Instant::now();
        self.shell.poll_power_key(now);
        let rest = self.rest(now);
        let power = std::mem::take(&mut self.shell.router.power_toggle);
        let stays = power && self.shell.stay();
        if stays {
            self.scheduler.request(Reason::Shell);
        }
        let power = power && !stays;
        // Only the phone's own session sleeps, restarts or powers off. A
        // nested shell closes the menu and leaves its host alone.
        let choice = self.session.power_requested.take();
        let allowed = self.output.native && !power && self.shell.policy().permits_power();
        if choice.is_some() && !allowed {
            self.shell.close_power_menu();
        }
        let choice = choice.filter(|_| allowed);
        let toggle = self.sleep.step(
            now,
            choice == Some(Choice::Sleep),
            power || rest,
            self.shell.dark(),
            |op| op.request(&self.services),
        );
        if let Some(Choice::Shutdown(choice)) = choice {
            self.shutdown.start(choice, &self.services);
        }
        self.shutdown.step(now);
        let busy = self
            .shutdown
            .busy()
            .map(Choice::Shutdown)
            .or(self.sleep.waiting().then_some(Choice::Sleep));
        let failed = self
            .shutdown
            .failed()
            .map(Choice::Shutdown)
            .or(self.sleep.failed().then_some(Choice::Sleep));
        if let Some(menu) = &mut self.shell.overlays.power {
            use crate::power_menu::Menu;
            *menu = if busy.is_some() {
                Menu::Busy
            } else {
                Menu::Ready
            };
        }
        let sys = self.bar.bar.global::<shell_ui::SystemUi>();
        let (busy, failed) = (
            busy.map_or(-1, Choice::index),
            failed.map_or(-1, Choice::index),
        );
        if (sys.get_power_busy(), sys.get_power_failed()) != (busy, failed) {
            sys.set_power_busy(busy);
            sys.set_power_failed(failed);
            self.bar.invalidate_sprites();
            self.scheduler.request(Reason::Shell);
        }
        // A notification lights the cover, and then it goes dark again.
        let lit = std::mem::take(&mut self.shell.light_up)
            && self.shell.dark()
            && !toggle
            && !self.server.lock.held()
            && self.sleep.idle();
        let over = self.shell.glance_end(now).is_some_and(|t| now >= t);
        let why = if rest {
            Some(Switch::Timeout)
        } else if toggle {
            Some(Switch::Key)
        } else if lit {
            Some(Switch::Notice)
        } else {
            over.then_some(Switch::GlanceOver)
        };
        if let Some(why) = why {
            if !self.shell.dark() && !self.server.lock.held() {
                self.leave_desktop();
            }
            if self.server.lock.held() {
                self.shell.cancel(Instant::now());
                self.shell.router.client_events.clear();
                self.server.cancel_touch();
            }
            self.server.layout.cancel_wait();
            self.backend.toggle_power();
            self.frames.borrow_mut().invalidate();
            self.shell.switch(why, now, crate::idle::boot_time());
            // The panel came back because sleep failed: show the reason
            // where it was asked for.
            if self.sleep.failed() && !self.shell.dark() && !self.server.lock.held() {
                self.shell.show_power_menu(now);
            }
            self.scheduler.invalidate();
        }
        self.sleep_when_idle(now);
        self.server
            .lock
            .confirm_shown(self.frames.borrow().shown_id());
        self.shell.repeat_volume(Instant::now());
        if self.bar.bar.global::<shell_ui::SystemUi>().get_covered() != self.shell.covered() {
            // The power key has done this already. A cover that comes over
            // the lit desktop, for a new PIN or a request of logind, has not.
            if self.shell.covered() && !self.shell.dark() && !self.server.lock.held() {
                self.leave_desktop();
            }
            self.bar
                .bar
                .global::<shell_ui::SystemUi>()
                .set_covered(self.shell.covered());
            self.bar.invalidate_chrome();
            self.composition.invalidate();
            self.scheduler.request(Reason::Shell);
        }
        if !self.shell.audio_held()
            && self
                .shell
                .overlays
                .volume_until
                .is_some_and(|t| self.shell.motion_time(now) >= t)
        {
            self.shell.overlays.volume_until = None;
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
        let covered = self.shell.covered();
        for e in self.shell.router.access.drain(..) {
            self.bar.access_event(e, self.server.lock.held() || covered);
        }
        for event in self.shell.router.client_events.drain(..) {
            if !covered || self.server.lock.held() {
                self.server
                    .client_event(event, self.start.elapsed().as_millis() as u32);
            }
        }

        Ok(())
    }
    pub(super) fn update_shell(&mut self) {
        if self.shell.apps.poll(&self.services) {
            self.scheduler.request(Reason::Layout);
        }
        let updates = std::mem::take(&mut self.shell.updates);
        if let Some(level) = updates.pressure {
            self.shell.apps.memory.notify(level);
        }
        if let Some(status) = updates.status {
            self.output.hour = display::current_hour();
            self.server.expire_tokens();
            if self.bar.refresh_status(status) {
                self.scheduler.request(Reason::Layout);
            }
        }
        self.shell.plugged = self.bar.status().plugged;
        self.low_battery.update(&self.bar);
        if let Some(memory) = updates.memory
            && self.shell.wm.lift.in_overview()
            && self.bar.refresh_memory(memory)
        {
            self.bar.invalidate_sprites();
            self.scheduler.request(Reason::Layout);
        }
        if let Some(apps) = updates.apps
            && self.bar.set_installed(apps)
        {
            tracing::info!(
                count = self.bar.apps.installed().count(),
                "installed applications"
            );
            self.shell.apps.set_catalog(self.bar.apps.clone());
            self.session.forget_installed();
            self.scheduler.request(Reason::Shell);
        }
        if let Some(rules) = updates.rules {
            self.session.applications.extended = rules.clone();
            if self.server.set_edge_apps(rules) {
                self.scheduler.request(Reason::Layout);
            }
        }
        let now = Instant::now();
        let animate = self.shell.take_step()
            || self.backend.ready()
                && self.shell.animating(&self.bar)
                && self.scheduler.sample_animation(now, self.backend.refresh());
        if animate {
            let now = self.shell.motion_time(now);
            self.shell.router.back.tick(now);
            self.shell.drawer.tick_on_output(now, self.bar.atlas.ph);
            self.shell.shade.tick_on_output(now, self.bar.atlas.ph);
            if let Some(id) = self.shell.list.tick(now) {
                let action = crate::notifications::Action::Dismiss(id);
                self.shell
                    .notice_actions
                    .push(crate::notifications::Request::At(
                        self.shell.notices.revision,
                        action,
                    ));
            }
            self.shell.flash.tick(now);
        }
        for picture in self.screenshots.opens() {
            let mut actions = self.bar.actions.borrow_mut();
            actions.push(shell_ui::Action::Show(picture));
        }
        if !self.shell.drawer.engaged() {
            self.bar.leave_drawer();
        }
        if self.shell.covered() {
            self.shell.router.events.retain(|e| {
                matches!(
                    e,
                    input::ShellEvent::Volume(_)
                        | input::ShellEvent::VolumeTo(_)
                        | input::ShellEvent::Mute
                        | input::ShellEvent::Power(_)
                )
            });
            self.bar.actions.borrow_mut().clear();
        }
        if self.server.lock.held() {
            self.session.bluetooth.hide();
        } else if self.session.update(
            &mut self.bar,
            &mut self.shell,
            &self.socket,
            &mut self.server.activation,
            &self.services,
        ) {
            self.scheduler.request(Reason::Shell);
        }
        self.bar.show_fields(self.shell.field_page());
        #[cfg(feature = "phone")]
        if self.bar.take_tapped() {
            self.server.editor_tapped();
        }
        self.notices
            .update(&mut self.shell, &mut self.bar, &self.services, || {
                self.server.notice_token()
            });
        self.media
            .update(&mut self.shell, &mut self.bar, &self.services);
        let now = Instant::now();
        self.shell.poll_handle(now);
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
            Some(wm::Content::Window(window, surface)) => {
                self.shell.apps.close_requested(window, Instant::now());
                self.server.request_close(&surface, Instant::now());
            }
            Some(wm::Content::Reopen(_)) => {
                self.shell.apps.history_changed();
                self.shell
                    .tasks_changed(self.shell.motion_time(Instant::now()));
                self.scheduler.request(Reason::Shell);
            }
            None => {}
        }
    }
    pub(super) fn sync_layer_focus(&mut self) {
        self.server
            .sync_layer_focus(&mut self.shell, self.start.elapsed().as_millis() as u32);
    }

    fn sync_lock(&mut self, lost: bool) {
        if self.server.lock.take_changed() || lost {
            self.bar.reset_settings();
            self.bar.invalidate_settings();
            self.shell.opening = None;
            self.composition.invalidate();
            self.shell.cancel(Instant::now());
            self.shell.router.events.clear();
            self.shell.router.access.clear();
            self.shell.router.volume_key = None;
            self.shell.overlays = Default::default();
            self.bar.actions.borrow_mut().clear();
            self.shell.notice_actions.clear();
            self.shell.router.reset_client();
            self.bar.access.update(&self.shell);
            self.scheduler.request(Reason::Output);
        }
    }
    pub(super) fn dispatch_clients(&mut self) -> Result<()> {
        self.server.sync_launch_grant(self.shell.launch_grant());
        self.server.accept(&self.listener)?;
        self.server.publish_power(!self.shell.dark());
        self.display.dispatch_clients(&mut self.server)?;
        // Revoke stale modal grants even during an output or layout wait.
        if !self.server.lock.held() {
            let expanding = self
                .shell
                .opening
                .as_ref()
                .is_some_and(crate::launcher::Opening::expanding);
            let defer_first =
                self.shell.wm.tasks().is_empty() && self.shell.apps.requires_activation();
            if self.server.sync_tasks(&mut self.shell.wm, expanding) {
                // Mapping alone is not an activation grant. A tile that the
                // user dismissed may still acquire its first window later.
                if defer_first {
                    self.shell.wm.lift.rest_at_home();
                }
                self.shell
                    .tasks_changed(self.shell.motion_time(Instant::now()));
                self.scheduler.request(Reason::Layout);
            }
        }
        if std::mem::take(&mut self.server.touch_revoked) {
            self.shell.router.forget_client_touch();
        }
        self.server.end_hung(Instant::now());
        self.server.keep_clipboard();
        let lost = self.server.reap_locker();
        self.sync_lock(lost);
        self.sync_layer_focus();
        self.sync_keyboard();
        if let Some(locker) = &mut self.locker {
            locker.update(&mut self.server, lost, &self.socket, &self.services);
        }
        let backend = &mut self.backend;
        self.server.import_buffers(|buffer| backend.import(buffer));
        self.sync_applications();
        self.display.flush_clients()?;
        self.collect_requests();

        Ok(())
    }
}
