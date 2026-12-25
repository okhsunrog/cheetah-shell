//! Single in-flight Wi-Fi and sound operation. Keep absolute slider moves
//! coalesced without reordering them across a relative step, mute or output.
use crate::{
    services::Services,
    settings::{self, Settings, Toggle},
    shell_ui::{OutputRow, Preferences, Section, SettingsError, ShellUi},
    state::ShellState,
};
use slint::{ComponentHandle, Model};
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

const REFRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Controls {
    reply: Option<Receiver<Settings>>,
    pending: VecDeque<Toggle>,
    refresh: Option<Instant>,
}

fn uses_controls(page: Section) -> bool {
    matches!(
        page,
        Section::Main | Section::Wifi | Section::Password | Section::Sound
    )
}

impl Controls {
    pub fn push(&mut self, action: Toggle) {
        if let Toggle::SetVolume(value) = action
            && let Some(Toggle::SetVolume(last)) = self.pending.back_mut()
        {
            *last = value;
        } else {
            self.pending.push_back(action);
        }
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.reply.is_some() {
            return None;
        }
        self.refresh.map(|t| t.saturating_duration_since(now))
    }

    pub fn update(
        &mut self,
        ui: &ShellUi,
        input: &ShellState,
        services: &Services,
        settings_visible: bool,
        now: Instant,
    ) -> bool {
        if input.playground.is_some() {
            self.pending.clear();
            return false;
        }
        let visible = (input.policy().view().is_some() && input.shade.position > 0.)
            || (settings_visible && uses_controls(ui.bar.global::<Preferences>().get_section()));
        if !visible {
            self.refresh = None;
        }
        let dirty = match self.reply.as_ref().map(Receiver::try_recv) {
            Some(Ok(state)) => {
                self.reply = None;
                self.apply(ui, input.audio_held(), state)
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.reply = None;
                ui.bar.set_settings_error(SettingsError::Update);
                true
            }
            _ => false,
        };
        let due = visible && self.refresh.is_none_or(|t| now >= t);
        if self.reply.is_none() && (!self.pending.is_empty() || due) {
            self.reply = Some(settings::request(services, self.pending.pop_front()));
            self.refresh = visible.then_some(now + REFRESH);
        }
        dirty
    }

    fn apply(&self, ui: &ShellUi, audio_held: bool, state: Settings) -> bool {
        let mut dirty = false;
        if let Some(radio) = state.radio {
            let radio = radio.map(i32::from).unwrap_or(-1);
            dirty |= radio != ui.bar.get_radio();
            ui.bar.set_radio(radio);
        }
        let torch = state.torch.map_or(-1, i32::from);
        dirty |= torch != ui.bar.get_torch();
        ui.bar.set_torch(torch);
        let prefs = ui.bar.global::<Preferences>();
        if let Some(sound) = state.sound {
            dirty |= ui.bar.get_audible() != i32::from(sound.audible)
                || prefs.get_volume() != sound.volume;
            ui.bar.set_audible(i32::from(sound.audible));
            prefs.set_volume(sound.volume);
            let sys = ui.bar.global::<crate::shell_ui::SystemUi>();
            if !audio_held
                && !self
                    .pending
                    .iter()
                    .any(|t| matches!(t, Toggle::SetVolume(_)))
            {
                dirty |= sys.get_level() != sound.volume.round() as i32;
                sys.set_level(sound.volume.round() as i32);
            }
            sys.set_muted(!sound.audible);
            let outputs: Vec<_> = sound
                .outputs
                .into_iter()
                .map(|output| OutputRow {
                    key: output.key.into(),
                    name: output.name.into(),
                    active: output.active,
                    speakers: output.speakers,
                })
                .collect();
            if prefs.get_outputs().iter().ne(outputs.iter().cloned()) {
                prefs.set_outputs(outputs.as_slice().into());
                dirty = true;
            }
        } else {
            dirty |= ui.bar.get_audible() != -1;
            ui.bar.set_audible(-1);
            if prefs.get_outputs().row_count() != 0 {
                prefs.set_outputs(Default::default());
                dirty = true;
            }
        }
        let error = if state.failed {
            SettingsError::Update
        } else {
            SettingsError::None
        };
        dirty |= error != ui.bar.get_settings_error();
        ui.bar.set_settings_error(error);

        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_visible_consumers_request_periodic_audio_and_radio_state() {
        for page in [
            Section::Battery,
            Section::Display,
            Section::Motion,
            Section::Colors,
            Section::Health,
            Section::Pd,
        ] {
            assert!(!uses_controls(page));
        }
        for page in [
            Section::Main,
            Section::Sound,
            Section::Wifi,
            Section::Password,
        ] {
            assert!(uses_controls(page));
        }
        let now = Instant::now();
        let mut state = Controls::default();
        assert_eq!(state.timeout(now), None);
        state.refresh = Some(now + REFRESH);
        assert_eq!(state.timeout(now), Some(REFRESH));
        let (_tx, rx) = std::sync::mpsc::channel();
        state.reply = Some(rx);
        assert_eq!(state.timeout(now + REFRESH), None);
    }
    #[test]
    fn a_mute_separates_two_volume_drags() {
        let mut controls = Controls::default();
        for change in [
            Toggle::SetVolume(10),
            Toggle::SetVolume(40),
            Toggle::Sound,
            Toggle::SetVolume(75),
            Toggle::SetVolume(65),
        ] {
            controls.push(change);
        }
        assert!(matches!(
            controls.pending.make_contiguous(),
            [Toggle::SetVolume(40), Toggle::Sound, Toggle::SetVolume(65)]
        ));
    }
}
