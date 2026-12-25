//! Display policy and the geometry last advertised to Wayland clients.
use super::Compositor;
use crate::{
    backend::{self, Backend},
    display,
    panel::{Panel, Rotation},
    scheduler::{Reason, Requests},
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
    queued: ScreenPrefs,
}
#[cfg(feature = "phone")]
fn panel_size((width, height): display::Size) -> shell_ui::PanelSize {
    shell_ui::PanelSize {
        width: width.into(),
        height: height.into(),
    }
}
/// Offer the mode sizes of the connector in Settings.
#[cfg(feature = "phone")]
pub(super) fn offer_sizes(prefs: &shell_ui::Preferences<'_>, phone: &crate::phone::Phone) {
    let sizes: Vec<_> = phone.sizes().iter().copied().map(panel_size).collect();
    prefs.set_panel_sizes(std::rc::Rc::new(slint::VecModel::from(sizes)).into());
    prefs.set_panel_size(panel_size(phone.resolution()));
}
fn orientation(size: Size<i32, Physical>) -> Rotation {
    if size.w > size.h {
        Rotation::Right
    } else {
        Rotation::Upright
    }
}
impl OutputState {
    pub fn new(
        backend: &Backend,
        native: bool,
        forced_rotation: Option<Rotation>,
        mode: display::RotationMode,
    ) -> Self {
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
            rotation: forced_rotation.unwrap_or_else(|| {
                if native {
                    mode.resolve(orientation(size))
                } else {
                    orientation(size)
                }
            }),
            forced_rotation,
            hour: display::current_hour(),
            queued: screen.clone(),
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
    /// The panel mode sets the size. Its width relative to the native 1440
    /// scales the density, so the layout in logical pixels does not change.
    pub fn panel(&self, beside_camera: bool) -> Panel {
        Panel::scaled(
            self.transform().transform_size(self.size),
            self.rotation,
            beside_camera,
            self.screen.density as f64 / 100.,
        )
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
        if self.output.screen != next {
            if rescaled || self.shell.settings_active() {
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
            let hz = self.scheduler.cadence.target(
                Instant::now(),
                self.output.screen.hz,
                _activity || self.shell.router.touching() || self.shell.animating(&self.bar),
            );
            phone.dim = self.shell.dimmed;
            phone.configure(&self.output.screen, hz, self.output.hour, &self.services);
            if let Some((width, height)) = phone.take_rejected() {
                // Nothing changed on the panel. Show and save what it runs.
                let (w, h) = phone.resolution();
                tracing::warn!(
                    width,
                    height,
                    "resolution was not applied, restoring {w} × {h} in the preferences"
                );
                self.output.screen.width = w.into();
                self.output.screen.height = h.into();
                prefs.set_screen(self.output.screen.clone());
                settings_changed = true;
            }
            let current = panel_size(phone.resolution());
            if prefs.get_panel_size() != current {
                prefs.set_panel_size(current);
                settings_changed = true;
            }
            let mode = phone.mode();
            // The swapchain already has the selected size. The frame that
            // carries the mode needs the new layout.
            if mode.size != self.output.size {
                self.scheduler.request(Reason::Output);
            }
            // Only publish the confirmed refresh. A rate-only completion
            // leaves both the displayed snapshot and the framebuffer intact.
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
        // Queue a new resolution for the preference writer only once the
        // kernel has completed the switch. One that takes the session down
        // is then not repeated at the next start.
        let record = if self.backend.shows(&self.output.screen) {
            self.output.screen.clone()
        } else {
            ScreenPrefs {
                width: self.output.queued.width,
                height: self.output.queued.height,
                ..self.output.screen.clone()
            }
        };
        if self.shell.playground.is_none() && self.output.queued != record && !self.shell.sliding()
        {
            self.services
                .save(crate::services::preferences::Edit::Display(
                    display::encode(&record),
                ));
            self.output.queued = record;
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
            } else {
                self.shell.rotation_mode.resolve(self.shell.orientation)
            }
        });
        let changed = size != output.size || rotation != output.rotation;
        output.size = size;
        output.rotation = rotation;
        if let Some(p) = &mut self.shell.playground {
            p.rotation = rotation;
        }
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
        }
        Some(panel)
    }
}
