//! Coordinate one external launch, its focus grant and the tile's lifetime.
use super::Session;
use crate::{
    server::app_id,
    shell_ui::{LaunchNotice, ShellUi},
    state::ShellState,
};
use smithay::{
    reexports::wayland_server::{DisplayHandle, Resource},
    wayland::xdg_activation::XdgActivationState,
};
use std::time::{Duration, Instant};
impl Session {
    pub fn focus_launch(
        &mut self,
        dh: &DisplayHandle,
        input: &mut ShellState,
        ui: &mut ShellUi,
    ) -> bool {
        let Some(opening) = input
            .opening
            .as_mut()
            .filter(|o| o.pid.is_some() && o.waiting() && !o.expanding())
        else {
            return false;
        };
        let id = &ui.apps[opening.index].id;
        let task = input.wm.find_window(|s| {
            app_id(s).as_ref() == Some(id)
                || s.client()
                    .and_then(|c| c.get_credentials(dh).ok())
                    .is_some_and(|c| Some(c.pid as u32) == opening.pid)
        });
        if let Some(index) = task.and_then(|id| input.wm.index(id)) {
            tracing::info!(desktop_id = %id, ?task, "launcher window mapped");
            ui.launched(opening.index);
            input.drawer = Default::default();
            input.wm.lift.reveal_app(index);
            opening.reveal = Some(Instant::now());
            true
        } else {
            false
        }
    }
    pub(super) fn revoke_launch(
        &mut self,
        input: &ShellState,
        activation: &mut XdgActivationState,
    ) {
        if input.opening.is_none()
            && let Some(token) = self.launch_token.take()
        {
            activation.remove_token(&token);
        }
    }

    pub(super) fn finish_launch(
        &mut self,
        ui: &mut ShellUi,
        input: &mut ShellState,
        activation: &mut XdgActivationState,
        now: Instant,
    ) -> bool {
        let mut dirty = false;
        if let Some(opening) = &mut input.opening {
            match opening.update_start() {
                Ok(true) => input.requests.request(crate::scheduler::Reason::Layout),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!("{e:#}");
                    ui.bar
                        .set_failed_app(ui.apps[opening.index].title(ui.locale).into());
                    ui.bar.set_launch_notice(LaunchNotice::LaunchError);
                    input.opening = None;
                    dirty = true;
                }
            }
        }
        if let Some(opening) = &mut input.opening {
            if !opening.expanded && !opening.expanding() {
                opening.expanded = true;
                input.requests.request(crate::scheduler::Reason::Animation);
            }
            if let Some(reveal) = opening.reveal {
                if reveal.elapsed() >= cheetah_look::LAUNCH_FADE {
                    input.opening = None;
                    input.requests.request(crate::scheduler::Reason::Animation);
                }
            } else if now >= opening.deadline() {
                input.opening = None;
                ui.bar.set_launch_notice(LaunchNotice::Timeout);
                dirty = true;
            }
        }
        self.revoke_launch(input, activation);
        if ui.bar.get_launch_notice() == LaunchNotice::None {
            self.message_until = None;
        } else if now
            >= *self
                .message_until
                .get_or_insert(now + Duration::from_secs(3))
        {
            ui.bar.set_launch_notice(LaunchNotice::None);
            self.message_until = None;
            dirty = true;
        }
        dirty
    }
}
