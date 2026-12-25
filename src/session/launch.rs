//! Coordinate one external launch, its focus grant and the tile's lifetime.
use super::Session;
use crate::{
    shell_ui::{LaunchNotice, ShellUi},
    state::ShellState,
};
use std::time::{Duration, Instant};

/// How long an application may take the CPUs' higher clocks to show a window,
/// and then to fill it.
pub(super) const STARTING: Duration = Duration::from_secs(5);
const LOADING: Duration = Duration::from_secs(1);

impl Session {
    pub fn focus_launch(
        &mut self,
        input: &mut ShellState,
        ui: &mut ShellUi,
        activated: Option<crate::wm::TaskId>,
    ) -> bool {
        let Some(opening) = input
            .opening
            .as_mut()
            .filter(|o| o.waiting() && !o.expanding())
        else {
            return false;
        };
        let Some(key) = input.apps.key(opening.run) else {
            return false;
        };
        let app = &ui.apps[key.0];
        let task = input.apps.launch_target(&input.wm, opening.run, activated);
        if let Some(index) = task.and_then(|id| input.wm.index(id)) {
            let took = opening.start.elapsed();
            tracing::info!(desktop_id = %app.id, ?task, ?took, "launcher window mapped");
            self.burst.hold(LOADING);
            ui.launched(key.0);
            input.drawer = Default::default();
            input.wm.lift.reveal_app(index);
            opening.reveal(Instant::now());
            true
        } else {
            false
        }
    }
    pub(super) fn finish_launch(
        &mut self,
        ui: &mut ShellUi,
        input: &mut ShellState,
        now: Instant,
    ) -> bool {
        let mut dirty = false;
        if let Some(opening) = &input.opening
            && opening.waiting()
            && input.apps.failed(opening.run)
        {
            if let Some(key) = input.apps.key(opening.run) {
                ui.bar.set_failed_app(
                    ui.apps[key.0]
                        .title(ui.locale, &ui.bar.get_settings_title())
                        .into(),
                );
            }
            ui.bar.set_launch_notice(LaunchNotice::LaunchError);
            self.burst.hold(Duration::ZERO);
            input.opening = None;
            dirty = true;
        }
        if let Some(opening) = &mut input.opening {
            if opening.finish_expansion(now) {
                input.requests.request(crate::scheduler::Reason::Animation);
            }
            if let Some(reveal) = opening.revealed_at() {
                if now.saturating_duration_since(reveal) >= cheetah_look::LAUNCH_FADE {
                    input.opening = None;
                    input.requests.request(crate::scheduler::Reason::Animation);
                }
            } else if input.apps.deadline(opening).is_some_and(|t| now >= t) {
                input.opening = None;
                ui.bar.set_launch_notice(LaunchNotice::Timeout);
                dirty = true;
            }
        }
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
