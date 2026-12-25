//! One UI update consumes input, then actions, then completed service replies.
//! Keep cached scroll motion separate from actual texture invalidations.
mod actions;
mod controls;
mod input;
mod launch;
mod preferences;
use crate::{shell_ui::ShellUi, state::ShellState};
use input::Change;
use std::{
    ffi::OsStr,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Session {
    pub beside_camera: bool,
    pub power_requested: Option<crate::power_menu::Choice>,
    wake: preferences::Toggle,
    placement: preferences::Toggle,
    installed: Option<std::sync::Arc<std::collections::HashSet<String>>>,
    controls: controls::Controls,
    wifi: crate::wifi::Controller,
    power: crate::battery::Controller,
    android: crate::android::Controller,
    other_system: crate::other_system::Controller,
    /// The service has been asked for its fingers since the page opened.
    pub fingers_asked: bool,
    storage: crate::storage::Controller,
    pub applications: crate::applications::Controller,
    layouts: crate::layouts::Controller,
    text_size: crate::text_size::Controller,
    wallpaper: crate::wallpaper::Controller,
    pub bluetooth: crate::bluetooth::Controller,
    list_drag: Option<([f64; 2], bool)>,
    message_until: Option<Instant>,
    burst: crate::burst::Burst,
}
impl Session {
    pub fn new(beside_camera: bool) -> Self {
        Self {
            beside_camera,
            ..Default::default()
        }
    }
    /// The set of IDs that a shortcut may have is made when it is needed.
    pub fn forget_installed(&mut self) {
        self.installed = None;
    }
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        let timeout = self.message_until.map(|t| t.saturating_duration_since(now));
        timeout
            .into_iter()
            .chain(self.controls.timeout(now))
            .chain(self.wifi.timeout(now))
            .chain(self.power.timeout(now))
            .chain(self.android.timeout(now))
            .min()
    }

    pub fn update(
        &mut self,
        ui: &mut ShellUi,
        input: &mut ShellState,
        socket: &OsStr,
        activation: &mut smithay::wayland::xdg_activation::XdgActivationState,
        services: &crate::services::Services,
    ) -> bool {
        let now = Instant::now();
        let change = self.deliver(ui, input, now);
        let mut dirty = change == Change::Shell;
        dirty |= self.apply_preferences(services, ui, input);
        dirty |= self.apply_actions(
            ui,
            input,
            socket,
            activation,
            services,
            input.motion_time(now),
        );
        dirty |= self.finish_launch(ui, input, now);

        let visible = input.settings_active()
            && input.policy().view().is_some()
            && input.drawer.position < 1.
            && (input.shade.position < 1. || input.preview());
        dirty |= self.controls.update(ui, input, services, visible, now);
        let mut settings_dirty = change == Change::Settings;
        if input.playground.is_none() {
            settings_dirty |= self.power.update(services, ui, visible);
            settings_dirty |= self.wifi.update(services, ui, visible);
            settings_dirty |= self.android.update(services, ui, visible);
            settings_dirty |= self.other_system.update(services, ui);
            settings_dirty |= self.layouts.update(services, ui, visible);
            settings_dirty |= self.text_size.update(services, ui, visible);
        }
        settings_dirty |= self.storage.update(services, ui, visible);
        settings_dirty |= self.wallpaper.update(services, ui, visible);
        settings_dirty |= self.applications.update(ui, input, visible);
        let bluetooth = self.bluetooth.update(ui, visible);
        settings_dirty |= bluetooth.page;
        if bluetooth.shade {
            ui.invalidate_shade();
        }
        if dirty {
            ui.invalidate_chrome();
        }
        if dirty || settings_dirty {
            ui.invalidate_settings();
        }
        dirty || settings_dirty || change == Change::Pan
    }
}
