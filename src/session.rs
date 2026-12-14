use crate::{
    input::ShellEvent,
    settings::{self, Settings, Toggle},
    shell_ui::{Action, CardAction, LaunchNotice, OutputRow, Preferences, SettingsError, ShellUi},
    state::ShellState,
};
use slint::{ComponentHandle, Model};
use smithay::{
    reexports::wayland_server::{DisplayHandle, Resource, protocol::wl_surface::WlSurface},
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};
use std::{
    collections::VecDeque,
    ffi::OsStr,
    process::Child,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

pub fn app_id(s: &WlSurface) -> Option<String> {
    with_states(s, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()?
            .lock()
            .ok()?
            .app_id
            .clone()
    })
}
#[derive(Default)]
pub struct Session {
    pub beside_camera: bool,
    pub sleep_requested: bool,
    children: Vec<Child>,
    settings: Option<Receiver<Settings>>,
    wifi: crate::wifi::Controller,
    power: crate::battery::Controller,
    pending: VecDeque<Toggle>,
    shade_visible: bool,
    list_drag: Option<([f64; 2], bool)>,
    last_read: Option<Instant>,
    message_until: Option<Instant>,
}
impl Session {
    pub fn new(beside_camera: bool) -> Self {
        Self {
            beside_camera,
            ..Default::default()
        }
    }
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        let timeout = self.message_until.map(|t| t.saturating_duration_since(now));
        let refresh = if self.shade_visible && self.settings.is_none() {
            self.last_read
                .map(|t| (t + Duration::from_secs(5)).saturating_duration_since(now))
        } else {
            None
        };
        timeout
            .into_iter()
            .chain(refresh)
            .chain(self.wifi.timeout(now))
            .chain(self.power.timeout(now))
            .min()
    }
    pub fn focus_launch(
        &mut self,
        dh: &DisplayHandle,
        input: &mut ShellState,
        ui: &mut ShellUi,
    ) -> bool {
        let Some(opening) = input
            .opening
            .as_mut()
            .filter(|o| o.waiting() && !o.expanding())
        else {
            return false;
        };
        let id = &ui.apps[opening.index].id;
        let task = input.wm.find_window(|s| {
            app_id(s).as_ref() == Some(id)
                || s.client()
                    .and_then(|c| c.get_credentials(dh).ok())
                    .is_some_and(|c| c.pid as u32 == opening.pid)
        });
        if let Some(index) = task.and_then(|id| input.wm.index(id)) {
            tracing::info!(desktop_id = %id, ?task, "launcher window mapped");
            ui.launched(opening.index);
            input.drawer = Default::default();
            input.wm.lift.reveal_app(index);
            opening.reveal = Some(Instant::now());
            true
        } else {
            false
        }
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
        use i_slint_core::input::TouchPhase;
        let motion_now = input.motion_time(now);
        let mut motion = input.settings_active();
        let mut reuse = false;
        if !motion {
            self.list_drag = None;
        }
        let section = ui.bar.global::<Preferences>().get_section();
        // Compare in Slint units. Near the end of a fling two different
        // samples can round to the same physical pixel.
        let old_scroll = ui.bar.global::<Preferences>().get_scroll_y();
        let mut dirty =
            !input.router.events.is_empty() || (input.settings_active() && ui.animating());
        slint::platform::update_timers_and_animations();
        for event in std::mem::take(&mut input.router.events) {
            motion &= matches!(event, ShellEvent::SettingsTouch(..));
            match event {
                ShellEvent::SettingsTouch(p, phase, time) => {
                    // A Flickable delays forwarding a press to its child. Avoid
                    // rasterizing a still list before the first few samples.
                    if phase == TouchPhase::Started {
                        self.list_drag = (p[1] * input.height_dp >= 66.).then_some((p, false));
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
                ShellEvent::SettingsBack => ui.bar.global::<Preferences>().invoke_back(),
                ShellEvent::Volume(steps) => {
                    input.show_volume();
                    self.pending.push_back(Toggle::Volume(steps));
                }
                ShellEvent::VolumeTo(v) => {
                    if let Some(Toggle::SetVolume(old)) = self.pending.back_mut() {
                        *old = v;
                    } else {
                        self.pending.push_back(Toggle::SetVolume(v));
                    }
                    ui.bar
                        .global::<crate::shell_ui::SystemUi>()
                        .set_level(v as i32);
                }
                ShellEvent::Mute => self.pending.push_back(Toggle::Sound),
                ShellEvent::Banner(id, index) => input.notice_actions.push((id, index)),
                ShellEvent::Key(text) => ui.key(text),
                #[cfg(feature = "phone")]
                ShellEvent::Edit(edit) => {
                    use slint::ComponentHandle;
                    if ui.editing() {
                        edit.apply(ui.bar.window());
                    }
                }
                ShellEvent::Tap(p, layer, held) => ui.tap(p, layer, held),
                ShellEvent::Page(n) => ui.update_page(ui.bar.get_page() + n),
            }
        }
        // Slint still owns flick physics and hit testing. Pan the cached list
        // inside its guard bands while only the viewport offset changes.
        let pan = motion
            && (reuse || old_scroll != ui.bar.global::<Preferences>().get_scroll_y())
            && section == ui.bar.global::<Preferences>().get_section()
            && (0..=ui.atlas.overscan()).contains(&ui.list_offset())
            && std::env::var_os("CHEETAH_UNCACHED_SCROLL").is_none();
        dirty &= !pan;
        // A Settings-only update leaves the drawer, shade and bars intact.
        // Keep invalidations pending even if a later input sample can pan.
        let settings_only = dirty && input.settings_active() && motion;
        if settings_only {
            ui.invalidate_settings();
            dirty = false;
        }
        let actions = std::mem::take(&mut *ui.actions.borrow_mut());
        for action in actions {
            dirty = true;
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
                    let Some(index) = input.wm.index(task) else {
                        continue;
                    };
                    let Some(card) = ui.headers.iter().find(|c| c.task == task) else {
                        continue;
                    };
                    if !input.wm.lift.in_overview() {
                        continue;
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
                                if let Some(app) = card.app
                                    && let Err(e) = ui.toggle_pin(app)
                                {
                                    tracing::warn!(%e, "save shortcut from recents");
                                }
                            }
                            CardAction::Inset => {
                                if let Some(id) = &card.id {
                                    input.inset_edits.push(id.clone());
                                }
                            }
                            CardAction::Close => input.wm.request_close(task),
                            CardAction::Menu => {}
                        }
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
                Action::Language(language) => {
                    if let Err(e) = ui.change_language(language) {
                        tracing::warn!(%e, "switch shell language");
                        ui.bar.set_settings_error(SettingsError::Language);
                    }
                }
                Action::Scan => self.wifi.scan(services, &ui.bar.global::<Preferences>()),
                Action::Connect(key, password) => {
                    self.wifi
                        .join(services, &ui.bar.global::<Preferences>(), key, password)
                }
                Action::Search => ui.update_page(0),
                Action::Page(n) => ui.update_page(ui.bar.get_page() + n),
                Action::Close => input.shade.close(motion_now),
                Action::Sleep => {
                    if ui.bar.get_can_sleep() && input.shade.position >= 0.99 && !input.dark {
                        self.sleep_requested = true;
                    }
                }
                Action::Expand => {
                    if input.drawer.position >= 0.99 {
                        input.drawer.close(motion_now);
                    } else {
                        input.drawer.open(motion_now);
                    }
                }
                Action::Pin(i) => {
                    self.message_until = None;
                    if let Err(e) = ui.toggle_pin(i) {
                        tracing::warn!("save home shortcut: {e}");
                        ui.bar.set_launch_notice(LaunchNotice::PinError);
                    }
                }
                Action::Launch(tile, origin) => {
                    let i = tile.app_index as usize;
                    let app = &ui.apps[i];
                    if app.id == crate::launcher::SETTINGS_ID {
                        input.show_settings(motion_now);
                        ui.launched(i);
                    } else if let Some(task) = input
                        .wm
                        .find_window(|s| app_id(s).as_ref() == Some(&app.id))
                    {
                        ui.launched(i);
                        input.drawer = Default::default();
                        input.wm.activate(task, motion_now);
                        ui.bar.set_launch_notice(LaunchNotice::None);
                    } else if input.playground.is_none() && input.opening.is_none() {
                        let token = activation.create_external_token(None).0;
                        match app.launch(socket, token.as_str()) {
                            Ok(child) => {
                                input.opening = Some(crate::launcher::Opening::new(
                                    origin,
                                    i,
                                    child.id(),
                                    ui,
                                    input.drawer.position,
                                    ui.atlas.raised(&input.wm.lift, input.drawer.position),
                                ));
                                ui.bar.set_launch_tile(tile);
                                ui.bar.set_launch_notice(LaunchNotice::None);
                                self.children.push(child);
                            }
                            Err(e) => {
                                tracing::warn!("{e:#}");
                                ui.bar.set_failed_app(tile.title);
                                ui.bar.set_launch_notice(LaunchNotice::LaunchError);
                            }
                        }
                    }
                }
                Action::ToggleWakeScreen => {
                    let next = !input.wake_screen;
                    match settings::save_option("wake-screen", if next { "1" } else { "0" }) {
                        Ok(()) => {
                            input.wake_screen = next;
                            ui.bar.global::<Preferences>().set_wake_screen(next);
                            ui.bar.set_settings_error(SettingsError::None);
                        }
                        Err(e) => {
                            tracing::warn!(%e, "saving wake screen preference");
                            ui.bar.set_settings_error(SettingsError::Update);
                        }
                    }
                }
                Action::ToggleBar => {
                    let next = !self.beside_camera;
                    match settings::save_side_bar(next) {
                        Ok(()) => {
                            self.beside_camera = next;
                            ui.bar.set_beside_camera(next);
                        }
                        Err(e) => {
                            tracing::warn!(%e, "saving landscape status bar position");
                            ui.bar.set_settings_error(SettingsError::Placement);
                        }
                    }
                }
                Action::Notification(id, index) => input.notice_actions.push((id, index)),
                Action::Rotate => {
                    input.rotation_locked = !input.rotation_locked;
                    ui.bar.set_rotation_locked(input.rotation_locked);
                }
                Action::Power(key, value) => self.power.change(key, value),
                Action::Toggle(kind) => self.pending.push_back(kind),
            }
        }
        self.children
            .retain_mut(|c| !matches!(c.try_wait(), Ok(Some(_))));
        if let Some(opening) = &mut input.opening {
            if !opening.expanded && !opening.expanding() {
                opening.expanded = true;
                input.requests.request(crate::scheduler::Reason::Animation);
            }
            if let Some(reveal) = opening.reveal {
                if reveal.elapsed() >= cheetah_look::LAUNCH_FADE {
                    input.opening = None;
                    input.requests.request(crate::scheduler::Reason::Animation);
                }
            } else if now >= opening.deadline() {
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
        if input.playground.is_some() {
            self.pending.clear();
            if dirty {
                ui.invalidate_chrome();
                ui.invalidate_settings();
            }
            return dirty || settings_only || pan;
        }
        let shown =
            !input.dark && !input.covered && (input.shade.position > 0. || input.settings_active());
        if let Some(result) = self.settings.as_ref().map(Receiver::try_recv) {
            match result {
                Ok(state) => {
                    self.settings = None;
                    if let Some(radio) = state.radio {
                        let radio = radio.map(i32::from).unwrap_or(-1);
                        dirty |= radio != ui.bar.get_radio();
                        ui.bar.set_radio(radio);
                    }
                    let prefs = ui.bar.global::<Preferences>();
                    if let Some(sound) = state.sound {
                        dirty |= ui.bar.get_audible() != i32::from(sound.audible)
                            || prefs.get_volume() != sound.volume;
                        ui.bar.set_audible(i32::from(sound.audible));
                        prefs.set_volume(sound.volume);
                        let sys = ui.bar.global::<crate::shell_ui::SystemUi>();
                        if !input.audio_held()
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
                }
                Err(TryRecvError::Disconnected) => self.settings = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let refresh_due = shown
            && (!self.shade_visible
                || self
                    .last_read
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5)));
        if self.settings.is_none() && (!self.pending.is_empty() || refresh_due) {
            self.settings = Some(settings::request(services, self.pending.pop_front()));
            self.last_read = Some(now);
        }
        self.shade_visible = shown;
        let battery_dirty = self.power.update(
            services,
            ui,
            input.settings_active() && !input.dark && !input.covered,
        );
        if battery_dirty {
            ui.invalidate_settings();
        }
        dirty |= self
            .wifi
            .update(services, ui, shown && input.settings_active());
        if dirty {
            ui.invalidate_chrome();
            ui.invalidate_settings();
        }
        dirty || settings_only || pan || battery_dirty
    }
}
