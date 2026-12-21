//! Resolve UI actions against the current task and service state.
use super::Session;
use crate::{
    services::{Services, preferences::Edit},
    shell_ui::{Action, CardAction, LaunchNotice, Preferences, ShellUi},
    state::ShellState,
    wm::TaskId,
};
use slint::ComponentHandle;
use smithay::wayland::xdg_activation::XdgActivationState;
use std::{ffi::OsStr, time::Instant};

impl Session {
    fn act_on_card(
        &mut self,
        input: &mut ShellState,
        ui: &ShellUi,
        services: &Services,
        task: TaskId,
        action: CardAction,
        motion_now: Instant,
    ) {
        let Some(index) = input.wm.index(task) else {
            return;
        };
        let Some(card) = ui.headers.iter().find(|c| c.task == task) else {
            return;
        };
        if !input.wm.lift.in_overview() {
            return;
        }
        let selected = input.cards.selected.take();
        if action == CardAction::Menu {
            if selected != Some(task) {
                input.cards.selected = Some(task);
                input.wm.lift.center_card(index, motion_now);
            }
        } else if selected == Some(task) {
            match action {
                CardAction::Pin => {
                    if let Some(app) = card.app {
                        self.pin(ui, services, app);
                    }
                }
                CardAction::Inset => {
                    if let Some(id) = &card.id {
                        services.save(Edit::Inset(id.clone()));
                    }
                }
                CardAction::Close => input.wm.request_close(task),
                CardAction::Reopen => {
                    if card.reopen {
                        input.wm.activate(task, motion_now);
                    }
                }
                CardAction::Menu => {}
            }
        }
    }

    /// Only a row of the open, idle menu can arm a request. The runtime
    /// still decides whether this session may carry it out.
    pub(super) fn choose_power(&mut self, input: &ShellState, choice: crate::power_menu::Choice) {
        if input.policy().permits_power() && self.power_requested.is_none() {
            self.power_requested = Some(choice);
        }
    }

    pub(super) fn apply_actions(
        &mut self,
        ui: &mut ShellUi,
        input: &mut ShellState,
        socket: &OsStr,
        activation: &mut XdgActivationState,
        services: &Services,
        motion_now: Instant,
    ) -> bool {
        let mut actions = std::mem::take(&mut *ui.actions.borrow_mut());
        if let Some((id, item)) = input.wm.take_reopen()
            && input.playground.is_none()
            && input.policy().scope() == crate::policy::Scope::Workspace
            && input.opening.is_none()
            && let Some(shown) = input.shown()
            && let Some(origin) = shown
                .shell
                .as_ref()
                .and_then(|f| crate::launcher::Origin::card(f, id))
        {
            // Re-enter through the normal launcher. Never execute data from
            // the history file, or restore merely because a card moved.
            let tile = ui.tile(item.app.0);
            actions.push(Action::Launch(tile, origin));
        }
        let changed = !actions.is_empty();
        for action in actions {
            if input.playground.is_some()
                && !matches!(
                    &action,
                    Action::Settings
                        | Action::LeaveSettings
                        | Action::Search
                        | Action::Page(_)
                        | Action::Close
                        | Action::Expand
                        | Action::Card(_, CardAction::Menu | CardAction::Close)
                        | Action::Launch(..)
                )
            {
                continue;
            }
            match action {
                Action::Card(task, action) => {
                    self.act_on_card(input, ui, services, task, action, motion_now);
                }
                Action::Settings => {
                    input.show_settings(motion_now);
                    if let Some(i) = ui
                        .apps
                        .iter()
                        .position(|a| a.id == crate::launcher::SETTINGS_ID)
                    {
                        ui.launched(i);
                    }
                }
                Action::LeaveSettings => input.wm.lift.go_home(motion_now),
                Action::Language(language) => services.save(Edit::Language(language)),
                Action::Scan => self.wifi.scan(services, &ui.bar.global::<Preferences>()),
                Action::Connect(key, password) => {
                    self.wifi
                        .join(services, &ui.bar.global::<Preferences>(), key, password)
                }
                Action::Search => ui.update_page(0),
                Action::Page(n) => ui.update_page(ui.bar.get_page() + n),
                Action::Close => input.shade.close(motion_now),
                Action::PowerMenu(choice) => self.choose_power(input, choice),
                Action::Expand => {
                    if input.drawer.position >= 0.99 {
                        input.drawer.close(motion_now);
                    } else {
                        input.drawer.open(motion_now);
                    }
                }
                Action::Pin(i) => self.pin(ui, services, i),
                Action::Launch(tile, origin) => {
                    let i = tile.app_index as usize;
                    let Some(app) = ui.apps.get(i) else {
                        continue;
                    };
                    if app.id == crate::launcher::SETTINGS_ID {
                        input.show_settings(motion_now);
                        ui.launched(i);
                    } else if let Some(task) =
                        input.apps.task_for(&input.wm, crate::wm::AppKey(i), app)
                    {
                        ui.launched(i);
                        input.drawer = Default::default();
                        input.wm.activate(task, motion_now);
                        ui.bar.set_launch_notice(LaunchNotice::None);
                    } else if input.playground.is_none() && input.opening.is_none() {
                        let key = crate::wm::AppKey(i);
                        let (run, grant) = if let Some(pending) =
                            input.apps.pending(key, Instant::now())
                        {
                            (pending, None)
                        } else {
                            let token = activation.create_external_token(None).0.clone();
                            let run = input.apps.start(key, app, services, socket, token.as_str());
                            (run, Some(token))
                        };
                        input.opening = Some(crate::launcher::Opening::new(
                            origin,
                            run,
                            grant,
                            ui.atlas,
                            input.drawer.position,
                            ui.atlas.raised(&input.wm.lift, input.drawer.position),
                        ));
                        ui.bar.set_launch_tile(tile);
                        ui.bar.set_launch_notice(LaunchNotice::None);
                    }
                }
                Action::ToggleWakeScreen => {
                    services.save(Edit::Wake(self.wake.next(input.wake_screen)))
                }
                Action::ToggleBar => {
                    services.save(Edit::SideBar(self.placement.next(self.beside_camera)))
                }
                Action::Notification(action) => input.notice_actions.push(
                    crate::notifications::Request::At(input.notices.revision, action),
                ),
                Action::ToggleQuiet => input
                    .notice_actions
                    .push(crate::notifications::Request::ToggleQuiet),
                Action::Rotate => {
                    let Some(shown) = input.shown() else { continue };
                    let Some(frame) = shown.shell.as_ref() else {
                        continue;
                    };
                    let mode = input.rotation_mode.toggle(frame.panel.rotation);
                    input.rotation_mode = mode;
                    ui.bar
                        .set_rotation_locked(mode != crate::display::RotationMode::Sensor);
                    services.save(Edit::Rotation(mode));
                    tracing::info!(?mode, "rotation preference changed");
                }
                Action::Power(key, value) => self.power.change(key, value),
                Action::Toggle(kind) => self.controls.push(kind),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power_menu::{Choice, Menu};

    #[test]
    fn only_an_open_idle_menu_on_a_lit_display_arms_a_power_request() {
        let mut session = Session::default();
        let mut input = ShellState::new(false);
        session.choose_power(
            &input,
            Choice::Shutdown(crate::power_menu::ShutdownKind::PowerOff),
        );
        assert_eq!(session.power_requested, None);
        input.overlays.power = Some(Menu::Busy);
        session.choose_power(
            &input,
            Choice::Shutdown(crate::power_menu::ShutdownKind::PowerOff),
        );
        assert_eq!(session.power_requested, None);
        input.overlays.power = Some(Menu::Ready);
        input.toggle_screen_power();
        session.choose_power(&input, Choice::Sleep);
        assert_eq!(session.power_requested, None);
        input.toggle_screen_power();
        input.show_power_menu(Instant::now());
        session.choose_power(&input, Choice::Sleep);
        assert_eq!(session.power_requested, Some(Choice::Sleep));
    }
}
