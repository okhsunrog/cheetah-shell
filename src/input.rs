//! One contact policy shared by nested, native and synthetic input.
//! Convert device events at the boundary, arbitrate, then apply effects.
use crate::focus::KeyboardTarget;
use crate::gesture::arena::{Arena, Kind};
use crate::notifications::list::Spot;
use crate::scheduler::Reason;
use crate::state::ShellState;
use smithay::backend::input::{ButtonState, KeyState, Keycode, TouchSlot};
use smithay::reexports::winit::keyboard::NamedKey;
use std::time::{Duration, Instant};

mod backend;
pub(crate) use backend::event_instant;

#[derive(Clone, Copy)]
pub enum Layer {
    Recents,
    Drawer,
    Shortcuts,
    Shade,
}

use i_slint_core::input::TouchPhase;
pub enum ShellEvent {
    SettingsTouch([f64; 2], TouchPhase, Instant),
    SettingsBack,
    Tap([f64; 2], Layer, bool),
    Page(i32),
    Search,
    Volume(i32),
    VolumeTo(u32),
    Mute,
    Notice(crate::notifications::Request),
    Power(crate::power_menu::Choice),
    Key(String),
    #[cfg(feature = "phone")]
    Edit(crate::editor::Edit),
}
pub enum ClientEvent {
    Scroll(i16),
    TouchDown(TouchSlot, [f64; 2], u32),
    // A joining contact may only reuse a target chosen by the first down.
    TouchJoin(TouchSlot, [f64; 2], u32),
    // Cancel and send Back only if the seat accepted the initial contact.
    CaptureBack,
    TouchBack(u32),
    TouchMotion(TouchSlot, [f64; 2], u32),
    TouchUp(TouchSlot, u32),
    TouchFrame,
    TouchCancel,
    Key(Keycode, KeyState, u32),
    Back(u32),
    Motion([f64; 2]),
    Leave,
    Button(ButtonState),
}
#[derive(Default)]
pub struct Light {
    pub width: f64,
    pub settings_y: Option<f64>,
    pub value: f64,
    pub pending: Option<i32>,
}
impl Light {
    pub fn shade_y(height: f64) -> f64 {
        if height < 500. { 77. } else { 111. }
    }
    fn slide(&mut self, x: f64) {
        self.value = ((x * self.width - 32.) / (self.width - 64.).max(1.)).clamp(0., 1.);
        self.pending = Some(1 + (self.value * 99.).round() as i32);
    }
}
enum Contact {
    /// And the button of the player that it began on. A swipe may begin there.
    Cover([f64; 2], Option<crate::media::Press>),
    /// A key of the PIN has done its work when it was pressed.
    Pad,
    Power(Option<crate::power_menu::Choice>),
    Audio(bool),
    Banner(crate::system::Banner, bool, [f64; 2]),
    Light {
        preview: bool,
    },
    HomeEdge {
        start: [f64; 2],
        shade: bool,
        keys: Option<crate::osk::Request>,
    },
    Card {
        hit: Option<crate::recents::CardHit>,
        start: [f64; 2],
        modal: bool,
    },
    Settings,
    SettingsEdge {
        start: [f64; 2],
        down: Instant,
    },
    SideBar([f64; 2]),
    Navigation {
        tap_at: Option<[f64; 2]>,
        /// The button of the on-screen keyboard under the finger.
        keys: Option<crate::osk::Request>,
    },
    Client,
    Launcher {
        start: [f64; 2],
        down: Instant,
        top: f64,
        /// On Home the other way brings the shade, from anywhere.
        home: bool,
    },
    Shade {
        start: [f64; 2],
        open: bool,
    },
    /// The list of notifications on the open shade.
    Notices {
        start: [f64; 2],
        spot: Option<Spot>,
        /// Of the list on the display.
        revision: crate::notifications::Revision,
        /// Whether the list scrolls with a finger that goes up, or down.
        reach: (bool, bool),
    },
    /// On the line of the player.
    Seek {
        start: [f64; 2],
        turn: u64,
    },
}
/// Locations are normalized to the whole, unrotated output, as in libinput.
#[derive(Clone, Copy, Debug)]
pub enum Touch {
    Down(TouchSlot, [f64; 2]),
    Motion(TouchSlot, [f64; 2]),
    Up(TouchSlot),
    Cancel,
    Frame,
}
pub mod control;
pub mod diagnostics;
mod playground;
pub use playground::Playground;

mod keyboard;
mod recognition;
mod record;
mod release;
mod target;
use target::Target;
mod router;
pub use router::InputRouter;
use router::{Dispatch, Recipient};

impl ShellState {
    /// Map a fraction of the panel, as libinput reports a contact, to a
    /// fraction of the work area. Neither depends on the panel mode.
    pub(crate) fn content(&self, x: f64, y: f64) -> [f64; 2] {
        let p = self.touch_transform.transform_point_in(
            smithay::utils::Point::<_, smithay::utils::Logical>::from((x, y)),
            &(1., 1.).into(),
        );
        let (x, y) = (p.x, p.y);
        let [l, t, w, h] = self.viewport;
        [(x - l) / w, (y - t) / h]
    }
    fn fullscreen(&self, frame: Option<&crate::layout::ShellFrame>) -> bool {
        #[cfg(test)]
        if self.frames.is_none() && frame.is_none() {
            return self.simulated_fullscreen;
        }
        frame.is_some_and(|f| f.immersive)
    }
    fn top_shade_edge(&self, p: [f64; 2], frame: Option<&crate::layout::ShellFrame>) -> bool {
        if self.fullscreen(frame) {
            // content() uses the normal work area, even for pixels above it.
            // Measure the shade gesture from the physical top of the output.
            let [_, top, _, height] = self.viewport;
            (p[1] + top / height) * self.height_dp < 8.
        } else {
            p[1] < 0. || (self.side_status && p[1] * self.height_dp < 8.)
        }
    }

    pub fn tasks_changed(&mut self, now: Instant) {
        // Header coordinates point into a compact atlas. Never replay a tap
        // against the replacement header when its sprite slot is reused.
        if matches!(self.router.contact, Some(Contact::Card { .. }))
            && self.gesture().accepts(Kind::Tap)
        {
            self.cancel(now);
        }
        self.cards = Default::default();
    }
    /// The card of the player comes, goes or gets another player, and what is
    /// below it on the shade moves. A tap must not reach something else.
    pub fn media_changed(&mut self, now: Instant) {
        let stale = match self.router.contact {
            Some(Contact::Shade { .. }) => self.gesture().accepts(Kind::Tap),
            Some(Contact::Seek { .. }) => true,
            _ => false,
        };
        if stale {
            self.cancel(now);
        }
    }
    /// The button of the player on the displayed cover.
    fn media_hit(
        &self,
        p: [f64; 2],
        frame: Option<&crate::layout::ShellFrame>,
    ) -> Option<crate::media::Press> {
        let press = frame?.media.as_ref()?.hit(frame?.pixel(p))?;
        self.media.accepts(press).then_some(press)
    }
    fn system_hit(
        &self,
        p: [f64; 2],
        frame: Option<&crate::layout::ShellFrame>,
    ) -> Option<crate::system::Hit> {
        if let Some(frame) = frame {
            return frame.system_hit(p);
        }
        if self.frames.is_some() {
            return None;
        }
        // Gesture simulations have logical dimensions but no output.
        let bounds = crate::panel::rect(
            0,
            0,
            self.light.width.round() as i32,
            self.height_dp.round() as i32,
        );
        crate::system::Stack::sample(self, bounds, bounds, 1.)
            .hit((p[0] * self.light.width, p[1] * self.height_dp).into(), 1.)
    }
    fn displayed_hit(&self, p: [f64; 2]) -> Option<crate::system::Hit> {
        self.system_hit(p, self.shown().as_ref().and_then(|s| s.shell.as_ref()))
    }
    fn audio_drag(&mut self, p: [f64; 2]) {
        let y = self
            .shown()
            .as_ref()
            .and_then(|s| s.shell.as_ref())
            .and_then(|f| {
                let volume = f.layers.volume()?;
                Some((f.pixel(p).y - f64::from(volume.loc.y)) / f.atlas.scale)
            })
            .unwrap_or_else(|| p[1] * self.height_dp - self.volume_top());
        let percent = ((1. - (y - 9.) / 113.) * 100.).clamp(0., 100.).round() as u32;
        self.router.events.push(ShellEvent::VolumeTo(percent));
        self.requests.request(Reason::Shell);
    }
    pub fn repeat_volume(&mut self, now: Instant) {
        if let Some((step, due, end)) = self.router.volume_key
            && now >= due
        {
            if now >= end {
                self.router.volume_key = None;
            } else {
                self.router.events.push(ShellEvent::Volume(step));
                self.router.volume_key = Some((step, now + Duration::from_millis(100), end));
            }
        }
    }
    pub fn show_volume(&mut self) {
        self.overlays.volume_until =
            Some(self.motion_time(Instant::now()) + Duration::from_secs(3));
        self.requests.request(Reason::Shell);
    }
    pub fn audio_held(&self) -> bool {
        matches!(self.router.contact, Some(Contact::Audio(_)))
    }
    pub fn settings_held(&self) -> bool {
        matches!(self.router.contact, Some(Contact::Settings))
    }
    fn over_app(&self, p: [f64; 2]) -> bool {
        self.over_app_in(p, self.shown().as_deref())
    }
    fn over_app_in(&self, p: [f64; 2], shown: Option<&crate::snapshot::SceneSnapshot>) -> bool {
        let frame = shown.and_then(|s| s.shell.as_ref());
        if !self.policy().accepts_layers() || self.system_hit(p, frame).is_some() {
            return false;
        }
        if self.frames.is_some() {
            let Some(scene) = shown else {
                return false;
            };
            let Some(frame) = &scene.shell else {
                return false;
            };
            if frame.opening.is_some() || self.opening.is_some() {
                return false;
            }
            let active = self
                .wm
                .active()
                .and_then(|task| task.surface())
                .filter(|_| !self.drawer.engaged());
            return scene
                .input_at(active, false, frame.pixel(p))
                .is_some_and(|(_, hit)| hit.is_some());
        }
        // Gesture-only simulations have no Wayland scene.
        let [left, top, width, height] = self.viewport;
        let hit = if self.fullscreen(frame) {
            [left + p[0] * width, top + p[1] * height]
        } else {
            p
        };
        self.wm.lift.active_index().is_some()
            && !self.settings_active()
            && !self.drawer.engaged()
            && hit.iter().all(|v| (0. ..=1.).contains(v))
    }
    /// How far a finger takes the banner along, in dp.
    pub fn banner_pull(&self) -> [f64; 2] {
        let Some(Contact::Banner(_, false, start)) = &self.router.contact else {
            return [0., 0.];
        };
        let p = self.router.pointer;
        let dx = (p[0] - start[0]) * self.light.width;
        let dy = (p[1] - start[1]) * self.height_dp;
        if dx.abs() > dy.abs() {
            [dx, 0.]
        } else {
            // Down opens the shade. The banner only says that it has understood.
            [0., dy.min(24.)]
        }
    }
    /// Follows a finger on the list once it is clear what the finger does.
    fn move_notices(&mut self, p: [f64; 2], now: Instant) {
        let at = self.list.point(p);
        match self.router.arena.winner() {
            Some(Kind::Page) => self.list.drag(at.1, now),
            Some(Kind::Dismiss) => {
                if let Some(Contact::Notices {
                    spot: Some(spot), ..
                }) = &self.router.contact
                {
                    self.list.swipe(spot, at.0, now);
                }
            }
            Some(Kind::Shade) => {
                if !self.shade.held() {
                    self.shade.begin(p[1], now);
                }
                self.shade.motion(p[1]);
            }
            _ => {}
        }
    }
    fn on_handle(&self, p: [f64; 2]) -> bool {
        p[1] >= self.handle_top && (self.handle_x[0]..=self.handle_x[1]).contains(&p[0])
    }
    pub fn preview(&self) -> bool {
        matches!(self.router.contact, Some(Contact::Light { preview: true }))
    }
    pub fn sliding(&self) -> bool {
        matches!(self.router.contact, Some(Contact::Light { .. }))
    }
    fn hit_light(&self, p: [f64; 2], frame: Option<&crate::layout::ShellFrame>) -> bool {
        let y = p[1] * self.height_dp;
        let x = p[0] * self.light.width;
        if x < 14. || x > self.light.width - 14. {
            return false;
        }
        if self.shade.position >= 0.99 {
            let top = Light::shade_y(self.height_dp);
            return (top..top + 60.).contains(&y);
        }
        self.shade.position == 0.
            && self.settings_active()
            && !self.drawer.engaged()
            && frame.is_none_or(|f| f.atlas.list.contains(p[1] * f64::from(f.atlas.ph)))
            && self
                .light
                .settings_y
                .is_some_and(|top| (top..top + 60.).contains(&y))
    }
    fn down(&mut self, p: [f64; 2], now: Instant) {
        self.begin_contact(self.press_target(p), p, now);
    }

    fn begin_contact(&mut self, target: Target, p: [f64; 2], now: Instant) {
        if matches!(target, Target::Blocked) {
            if self.router.contact.is_none() {
                self.router.arena = Arena::default();
            }
            return;
        }
        if !matches!(target, Target::Audio { .. } | Target::Power(_))
            && self.overlays.volume_until.take().is_some()
        {
            self.requests.request(Reason::Shell);
        }
        if !matches!(
            target,
            Target::Audio { .. }
                | Target::Cover
                | Target::Media(_)
                | Target::Pad(_)
                | Target::Banner(..)
                | Target::Power(_)
        ) {
            self.opening = None;
        }
        let contact = match target {
            Target::Blocked => return,
            Target::DismissOpening => {
                self.requests.request(Reason::Shell);
                return;
            }
            Target::Audio { mute } => {
                self.show_volume();
                if !mute {
                    self.audio_drag(p);
                }
                Contact::Audio(mute)
            }
            Target::Cover => Contact::Cover(p, None),
            Target::Media(press) => Contact::Cover(p, Some(press)),
            Target::Seek(turn) => Contact::Seek { start: p, turn },
            Target::Pad(key) => {
                self.press_pad(key);
                Contact::Pad
            }
            Target::Power(row) => Contact::Power(row),
            Target::Banner(banner, close) => Contact::Banner(banner, close, p),
            Target::SideBar => Contact::SideBar(p),
            Target::HomeEdge {
                shade,
                position,
                keys,
            } => {
                self.router.client_events.push(ClientEvent::Leave);
                let sheet = if shade {
                    &mut self.shade
                } else {
                    &mut self.drawer
                };
                sheet.position = position;
                sheet.begin(p[1], now);
                Contact::HomeEdge {
                    start: p,
                    shade,
                    keys,
                }
            }
            Target::Light => {
                self.light.slide(p[0]);
                self.requests.request(Reason::Shell);
                Contact::Light {
                    preview: self.shade.position >= 0.99,
                }
            }
            Target::Notices(spot, revision) => {
                self.router.client_events.push(ClientEvent::Leave);
                // A finger that stops the list means nothing else.
                let spot = spot.filter(|_| !self.list.stop());
                Contact::Notices {
                    start: p,
                    spot,
                    revision,
                    reach: self.list.reach(),
                }
            }
            Target::Shade(position) => {
                self.shade.position = position;
                self.router.client_events.push(ClientEvent::Leave);
                self.shade.begin(p[1], now);
                Contact::Shade {
                    start: p,
                    open: position >= 0.99,
                }
            }
            Target::Card { hit, modal, index } => {
                if !modal {
                    self.wm.lift.down(p[0], p[1], self.height_dp, now);
                    self.wm.lift.bind_displayed_card(index);
                }
                Contact::Card {
                    start: p,
                    modal,
                    hit,
                }
            }
            Target::Launcher { position, top } => {
                self.drawer.position = position;
                self.drawer
                    .begin(-p[1] / (1. - self.wm.lift.sheet_fraction()), now);
                Contact::Launcher {
                    start: p,
                    down: now,
                    top,
                    home: position == 0. && self.wm.view() == crate::wm::View::Home,
                }
            }
            Target::SettingsEdge => Contact::SettingsEdge {
                start: p,
                down: now,
            },
            Target::Settings => {
                self.router
                    .events
                    .push(ShellEvent::SettingsTouch(p, TouchPhase::Started, now));
                Contact::Settings
            }
            Target::Client | Target::Layer { .. } => {
                self.router.client_events.extend([
                    ClientEvent::Motion(p),
                    ClientEvent::Button(ButtonState::Pressed),
                ]);
                Contact::Client
            }
            Target::Navigation { tap, keys, binding } => {
                self.router.client_events.push(ClientEvent::Leave);
                self.wm.lift.down(p[0], p[1], self.height_dp, now);
                if let target::CardBinding::Displayed(index) = binding {
                    self.wm.lift.bind_displayed_card(index);
                }
                Contact::Navigation {
                    tap_at: tap.then_some(p),
                    keys,
                }
            }
        };
        self.router.arena = Arena::for_contact(&contact);
        self.router.contact = Some(contact);
        self.offer_keyboard(p, now);
    }
    fn press_pad(&mut self, key: crate::pin::Key) {
        // The chip's pause does not follow the clock of a slowed motion.
        self.pin.press(key, Instant::now());
        self.requests.request(Reason::Shell);
    }
    pub fn gesture(&self) -> Arena {
        self.wm.lift.arena().unwrap_or(self.router.arena)
    }
    fn motion(&mut self, p: [f64; 2], now: Instant) {
        if let Some(contact) = &self.router.contact
            && self.wm.lift.arena().is_none()
        {
            self.router
                .arena
                .observe(contact, p, self.router.back.extent);
        }
        match self.router.contact {
            Some(Contact::Cover(start, _)) => {
                if !self.pin.open() {
                    self.pull = ((start[1] - p[1]) * self.height_dp).clamp(0., 150.);
                }
            }
            Some(Contact::Audio(mute)) => {
                if !mute {
                    self.audio_drag(p);
                }
                return;
            }
            Some(Contact::Power(_) | Contact::Pad) => return,
            Some(Contact::Banner(..)) => {}
            Some(Contact::Light { .. }) => {
                self.light.slide(p[0]);
            }
            Some(Contact::HomeEdge { .. })
                if self.router.arena.winner() == Some(Kind::Keyboard) =>
            {
                return;
            }
            Some(Contact::HomeEdge { start, shade, .. }) => {
                let sheet = if shade {
                    &mut self.shade
                } else {
                    &mut self.drawer
                };
                // Match the finger while lifting. Reversal returns to the original detent.
                sheet.motion(p[1].min(start[1]));
            }
            Some(Contact::Card { modal, .. }) => {
                if !modal {
                    self.wm.lift.motion(p[0], p[1], now);
                }
            }
            Some(Contact::Settings) => {
                self.router
                    .events
                    .push(ShellEvent::SettingsTouch(p, TouchPhase::Moved, now));
            }
            Some(Contact::SettingsEdge { start, down })
                if self.router.arena.winner() == Some(Kind::Settings) =>
            {
                self.router.contact = Some(Contact::Settings);
                self.router.events.extend([
                    ShellEvent::SettingsTouch(start, TouchPhase::Started, down),
                    ShellEvent::SettingsTouch(p, TouchPhase::Moved, now),
                ]);
            }
            Some(Contact::SettingsEdge { start, .. } | Contact::SideBar(start)) => {
                if self.router.arena.winner() == Some(Kind::Back) {
                    self.router.back.drag(start, p);
                }
            }
            Some(Contact::Shade { .. }) => {
                self.shade.motion(p[1]);
            }
            Some(Contact::Seek { start, .. }) => match self.router.arena.winner() {
                Some(Kind::Seek) => {
                    self.media.held = Some(self.media.part(p[0] * self.light.width));
                }
                Some(Kind::Shade) => {
                    self.shade.begin(start[1], now);
                    self.shade.motion(p[1]);
                    self.router.contact = Some(Contact::Shade { start, open: true });
                }
                _ => {}
            },
            Some(Contact::Notices { .. }) => self.move_notices(p, now),
            Some(Contact::Launcher { start, .. })
                if self.router.arena.winner() == Some(Kind::Shade) =>
            {
                self.drawer.cancel(now);
                self.router.client_events.push(ClientEvent::Leave);
                self.shade.begin(start[1], now);
                self.shade.motion(p[1]);
                self.router.contact = Some(Contact::Shade { start, open: false });
            }
            Some(Contact::Launcher { .. }) => {
                if self.router.arena.winner() == Some(Kind::Drawer) {
                    self.drawer
                        .motion(-p[1] / (1. - self.wm.lift.sheet_fraction()));
                }
            }
            Some(Contact::Client) => {
                self.router.client_events.push(ClientEvent::Motion(p));
                return;
            }
            Some(Contact::Navigation { .. }) => {
                self.wm.lift.motion(p[0], p[1], now);
            }
            None => {
                self.router
                    .client_events
                    .push(if self.over_app(p) && !self.on_handle(p) {
                        ClientEvent::Motion(p)
                    } else {
                        ClientEvent::Leave
                    });
                return;
            }
        };
        self.requests.request(Reason::Shell);
    }
    fn up(&mut self, now: Instant) {
        self.finish_contact(now, None);
    }
    fn finish_contact(&mut self, now: Instant, touch: Option<(TouchSlot, u32, u32)>) {
        if let Some(contact) = self.router.contact.take() {
            // The final sample itself may cross the hold deadline.
            if self.wm.lift.arena().is_some() {
                self.wm.lift.animate(now);
            }
            self.router.arena = self.gesture();
            let finish = self.release(contact, now);
            if self.router.arena.winner() == Some(Kind::Back) {
                if !self.router.back.armed() {
                    self.router.arena.cancel();
                }
                self.router.back.finish(now);
            }
            self.router.arena.complete(Kind::Tap);
            self.apply_finish(finish, now, touch);
        }
    }

    fn apply_finish(
        &mut self,
        finish: release::Finish,
        now: Instant,
        touch: Option<(TouchSlot, u32, u32)>,
    ) {
        use release::{Action, Motion};
        match finish.motion {
            Motion::None => {}
            Motion::ResetCover => self.pull = 0.,
            Motion::LeaveLine => self.media.held = None,
            Motion::CancelDeck => self.wm.lift.cancel(now),
            Motion::FinishDeck => self.wm.finish_deck(now),
            Motion::CancelDrawer => self.drawer.cancel(now),
            Motion::FinishDrawer(y) => self.drawer.end(y, now),
            Motion::CancelShade => self.shade.cancel(now),
            Motion::FinishShade(y) => self.shade.end(y, now),
            Motion::CancelNotices => {
                self.list.cancel(now);
                self.shade.cancel(now);
            }
            Motion::FinishNotices => self.list.release(now),
        }
        let p = self.router.pointer;
        match finish.action {
            Action::None => {}
            Action::Uncover => self.uncover(),
            Action::LeavePad => self.pin.close(),
            Action::ReleaseKey => self.pin.release(),
            Action::Media(order) => self.media_orders.push(order),
            Action::Volume { mute } => {
                if mute {
                    self.router.events.push(ShellEvent::Mute);
                }
                self.show_volume();
            }
            Action::Brightness(x) => self.light.slide(x),
            Action::Home => {
                self.shade.close(now);
                self.drawer.close(now);
                self.cards.selected = None;
                self.wm.lift.go_home(now);
            }
            Action::LeaveOverview => self.wm.lift.go_home(now),
            Action::ClearSelection => self.cards.selected = None,
            Action::Keyboard(request) => self.keyboard_request = Some(request),
            Action::ClosePowerMenu => self.close_power_menu(),
            Action::CloseShade => self.shade.close(now),
            Action::OpenShade => self.shade.open(now),
            Action::ToggleNotices(spot) => self.list.toggle(&spot),
            Action::Shell(event) => self.router.events.push(event),
            Action::SettingsTap(start, down) => self.router.events.extend([
                ShellEvent::SettingsTouch(start, TouchPhase::Started, down),
                ShellEvent::SettingsTouch(p, TouchPhase::Ended, now),
            ]),
            Action::ClientBack => self.router.client_events.push(ClientEvent::Back(
                (self.router.touch_time_us.unwrap_or(0) / 1000) as u32,
            )),
            Action::ClientTap(start) => {
                // Replay a deferred bottom-strip tap with its original input device.
                if let Some((slot, down, up)) = touch {
                    self.router.client_events.extend([
                        ClientEvent::TouchDown(slot, start, down),
                        ClientEvent::TouchFrame,
                        ClientEvent::TouchUp(slot, up),
                    ]);
                } else {
                    self.router.client_events.extend([
                        ClientEvent::Motion(p),
                        ClientEvent::Button(ButtonState::Pressed),
                        ClientEvent::Button(ButtonState::Released),
                    ]);
                }
            }
            Action::ReleaseButton => {
                self.router
                    .client_events
                    .push(ClientEvent::Button(ButtonState::Released));
                return;
            }
        }
        self.requests.request(Reason::Shell);
    }

    pub fn cancel(&mut self, now: Instant) {
        self.router.swallowed.clear();
        self.reset_pointer();
        self.router.arena = self.gesture();
        self.router.arena.cancel();
        self.pull = 0.;
        self.router.client_events.push(ClientEvent::Leave);
        if let Some(contact) = self.router.contact.take() {
            let finish = release::Finish::cancel(contact, self.router.pointer, now);
            self.apply_finish(finish, now, None);
        }
        if self.router.back.indicator().is_some() {
            self.requests.request(Reason::Shell);
        }
        self.router.cancel_touch();
    }
    /// The first touch of a dimmed display answers whether anybody is there.
    /// It does nothing else until it is lifted. The next finger counts.
    fn only_lights(&mut self, sample: Touch) -> bool {
        let swallowed = &mut self.router.swallowed;
        match sample {
            Touch::Down(slot, _) => {
                swallowed.retain(|s| *s != slot);
                let first = std::mem::take(&mut self.dimmed);
                if first {
                    swallowed.push(slot);
                }
                first
            }
            Touch::Motion(slot, _) => swallowed.contains(&slot),
            Touch::Up(slot) => {
                let count = swallowed.len();
                swallowed.retain(|s| *s != slot);
                swallowed.len() != count
            }
            Touch::Cancel => {
                swallowed.clear();
                false
            }
            Touch::Frame => false,
        }
    }
    pub fn touch(&mut self, sample: Touch, us: u64, now: Instant) {
        if self.dark() {
            return;
        }
        self.router.activity = true;
        if self.only_lights(sample) {
            return;
        }
        self.record_touch(now, sample);
        if matches!(sample, Touch::Down(..) | Touch::Motion(..) | Touch::Up(_)) {
            self.router.touch_time_us = Some(us);
        }
        let sample = match sample {
            Touch::Down(id, [x, y]) => Touch::Down(id, self.content(x, y)),
            Touch::Motion(id, [x, y]) => Touch::Motion(id, self.content(x, y)),
            other => other,
        };
        // Two thumbs type faster than one lifts: the next key does not wait
        // for the last one to be released.
        if let Touch::Down(_, p) = sample
            && matches!(self.router.contact, Some(Contact::Pad))
        {
            self.router.contact = None;
            let next = self.press_target(p);
            self.router.contact = Some(Contact::Pad);
            if let Target::Pad(key) = next {
                self.press_pad(key);
            }
        }
        // Only a first finger can choose a target. Locked touch goes straight
        // to the lock surface, with shell gesture recognition disabled.
        let target = match sample {
            Touch::Down(_, p) if !self.router.touching() && !self.lock.held() => {
                self.press_target(p)
            }
            _ => Target::Blocked,
        };
        let to = match target {
            _ if self.lock.held() => Recipient::Panel,
            Target::Layer { keyboard: true } => Recipient::Keyboard,
            Target::Layer { keyboard: false } => Recipient::Panel,
            Target::Client => Recipient::Client,
            _ => Recipient::Shell,
        };
        match self.router.route(sample, to, (us / 1000) as u32, now) {
            Dispatch::Down(p) => {
                self.router.pointer = p;
                self.begin_contact(target, p, now);
            }
            Dispatch::Motion(p) => {
                // A stale or blocked press has no recipient. Its motion
                // must never become a synthetic mouse hover on new content.
                if self.router.contact.is_some() {
                    self.router.pointer = p;
                    self.motion(p, now);
                }
            }
            Dispatch::Up(slot, down) => {
                self.finish_contact(now, Some((slot, down, (us / 1000) as u32)));
                self.router.client_events.push(ClientEvent::Leave);
            }
            Dispatch::BackMotion => self.requests.request(Reason::Shell),
            Dispatch::BackUp => {
                self.router.back.finish(now);
                self.requests.request(Reason::Shell);
            }
            Dispatch::Cancel => self.cancel(now),
            Dispatch::Consumed => {}
        }
    }

    pub(crate) fn forward_key(&mut self, code: Keycode, state: KeyState, time: u32) {
        // The menu is modal for the keyboard too. Releases still pair up.
        if self.overlays.power.is_some() && state == KeyState::Pressed {
            if code.raw() == 9 {
                self.escape(self.motion_time(Instant::now()));
            }
            return;
        }
        let target = self.keyboard_target();
        if matches!(
            target,
            KeyboardTarget::Application
                | KeyboardTarget::Editor
                | KeyboardTarget::Layer
                | KeyboardTarget::Lock
        ) || state == KeyState::Released
        {
            self.router.forward_key(code, state, time);
        } else if target == KeyboardTarget::Shell && code.raw() == 9 {
            self.escape(self.motion_time(Instant::now()));
        }
    }

    fn escape(&mut self, now: Instant) {
        if self.overlays.power.is_some() {
            self.close_power_menu();
        } else if self.cards.selected.is_some() {
            self.cards.selected = None;
        } else if self.shade.engaged() {
            self.shade.close(now);
        } else if self.keyboard_up {
            self.keyboard_request = Some(crate::osk::Request::Dismiss);
        } else if self.drawer.engaged() {
            self.drawer.close(now);
        } else if self.settings_active() {
            self.router.events.push(ShellEvent::SettingsBack);
        } else {
            return;
        }
        self.requests.request(Reason::Shell);
    }
}

#[cfg(test)]
mod sequences;
#[cfg(test)]
mod tests;
