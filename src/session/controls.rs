//! One operation in flight for the sound and one for the radio. Keep absolute
//! slider moves coalesced without reordering them across a relative step, mute
//! or output.
use crate::{
    services::Services,
    settings::{self, Part, Reading, Settings, Sound, Toggle},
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

struct Lane {
    part: Part,
    reply: Option<Receiver<Settings>>,
    pending: VecDeque<Toggle>,
    refresh: Option<Instant>,
    failed: bool,
}

impl Lane {
    fn new(part: Part) -> Self {
        Self {
            part,
            reply: None,
            pending: VecDeque::new(),
            refresh: None,
            failed: false,
        }
    }

    fn push(&mut self, action: Toggle) {
        if let Toggle::SetVolume(value) = action
            && let Some(Toggle::SetVolume(last)) = self.pending.back_mut()
        {
            *last = value;
        } else {
            self.pending.push_back(action);
        }
    }

    fn timeout(&self, now: Instant) -> Option<Duration> {
        if self.reply.is_some() {
            return None;
        }
        self.refresh.map(|t| t.saturating_duration_since(now))
    }

    /// The answer, if there is one. A lost one counts as a failure.
    fn answer(&mut self) -> Option<Option<Reading>> {
        let answer = match self.reply.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
            Ok(state) => {
                self.failed = state.failed;
                Some(state.reading)
            }
        };
        self.failed |= answer.is_none();
        self.reply = None;
        Some(answer)
    }

    fn ask(&mut self, services: &Services, visible: bool, now: Instant) {
        if !visible {
            self.refresh = None;
        }
        let due = visible && self.refresh.is_none_or(|t| now >= t);
        if self.reply.is_none() && (!self.pending.is_empty() || due) {
            let change = self.pending.pop_front();
            self.reply = Some(settings::request(services, self.part, change));
            self.refresh = visible.then_some(now + REFRESH);
        }
    }
}

pub(super) struct Controls {
    sound: Lane,
    radio: Lane,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            sound: Lane::new(Part::Sound),
            radio: Lane::new(Part::Radio),
        }
    }
}

fn uses_controls(page: Section) -> bool {
    matches!(
        page,
        Section::Main | Section::Wifi | Section::Password | Section::Sound
    )
}

impl Controls {
    pub fn push(&mut self, action: Toggle) {
        match action.part() {
            Part::Sound => self.sound.push(action),
            Part::Radio => self.radio.push(action),
        }
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        let lanes = [&self.sound, &self.radio];
        lanes.iter().filter_map(|lane| lane.timeout(now)).min()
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
            self.sound.pending.clear();
            self.radio.pending.clear();
            return false;
        }
        let visible = (input.policy().view().is_some() && input.shade.position > 0.)
            || (settings_visible && uses_controls(ui.bar.global::<Preferences>().get_section()));
        let mut dirty = false;
        let mut answered = false;
        for lane in [&mut self.sound, &mut self.radio] {
            let answer = lane.answer();
            answered |= answer.is_some();
            match answer {
                // A finger on a slider knows better than a measurement, and
                // so does the level that it has left behind.
                Some(Some(Reading::Sound(sound))) => {
                    let held = input.audio_held()
                        || input.settings_held()
                        || (lane.pending.iter()).any(|t| matches!(t, Toggle::SetVolume(_)));
                    dirty |= show_sound(ui, held, sound);
                }
                Some(Some(Reading::Radio(radio, torch))) => dirty |= show_radio(ui, radio, torch),
                Some(None) => dirty = true,
                None => {}
            }
            lane.ask(services, visible, now);
        }
        let error = if self.sound.failed || self.radio.failed {
            SettingsError::Update
        } else {
            SettingsError::None
        };
        if answered && error != ui.bar.get_settings_error() {
            ui.bar.set_settings_error(error);
            dirty = true;
        }
        dirty
    }
}

fn show_radio(ui: &ShellUi, radio: Option<bool>, torch: Option<bool>) -> bool {
    let (radio, torch) = (radio.map_or(-1, i32::from), torch.map_or(-1, i32::from));
    let dirty = (radio, torch) != (ui.bar.get_radio(), ui.bar.get_torch());
    ui.bar.set_radio(radio);
    ui.bar.set_torch(torch);
    dirty
}

fn show_sound(ui: &ShellUi, held: bool, sound: Option<Sound>) -> bool {
    let prefs = ui.bar.global::<Preferences>();
    let Some(sound) = sound else {
        let dirty = ui.bar.get_audible() != -1 || prefs.get_outputs().row_count() != 0;
        ui.bar.set_audible(-1);
        if prefs.get_outputs().row_count() != 0 {
            prefs.set_outputs(Default::default());
        }
        return dirty;
    };
    let sys = ui.bar.global::<crate::shell_ui::SystemUi>();
    let mut dirty = ui.bar.get_audible() != i32::from(sound.audible);
    ui.bar.set_audible(i32::from(sound.audible));
    sys.set_muted(!sound.audible);
    if !held {
        let level = sound.volume.round() as i32;
        dirty |= prefs.get_volume() != sound.volume || sys.get_level() != level;
        prefs.set_volume(sound.volume);
        sys.set_level(level);
    }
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
    dirty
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
        state.sound.refresh = Some(now + REFRESH);
        assert_eq!(state.timeout(now), Some(REFRESH));
        let (tx, rx) = std::sync::mpsc::channel();
        state.sound.reply = Some(rx);
        assert_eq!(state.timeout(now + REFRESH), None);
        // The radio does not wait for a sound server that says nothing.
        state.push(Toggle::Volume(1));
        state.push(Toggle::Wifi);
        assert!(matches!(
            state.radio.pending.make_contiguous(),
            [Toggle::Wifi]
        ));
        assert!(state.sound.answer().is_none() && !state.sound.failed);
        drop(tx);
        assert!(matches!(state.sound.answer(), Some(None)));
        assert!(state.sound.failed && state.sound.reply.is_none() && !state.radio.failed);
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
            controls.sound.pending.make_contiguous(),
            [Toggle::SetVolume(40), Toggle::Sound, Toggle::SetVolume(65)]
        ));
    }
}
