//! Apply persisted values on the UI thread, preserving rapid toggle order.
use super::Session;
use crate::{
    services::{
        Services,
        preferences::{Edit, Saved},
    },
    shell_ui::{LaunchNotice, Preferences, SettingsError, ShellUi},
    state::ShellState,
};
use slint::ComponentHandle;

#[derive(Default)]
pub(super) struct Toggle {
    desired: bool,
    pending: usize,
}

impl Toggle {
    pub fn next(&mut self, current: bool) -> bool {
        self.desired = if self.pending == 0 {
            !current
        } else {
            !self.desired
        };
        self.pending += 1;
        self.desired
    }
    fn complete(&mut self) {
        self.pending -= 1;
    }
}

impl Session {
    pub(super) fn pin(&mut self, ui: &ShellUi, services: &Services, index: usize) {
        if let Some(app) = ui.apps.get(index) {
            self.message_until = None;
            let ids = self.installed.get_or_insert_with(|| {
                let ids = ui.apps.installed().map(|i| ui.apps[i].id.clone());
                std::sync::Arc::new(ids.collect())
            });
            services.save(Edit::Pin {
                id: app.id.clone(),
                installed: ids.clone(),
            });
        }
    }

    pub(super) fn apply_preferences(
        &mut self,
        services: &Services,
        ui: &mut ShellUi,
        input: &mut ShellState,
    ) -> bool {
        let mut dirty = false;
        for update in services.saved() {
            dirty = true;
            match update {
                Saved::Rotation(mode, result) => {
                    // A late save must not replace a newer choice.
                    if let Err(e) = result {
                        tracing::warn!(%e,?mode,"save rotation mode");
                        if input.rotation_mode == mode {
                            ui.bar.set_settings_error(SettingsError::Update);
                        }
                    }
                }
                Saved::Language(result) => {
                    if let Err(e) = result.and_then(|language| ui.change_language(language)) {
                        tracing::warn!(%e, "switch shell language");
                        ui.bar.set_settings_error(SettingsError::Language);
                    }
                }
                Saved::Wake(result) => {
                    self.wake.complete();
                    match result {
                        Ok(next) => {
                            input.wake_screen = next;
                            ui.bar.global::<Preferences>().set_wake_screen(next);
                            ui.bar.set_settings_error(SettingsError::None);
                        }
                        Err(e) => {
                            tracing::warn!(%e, "save wake screen preference");
                            ui.bar.set_settings_error(SettingsError::Update);
                        }
                    }
                }
                Saved::SideBar(result) => {
                    self.placement.complete();
                    match result {
                        Ok(next) => {
                            self.beside_camera = next;
                            ui.bar.set_beside_camera(next);
                        }
                        Err(e) => {
                            tracing::warn!(%e, "save status bar placement");
                            ui.bar.set_settings_error(SettingsError::Placement);
                        }
                    }
                }
                Saved::Pins(result) => {
                    self.message_until = None;
                    match result {
                        Ok(pins) => ui.set_pins(pins),
                        Err(e) => {
                            tracing::warn!(%e, "save home shortcuts");
                            ui.bar.set_launch_notice(LaunchNotice::PinError);
                        }
                    }
                }
            }
        }
        dirty
    }
}

#[test]
fn rapid_toggles_use_the_last_intent_until_all_writes_complete() {
    let mut toggle = Toggle::default();
    assert!(toggle.next(false));
    assert!(!toggle.next(false));
    toggle.complete();
    assert!(toggle.next(true));
    toggle.complete();
    toggle.complete();
    // A failed save can leave the actual state different from the last intent.
    assert!(toggle.next(false));
}
