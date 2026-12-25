//! Deliver the accumulated interaction once, before draining Slint actions.
use super::Session;
use crate::{
    input::ShellEvent,
    settings::Toggle,
    shell_ui::{Preferences, ShellUi},
    state::ShellState,
};
use i_slint_core::input::TouchPhase;
use slint::ComponentHandle;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    None,
    Pan,
    Settings,
    Shell,
}

impl Session {
    pub(super) fn deliver(
        &mut self,
        ui: &mut ShellUi,
        input: &mut ShellState,
        now: Instant,
    ) -> Change {
        let mut motion = input.settings_active();
        let mut reuse = false;
        if !motion {
            self.list_drag = None;
        }
        let section = ui.bar.global::<Preferences>().get_section();
        // Compare in Slint units. Near the end of a fling two different
        // samples can round to the same physical pixel.
        let old_scroll = ui.bar.global::<Preferences>().get_scroll_y();
        let dirty = !input.router.events.is_empty() || (input.settings_active() && ui.animating());
        slint::platform::update_timers_and_animations();
        for event in std::mem::take(&mut input.router.events) {
            motion &= matches!(event, ShellEvent::SettingsTouch(..));
            match event {
                ShellEvent::SettingsTouch(p, phase, time) => {
                    // A Flickable delays forwarding a press to its child. Avoid
                    // rasterizing a still list before the first few samples.
                    if phase == TouchPhase::Started {
                        self.list_drag = (ui.atlas.list.contains(p[1] * f64::from(ui.atlas.ph)))
                            .then_some((p, false));
                    }
                    ui.settings_touch(
                        p,
                        phase,
                        if input.playground.is_some() {
                            now
                        } else {
                            time
                        },
                    );
                    if let Some((start, panned)) = &mut self.list_drag {
                        *panned |= phase == TouchPhase::Moved
                            && ui.bar.global::<Preferences>().get_scroll_y() != old_scroll;
                        // Match Flickable::should_capture_mouse_direction on Linux.
                        // A shorter guard repaints the entire atlas just before
                        // Slint starts to move the viewport.
                        const DRAG_THRESHOLD: f64 = 8.;
                        let small = (p[0] - start[0]).abs() * input.light.width <= DRAG_THRESHOLD
                            && (p[1] - start[1]).abs() * input.height_dp <= DRAG_THRESHOLD;
                        reuse = *panned
                            || (small && matches!(phase, TouchPhase::Started | TouchPhase::Moved));
                    }
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        self.list_drag = None;
                    }
                }
                ShellEvent::SettingsBack if input.keyboard_up => {
                    input.keyboard_request = Some(crate::osk::Request::Dismiss);
                }
                ShellEvent::SettingsBack => ui.bar.global::<Preferences>().invoke_back(),
                ShellEvent::Volume(steps) => {
                    input.show_volume();
                    self.controls.push(Toggle::Volume(steps));
                }
                ShellEvent::VolumeTo(v) => {
                    self.controls.push(Toggle::SetVolume(v));
                    ui.bar
                        .global::<crate::shell_ui::SystemUi>()
                        .set_level(v as i32);
                }
                ShellEvent::Mute => self.controls.push(Toggle::Sound),
                ShellEvent::Notice(request) => input.notice_actions.push(request),
                ShellEvent::Power(choice) => self.choose_power(input, choice),
                ShellEvent::Key(text) => ui.key(text),
                #[cfg(feature = "phone")]
                ShellEvent::Edit(edit) => {
                    if ui.editing() {
                        edit.apply(ui.bar.window());
                    }
                }
                ShellEvent::Tap(p, layer, held) => ui.tap(p, layer, held),
                ShellEvent::Page(n) => ui.update_page(ui.bar.get_page() + n),
                ShellEvent::Search => ui.search(),
            }
        }
        // Slint still owns flick physics and hit testing. Pan the cached list
        // inside its guard bands while only the viewport offset changes.
        let pan = motion
            && (reuse || old_scroll != ui.bar.global::<Preferences>().get_scroll_y())
            && section == ui.bar.global::<Preferences>().get_section()
            && (0..=ui.atlas.overscan()).contains(&ui.list_offset())
            && std::env::var_os("CHEETAH_UNCACHED_SCROLL").is_none();
        if pan {
            Change::Pan
        } else if !dirty || (motion && ui.settings_current()) {
            // Fingers also move over a list at its end and between controls.
            Change::None
        } else if motion {
            Change::Settings
        } else {
            Change::Shell
        }
    }
}
