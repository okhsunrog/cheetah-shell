//! Display policy and the geometry last advertised to Wayland clients.
use super::Compositor;
use crate::{
    backend::{self, Backend},
    display,
    panel::{Panel, Rotation},
    scheduler::{Reason, Requests},
    settings,
    shell_ui::{self, ScreenPrefs},
};
use anyhow::Result;
use slint::ComponentHandle as _;
use smithay::{
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    utils::{Physical, Size, Transform},
};
#[cfg(feature = "phone")]
use std::time::Instant;

pub(super) struct OutputState {
    pub wayland: Output,
    pub native: bool,
    pub rotation: Rotation,
    pub forced_rotation: Option<Rotation>,
    pub hour: u32,
    size: Size<i32, Physical>,
    pub screen: ScreenPrefs,
    saved: ScreenPrefs,
}
fn orientation(size: Size<i32, Physical>) -> Rotation {
    if size.w > size.h {
        Rotation::Right
    } else {
        Rotation::Upright
    }
}
impl OutputState {
    pub fn new(backend: &Backend, native: bool, forced_rotation: Option<Rotation>) -> Self {
        let output = Output::new(
            if native { "DSI-1" } else { "nested" }.into(),
            PhysicalProperties {
                size: if native { (71, 155) } else { (0, 0) }.into(),
                subpixel: Subpixel::Unknown,
                make: if native { "Google" } else { "nested" }.into(),
                model: if native { "Pixel 7 Pro" } else { "desktop" }.into(),
            },
        );

        let size = backend.size();
        let screen = display::load();
        Self {
            wayland: output,
            native,
            size,
            rotation: forced_rotation.unwrap_or_else(|| orientation(size)),
            forced_rotation,
            hour: display::current_hour(),
            saved: screen.clone(),
            screen,
        }
    }
    pub fn transform(&self) -> Transform {
        if self.native {
            self.rotation.transform()
        } else {
            Transform::Normal
        }
    }
    pub fn panel(&self, beside_camera: bool) -> Panel {
        let mut panel = Panel::scaled(
            self.transform().transform_size(self.size),
            self.rotation,
            beside_camera,
            self.screen.density as f64 / 100.,
        );
        panel.reduced_buffers = self.screen.reduced == 1;
        panel
    }
    pub fn publish(&self, refresh: i32, scale: f64) {
        let size = self.size;
        let mode = OutputMode { size, refresh };
        let old_mode = self.wayland.current_mode();
        self.wayland.change_current_state(
            Some(mode),
            Some(self.transform()),
            Some(smithay::output::Scale::Fractional(scale)),
            None,
        );
        self.wayland.set_preferred(mode);
        if let Some(old) = old_mode.filter(|old| *old != mode) {
            self.wayland.delete_mode(old);
        }
    }
}

impl Compositor {
    pub(super) fn update_output(&mut self) -> Result<()> {
        let _activity = std::mem::take(&mut self.shell.router.activity);
        let prefs = self.bar.bar.global::<shell_ui::Preferences>();
        let mut next = prefs.get_screen();
        if let Some(value) = self.shell.light.pending.take() {
            next.brightness = value;
            prefs.set_screen(next.clone());
        } else if !self.shell.sliding() {
            self.shell.light.value = (next.brightness as f64 - 1.) / 99.;
        }
        let rescaled = self.output.screen.density != next.density;
        if self.shell.playground.is_none() && self.output.saved != next && !self.shell.sliding() {
            if let Err(e) = settings::save_option("display", &display::encode(&next)) {
                tracing::warn!(%e,"save display preferences");
            } else {
                self.output.saved = next.clone();
            }
        }
        if self.output.screen != next {
            if rescaled
                || self.output.screen.reduced != next.reduced
                || self.shell.settings_active()
            {
                self.scheduler.request(Reason::Shell);
            }
            self.output.screen = next;
        }
        let mut settings_changed = false;
        let was_night = prefs.get_night_active();
        let night = display::night(&self.output.screen, self.output.hour);
        if was_night != night {
            prefs.set_night_active(night);
            settings_changed = true;
        }
        #[cfg(feature = "phone")]
        if let backend::Backend::Phone(phone) = &mut self.backend {
            let hz = self.scheduler.refresh_target(
                Instant::now(),
                self.output.screen.hz,
                _activity || self.shell.router.touching() || self.shell.animating(&self.bar),
            );
            phone.configure(&self.output.screen, hz, self.output.hour);
            // Only publish the confirmed refresh. A rate-only completion
            // leaves both the displayed snapshot and the framebuffer intact.
            let mode = phone.mode();
            if phone.ready()
                && self
                    .output
                    .wayland
                    .current_mode()
                    .is_some_and(|old| old.refresh != mode.refresh)
            {
                self.output.publish(
                    mode.refresh,
                    self.output.wayland.current_scale().fractional_scale(),
                );
                self.display.flush_clients()?;
            }
            if prefs.get_depth() != phone.depth {
                prefs.set_depth(phone.depth);
                settings_changed = true;
            }
            if prefs.get_calibrated() != phone.calibrated() {
                prefs.set_calibrated(phone.calibrated());
                settings_changed = true;
            }
        }
        if settings_changed {
            self.bar.invalidate_settings();
            if self.shell.wm.settings_index().is_some() {
                self.scheduler.request(Reason::Layout);
            }
        }
        if self.shell.playground.is_some() {
            match &self.backend {
                backend::Backend::Headless(_) => {}
                backend::Backend::Nested(nested) => self.shell.update_title(nested.window()),
                #[cfg(feature = "phone")]
                backend::Backend::Phone(_) => unreachable!(),
            }
        }

        Ok(())
    }

    pub(super) fn configure_geometry(&mut self, requests: &mut Requests) -> Option<Panel> {
        let size = self.backend.size();
        if size.w == 0 || size.h == 0 {
            return None;
        }
        let output = &mut self.output;
        let rotation = output.forced_rotation.unwrap_or_else(|| {
            if !output.native {
                orientation(size)
            } else if self.shell.rotation_locked {
                output.rotation
            } else {
                self.shell.orientation
            }
        });
        let changed = size != output.size || rotation != output.rotation;
        output.size = size;
        output.rotation = rotation;
        let panel = output.panel(self.session.beside_camera);
        let rescaled =
            output.wayland.current_scale().fractional_scale() != panel.pixels_per_logical;
        if changed || rescaled {
            self.shell
                .cancel(self.shell.motion_time(std::time::Instant::now()));
            self.server.cancel_touch();
            self.frames.borrow_mut().invalidate();
        }
        let refresh = self.backend.refresh();
        if changed
            || rescaled
            || output
                .wayland
                .current_mode()
                .is_some_and(|m| m.refresh != refresh)
        {
            requests.request(Reason::Output);
            output.publish(refresh, panel.pixels_per_logical);
            smithay::desktop::layer_map_for_output(&output.wayland).arrange();
        }
        Some(panel)
    }
}
