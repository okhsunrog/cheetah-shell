//! Resolve UI actions against the current task and service state.
use super::Session;
use crate::{
    launcher::Intent,
    services::{Services, preferences::Edit},
    shell_ui::{Action, AppTile, CardAction, LaunchNotice, Preferences, ShellUi},
    state::ShellState,
    wifi::Request,
    wm::TaskId,
};
use slint::ComponentHandle;
use smithay::wayland::xdg_activation::XdgActivationState;
use std::{ffi::OsStr, time::Instant};

impl Session {
    fn act_on_card(
        &mut self,
        input: &mut ShellState,
        ui: &mut ShellUi,
        services: &Services,
        task: TaskId,
        action: CardAction,
        motion_now: Instant,
    ) -> Option<Action> {
        let index = input.wm.index(task)?;
        let card = ui.headers.iter().find(|c| c.task == task)?;
        if !input.wm.lift.in_overview() {
            return None;
        }
        let selected = input.cards.selected.take();
        if action == CardAction::Menu {
            if selected != Some(task) {
                input.cards.selected = Some(task);
                input.wm.lift.center_card(index, motion_now);
            }
        } else if selected == Some(task) && card.actions.contains(&action) {
            match action {
                CardAction::Pin => {
                    if let Some(app) = card.app {
                        self.pin(ui, services, app.0);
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
                CardAction::NewWindow => {
                    let window = input.wm.tasks()[index].window_id()?;
                    let key = input.apps.owner(window)?;
                    if card.app != Some(key)
                        || !ui.apps[key.0].supports_new_window()
                        || input.policy().scope() != crate::policy::Scope::Workspace
                    {
                        return None;
                    }
                    let frame = input.shown()?;
                    let origin = crate::launcher::Origin::card(frame.shell.as_ref()?, task)?;
                    return Some(Action::Launch(ui.tile(key.0), origin, Intent::NewWindow));
                }
                CardAction::Menu => {}
            }
        }
        None
    }

    /// The tile of an application that starts grows over the screen.
    fn show_opening(
        &mut self,
        ui: &ShellUi,
        input: &mut ShellState,
        tile: AppTile,
        origin: crate::launcher::Origin,
        run: crate::lifecycle::RunId,
        grant: Option<smithay::wayland::xdg_activation::XdgActivationToken>,
    ) {
        self.burst.hold(super::launch::STARTING);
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
            actions.push(Action::Launch(tile, origin, Intent::Activate));
        }
        let changed = !actions.is_empty();
        // A card can issue a new-window request through the same activation
        // path as a launcher tile. Resolve it before the next queued action.
        actions.reverse();
        while let Some(action) = actions.pop() {
            if input.playground.is_some()
                && !matches!(
                    &action,
                    Action::Settings
                        | Action::LeaveSettings
                        | Action::ScreenLock(_)
                        | Action::Search
                        | Action::Page(_)
                        | Action::Close
                        | Action::Media(_)
                        | Action::Notification(_)
                        | Action::Expand
                        | Action::Card(_, CardAction::Menu | CardAction::Close)
                        | Action::Launch(..)
                        | Action::Bluetooth(_)
                        | Action::CountStorage
                )
            {
                continue;
            }
            match action {
                Action::Card(task, command) => {
                    if let Some(launch) =
                        self.act_on_card(input, ui, services, task, command, motion_now)
                    {
                        actions.push(launch);
                    }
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
                    let prefs = ui.bar.global::<Preferences>();
                    self.wifi.act(services, &prefs, &key, |network| {
                        Request::Connect(network, password)
                    });
                }
                Action::Disconnect(key) => {
                    let prefs = ui.bar.global::<Preferences>();
                    self.wifi.act(services, &prefs, &key, Request::Disconnect);
                }
                Action::Forget(key) => {
                    let prefs = ui.bar.global::<Preferences>();
                    self.wifi.act(services, &prefs, &key, Request::Forget);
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
                Action::Launch(tile, origin, intent) => {
                    let i = tile.app_index as usize;
                    let Some(app) = ui.apps.get(i) else {
                        continue;
                    };
                    if app.id == crate::launcher::SETTINGS_ID {
                        input.show_settings(motion_now);
                        ui.launched(i);
                    } else if input.opening.is_none() {
                        use crate::lifecycle::Selection;
                        let key = crate::wm::AppKey(i);
                        let (run, grant) =
                            match input.apps.select(&input.wm, key, intent, Instant::now()) {
                                Selection::Activate(task) => {
                                    ui.launched(i);
                                    input.drawer = Default::default();
                                    input.wm.activate(task, motion_now);
                                    ui.bar.set_launch_notice(LaunchNotice::None);
                                    continue;
                                }
                                _ if input.playground.is_some() => continue,
                                Selection::Await(run) => (run, None),
                                Selection::Start => {
                                    let token = activation.create_external_token(None).0.clone();
                                    let run = input.apps.start(
                                        key,
                                        intent,
                                        None,
                                        services,
                                        socket,
                                        token.as_str(),
                                    );
                                    (run, Some(token))
                                }
                            };
                        self.show_opening(ui, input, tile, origin, run, grant);
                    }
                }
                Action::Show(picture) => {
                    let app = picture.apps.iter().find_map(|id| ui.apps.resolve(id));
                    let Some(key) = app.filter(|_| input.opening.is_none()) else {
                        tracing::warn!(apps = ?picture.apps, "nothing to show a picture with");
                        continue;
                    };
                    let token = activation.create_external_token(None).0.clone();
                    let intent = Intent::Activate;
                    let (file, id) = (Some(picture.path), token.as_str());
                    let run = input.apps.start(key, intent, file, services, socket, id);
                    let tile = ui.tile(key.0);
                    let origin = crate::launcher::Origin::Card([0.5, 0.5]);
                    self.show_opening(ui, input, tile, origin, run, Some(token));
                }
                Action::ToggleWakeScreen => {
                    services.save(Edit::Wake(self.wake.next(input.wake_screen)))
                }
                Action::ScreenLock(change) => input.pin.change(change),
                Action::Android(request) => self.android.push(request),
                Action::OtherSystem => self.other_system.restart(),
                Action::ToggleBar => {
                    services.save(Edit::SideBar(self.placement.next(self.beside_camera)))
                }
                Action::Notification(action) => input.notice_actions.push(
                    crate::notifications::Request::At(input.notices.revision, action),
                ),
                Action::ToggleNotices(setting) => input
                    .notice_actions
                    .push(crate::notifications::Request::Toggle(setting)),
                Action::ToggleNotice(spot) => input.list.toggle(&spot),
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
                Action::Power(key, value) => {
                    self.power
                        .change(&ui.bar.global::<crate::shell_ui::PowerUi>(), key, value)
                }
                Action::Toggle(kind) => self.controls.push(kind),
                Action::Application(command) => {
                    actions.extend(self.applications.act(command, ui, input, services));
                }
                Action::Layout(command) => self.layouts.act(command),
                Action::Wallpaper(choice) => self.wallpaper.choose(&choice, services),
                Action::TextSize(percent) => self.text_size.set(percent),
                Action::CountStorage => self.storage.count(services),
                Action::Bluetooth(command) => self.bluetooth.act(command),
                Action::Media(command) => {
                    input.media_orders.push(crate::media::Order::Card(command))
                }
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
