use crate::focus::KeyboardTarget;
use crate::scheduler::Reason;
use crate::state::ShellState;
use smithay::backend::{
    input::{
        AbsolutePositionEvent, ButtonState, Event, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, Keycode, PointerButtonEvent, TouchEvent, TouchSlot,
    },
    winit::WinitEvent,
};

use smithay::reexports::winit::keyboard::{Key, NamedKey};
use smithay::utils::{Clock, Monotonic};
use std::time::{Duration, Instant};

// Both Smithay backends timestamp input on CLOCK_MONOTONIC. libinput can
// deliver a whole batch after rendering a frame. Preserve the finger's timing.
pub(crate) fn event_instant(time_us: u64) -> Instant {
    let now = Instant::now();
    let age = Clock::<Monotonic>::new()
        .now()
        .as_micros()
        .saturating_sub(time_us);
    now.checked_sub(Duration::from_micros(age)).unwrap_or(now)
}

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
    Volume(i32),
    VolumeTo(u32),
    Mute,
    Banner(i32, i32),
    Key(String),
    #[cfg(feature = "phone")]
    Edit(crate::editor::Edit),
}
pub enum ClientEvent {
    Scroll(i16),
    TouchDown(TouchSlot, [f64; 2], u32),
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
    Cover([f64; 2]),
    Audio(bool),
    Banner(i32, [f64; 2]),
    Light {
        preview: bool,
    },
    HomeEdge {
        start: [f64; 2],
        shade: bool,
    },
    Card {
        hit: Option<crate::recents::CardHit>,
        start: [f64; 2],
        modal: bool,
    },
    Settings,
    SettingsEdge([f64; 2]),
    SideBar([f64; 2]),
    Navigation {
        tap_at: Option<[f64; 2]>,
    },
    Client,
    Launcher {
        start: [f64; 2],
        down: Instant,
        top: f64,
        vertical: Option<bool>,
    },
    Shade {
        start: [f64; 2],
        open: bool,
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
mod playground;
pub use playground::Playground;

mod router;
use router::Dispatch;
pub use router::InputRouter;

impl ShellState {
    fn content(&self, x: f64, y: f64) -> [f64; 2] {
        let p = self.touch_transform.transform_point_in(
            smithay::utils::Point::<_, smithay::utils::Logical>::from((x, y)),
            &(1., 1.).into(),
        );
        let (x, y) = (p.x, p.y);
        let [l, t, w, h] = self.viewport;
        [(x - l) / w, (y - t) / h]
    }
    fn top_shade_edge(&self, p: [f64; 2]) -> bool {
        if self
            .shown()
            .as_ref()
            .and_then(|s| s.shell.as_ref())
            .map_or(self.immersive, |f| f.immersive)
        {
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
        if matches!(self.router.contact, Some(Contact::Card { .. })) && !self.router.moved {
            self.cancel(now);
        }
        self.cards = Default::default();
    }
    fn audio_hit(&self, p: [f64; 2]) -> bool {
        if let Some(scene) = self.shown()
            && let Some(f) = &scene.shell
        {
            return f.volume.is_some_and(|r| {
                let p = f.pixel(p);
                let scale = f.atlas.scale;
                let top = f64::from(r.loc.y);
                p.x >= f64::from(r.loc.x) - 10. * scale
                    && p.x < f64::from(r.loc.x + r.size.w) + 12. * scale
                    && (top - 6. * scale..top + 172. * scale).contains(&p.y)
            });
        }
        self.volume_until.is_some()
            && (0. ..=80.).contains(&((1. - p[0]) * self.light.width))
            && (-6. ..=172.).contains(&(p[1] * self.height_dp - self.volume_top()))
    }
    fn banner_hit(&self, p: [f64; 2]) -> bool {
        if let Some(scene) = self.shown()
            && let Some(f) = &scene.shell
        {
            return f.banner.is_some_and(|(_, r)| {
                let p = f.pixel(p);
                let scale = f.atlas.scale;
                (f64::from(r.loc.x)..f64::from(r.loc.x + r.size.w)).contains(&p.x)
                    && (f64::from(r.loc.y) - 8. * scale..f64::from(r.loc.y + r.size.h) + 4. * scale)
                        .contains(&p.y)
            });
        }
        self.banner != 0
            && (0. ..110.).contains(&(p[1] * self.height_dp))
            && ((p[0] - 0.5) * self.light.width).abs() <= self.banner_width() / 2.
    }
    pub fn banner_width(&self) -> f64 {
        (self.light.width - 24.).clamp(1., 396.)
    }
    fn audio_drag(&mut self, p: [f64; 2]) {
        let percent = ((1. - (p[1] * self.height_dp - self.volume_top() - 9.) / 113.) * 100.)
            .clamp(0., 100.)
            .round() as u32;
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
        self.volume_until = Some(Instant::now() + Duration::from_secs(3));
        self.requests.request(Reason::Shell);
    }
    pub fn audio_held(&self) -> bool {
        matches!(self.router.contact, Some(Contact::Audio(_)))
    }
    fn over_app(&self, p: [f64; 2]) -> bool {
        if self.covered || self.dark || self.audio_hit(p) || self.banner_hit(p) {
            return false;
        }
        if self.shade.engaged() {
            return false;
        }
        if self.frames.is_some() {
            let Some(scene) = self.shown() else {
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
        let hit = if self.immersive {
            [left + p[0] * width, top + p[1] * height]
        } else {
            p
        };
        self.wm.lift.active_index().is_some()
            && !self.settings_active()
            && !self.drawer.engaged()
            && hit.iter().all(|v| (0. ..=1.).contains(v))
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
    fn hit_light(&self, p: [f64; 2]) -> bool {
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
            && (66. ..self.height_dp - 28.).contains(&y)
            && self
                .light
                .settings_y
                .is_some_and(|top| (top..top + 60.).contains(&y))
    }
    fn down(&mut self, p: [f64; 2], now: Instant) {
        if self.router.contact.is_some() {
            return;
        }
        if self.dark {
            return;
        }
        let shown = self.shown();
        let frame = shown.as_ref().and_then(|s| s.shell.as_ref());
        if self.frames.is_some() && frame.is_none() {
            return;
        }
        if frame.is_some_and(|f| f.cover.is_some() && !self.covered) {
            return;
        }
        if self.audio_hit(p) {
            if self.volume_until.is_none() {
                return;
            }
            let mute = p[1] * self.height_dp - self.volume_top() >= 124.;
            self.router.contact = Some(Contact::Audio(mute));
            self.show_volume();
            if !mute {
                self.audio_drag(p);
            }
            return;
        }
        if self.volume_until.take().is_some() {
            self.requests.request(Reason::Shell);
        }
        if self.covered {
            self.router.contact = Some(Contact::Cover(p));
            return;
        }
        if self.banner_hit(p) {
            let id = frame
                .and_then(|f| f.banner)
                .map_or(self.banner, |(id, _)| id);
            if id == self.banner {
                self.router.contact = Some(Contact::Banner(id, p));
            }
            return;
        }
        if self.opening.take().is_some_and(|o| o.waiting()) {
            self.requests.request(Reason::Shell);
            return;
        }
        self.router.moved = false;
        let side_bar = self.side_status && !frame.map_or(self.immersive, |f| f.immersive);
        let shade_pos = frame.map_or(self.shade.position, |f| f.shade_position);
        let drawer_pos = frame.map_or(self.drawer.position, |f| f.drawer_position);
        let overlay = frame.map_or(&self.cards, |f| &f.cards);
        let overview = frame.map_or(self.wm.lift.in_overview(), |f| {
            f.view == crate::wm::View::Overview
        });
        let home = frame.map_or(self.wm.lift.home_visible(), |f| {
            f.view == crate::wm::View::Home
        });
        let travel = 1. - self.wm.lift.sheet_fraction();
        let top = frame.map_or(travel * (1. - drawer_pos), |f| f.drawer_top());
        if frame.is_some_and(|f| {
            f.opening.is_some() || f.view != self.wm.view() || f.immersive != self.immersive
        }) {
            return;
        }
        if (shade_pos == 0. && self.shade.engaged()) || (drawer_pos == 0. && self.drawer.engaged())
        {
            return;
        }
        let hit = overlay.hit(p);
        let modal = overlay.selected.is_some();
        self.router.contact = Some(if side_bar && !(0. ..=1.).contains(&p[0]) {
            Contact::SideBar(p)
        } else if p[1] >= self.handle_top && (drawer_pos > 0. || shade_pos > 0.) {
            // Reserve the entire bottom strip before the sheet can claim it.
            let shade = shade_pos > 0.;
            self.router.client_events.push(ClientEvent::Leave);
            if shade {
                self.shade.position = shade_pos;
                self.shade.begin(p[1], now);
            } else {
                self.drawer.position = drawer_pos;
                self.drawer.begin(p[1], now);
            }
            Contact::HomeEdge { start: p, shade }
        } else if self.hit_light(p)
            && frame.is_none_or(|f| {
                f.settings_light == self.light.settings_y
                    && (f.shade_position >= 0.99) == (self.shade.position >= 0.99)
            })
        {
            self.light.slide(p[0]);
            self.requests.request(Reason::Shell);
            Contact::Light {
                preview: self.shade.position >= 0.99,
            }
        } else if self.top_shade_edge(p) || shade_pos > 0. {
            let open = shade_pos >= 0.99;
            self.shade.position = shade_pos;
            self.router.client_events.push(ClientEvent::Leave);
            self.shade.begin(p[1], now);
            Contact::Shade { start: p, open }
        } else if overview && p[1] < self.handle_top && (modal || hit.is_some()) {
            if !modal {
                let Some(index) = hit.and_then(|h| self.wm.index(h.task())) else {
                    return;
                };
                self.wm.lift.down(p[0], p[1], self.height_dp, now);
                self.wm.lift.bind_displayed_card(Some(index));
            }
            Contact::Card {
                start: p,
                modal,
                hit,
            }
        } else if drawer_pos > 0.
            || (home && p[1] < self.handle_top)
            || (overview
                && p[1] < self.handle_top
                && (p[1] >= top || self.wm.lift.below_cards(p[1])))
        {
            self.drawer.position = drawer_pos;
            self.drawer.begin(-p[1] / travel, now);
            Contact::Launcher {
                start: p,
                down: now,
                top,
                vertical: None,
            }
        } else if self.settings_active() && p[1] < self.handle_top && !self.over_app(p) {
            if !(0.045..=0.955).contains(&p[0]) {
                Contact::SettingsEdge(p)
            } else {
                self.router
                    .events
                    .push(ShellEvent::SettingsTouch(p, TouchPhase::Started, now));
                Contact::Settings
            }
        } else if self.over_app(p) && p[1] < self.handle_top {
            self.router.client_events.extend([
                ClientEvent::Motion(p),
                ClientEvent::Button(ButtonState::Pressed),
            ]);
            Contact::Client
        } else {
            // Keep bottom-edge drags for navigation, including those starting
            // beside the handle. A stationary tap there belongs to the client.
            let tap_at = (self.over_app(p) && !self.on_handle(p)).then_some(p);
            self.router.client_events.push(ClientEvent::Leave);
            let card = frame.and_then(|f| f.card_at(p));
            let index = card.and_then(|id| self.wm.index(id));
            if card.is_some() && index.is_none() {
                return;
            }
            self.wm.lift.down(p[0], p[1], self.height_dp, now);
            if frame.is_some() && overview {
                self.wm.lift.bind_displayed_card(index);
            }
            Contact::Navigation { tap_at }
        });
    }
    fn motion(&mut self, p: [f64; 2], now: Instant) {
        let start = match self.router.contact {
            Some(Contact::Cover(start)) => {
                self.pull = ((start[1] - p[1]) * self.height_dp).clamp(0., 150.);
                self.requests.request(Reason::Shell);
                return;
            }
            Some(Contact::Audio(mute)) => {
                if !mute {
                    self.audio_drag(p);
                }
                return;
            }
            Some(Contact::Banner(..)) => return,
            Some(Contact::Light { .. }) => {
                self.light.slide(p[0]);
                self.requests.request(Reason::Shell);
                return;
            }
            Some(Contact::HomeEdge { start, shade }) => {
                let sheet = if shade {
                    &mut self.shade
                } else {
                    &mut self.drawer
                };
                // Match the finger while lifting. Reversal returns to the original detent.
                sheet.motion(p[1].min(start[1]));
                start
            }
            Some(Contact::Card { start, modal, .. }) => {
                self.router.moved |= (p[0] - start[0]).abs().max((p[1] - start[1]).abs()) > 0.012;
                if !modal {
                    self.wm.lift.motion(p[0], p[1], now);
                }
                self.requests.request(Reason::Shell);
                return;
            }
            Some(Contact::Settings) => {
                self.router
                    .events
                    .push(ShellEvent::SettingsTouch(p, TouchPhase::Moved, now));
                self.requests.request(Reason::Shell);
                return;
            }
            Some(Contact::SettingsEdge(start)) => start,
            Some(Contact::SideBar(start)) => start,
            Some(Contact::Shade { start, .. }) => {
                self.shade.motion(p[1]);
                start
            }
            Some(Contact::Launcher {
                start,
                ref mut vertical,
                ..
            }) => {
                let dx = (p[0] - start[0]).abs();
                let dy = (p[1] - start[1]).abs();
                if vertical.is_none() && dx.max(dy) > 0.012 {
                    *vertical = Some(dy > dx);
                }
                if *vertical == Some(true) {
                    self.drawer
                        .motion(-p[1] / (1. - self.wm.lift.sheet_fraction()));
                }
                start
            }
            Some(Contact::Client) => {
                self.router.client_events.push(ClientEvent::Motion(p));
                return;
            }
            Some(Contact::Navigation { tap_at }) => {
                if let Some(start) = tap_at {
                    self.router.moved |=
                        (p[0] - start[0]).abs().max((p[1] - start[1]).abs()) > 0.012;
                }
                self.wm.lift.motion(p[0], p[1], now);
                self.requests.request(Reason::Shell);
                return;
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
        self.router.moved |= (start[0] - p[0]).abs() > 0.025 || (start[1] - p[1]).abs() > 0.016;
    }
    fn up(&mut self, now: Instant) {
        self.finish_contact(now, None);
    }
    fn finish_contact(&mut self, now: Instant, touch: Option<(TouchSlot, u32, u32)>) {
        let shell = !matches!(self.router.contact, None | Some(Contact::Client));
        let p = self.router.pointer;
        match self.router.contact.take() {
            Some(Contact::Cover(start)) => {
                let up = (start[1] - p[1]) * self.height_dp;
                if !self.dark && up >= 68. && up > ((p[0] - start[0]) * self.light.width).abs() {
                    self.covered = false;
                }
                self.pull = 0.;
            }
            Some(Contact::Audio(mute)) => {
                if mute && self.audio_hit(p) {
                    self.router.events.push(ShellEvent::Mute);
                }
                self.show_volume();
            }
            Some(Contact::Banner(id, start)) if id == self.banner => {
                let dx = ((p[0] - start[0]) * self.light.width).abs();
                let close = (start[0] - 0.5) * self.light.width > self.banner_width() / 2. - 44.
                    && start[1] * self.height_dp < 55.;
                let action = if close || dx > 54. {
                    -1
                } else if (p[1] - start[1]) * self.height_dp > 35. {
                    -2
                } else if (start[1] - p[1]) * self.height_dp > 20. {
                    -3
                } else {
                    0
                };
                self.router.events.push(ShellEvent::Banner(id, action));
            }
            Some(Contact::Banner(..)) => {}
            Some(Contact::Light { .. }) => self.light.slide(p[0]),
            Some(Contact::HomeEdge { start, shade }) => {
                let travel = start[1] - p[1];
                if travel * self.height_dp >= 32. && travel > (p[0] - start[0]).abs() {
                    self.shade.close(now);
                    self.drawer.close(now);
                    self.cards.selected = None;
                    self.wm.lift.go_home(now);
                } else if shade && !self.router.moved && self.on_handle(p) {
                    self.shade.close(now);
                } else if shade {
                    self.shade.cancel(now);
                } else {
                    self.drawer.cancel(now);
                }
            }
            Some(Contact::Card { hit, modal, .. }) => {
                if self.router.moved && !modal {
                    self.wm.lift.up(now);
                } else {
                    self.wm.lift.cancel(now);
                    if !self.router.moved
                        && let Some(point) = hit.and_then(|h| h.resolve(&self.cards))
                    {
                        self.router
                            .events
                            .push(ShellEvent::Tap(point, Layer::Recents, false));
                    } else {
                        self.cards.selected = None;
                    }
                }
            }
            Some(Contact::Settings) => {
                self.router
                    .events
                    .push(ShellEvent::SettingsTouch(p, TouchPhase::Ended, now))
            }
            Some(Contact::SettingsEdge(start)) => {
                let inward = (p[0] - start[0]) * if start[0] < 0.5 { 1. } else { -1. };
                if inward > 0.15 && (p[1] - start[1]).abs() < 0.1 {
                    self.router.events.push(ShellEvent::SettingsBack);
                } else if !self.router.moved {
                    self.router.events.push(ShellEvent::SettingsTouch(
                        start,
                        TouchPhase::Started,
                        now,
                    ));
                    self.router
                        .events
                        .push(ShellEvent::SettingsTouch(p, TouchPhase::Ended, now));
                }
            }
            Some(Contact::SideBar(start)) => {
                let inward = (p[0] - start[0]) * if start[0] < 0. { 1. } else { -1. };
                if !self.router.moved {
                    if self.shade.position > 0. {
                        self.shade.close(now);
                    } else {
                        self.shade.open(now);
                    }
                } else if inward > 0.15 && self.settings_active() && !self.shade.engaged() {
                    self.router.events.push(ShellEvent::SettingsBack);
                } else if inward > 0.15
                    && (p[1] - start[1]).abs() < 0.10
                    && self.wm.lift.active_index().is_some()
                    && !self.shade.engaged()
                    && !self.drawer.engaged()
                {
                    self.router.client_events.push(ClientEvent::Back(
                        (self.router.touch_time_us.unwrap_or(0) / 1000) as u32,
                    ));
                }
            }
            Some(Contact::Shade { open, .. }) => {
                self.shade.end(p[1], now);
                if open && !self.router.moved && p[1] >= 0. {
                    self.router
                        .events
                        .push(ShellEvent::Tap(p, Layer::Shade, false));
                }
            }
            Some(Contact::Launcher {
                start,
                down,
                top,
                vertical,
            }) => {
                let travel = 1. - self.wm.lift.sheet_fraction();
                if vertical == Some(true) {
                    self.drawer.end(-p[1] / travel, now);
                } else {
                    self.drawer.cancel(now);
                    if !self.router.moved {
                        let held = now.duration_since(down) >= Duration::from_millis(450);
                        if self.wm.lift.in_overview() && top > 0. && p[1] >= 1. - self.wm.lift.rise
                        {
                            // Gauges are informational, swipes still open the catalog.
                        } else if p[1] >= top {
                            self.router.events.push(ShellEvent::Tap(
                                [p[0], p[1] - top],
                                Layer::Drawer,
                                held,
                            ));
                        } else if self.wm.lift.in_overview() {
                            self.wm.lift.go_home(now);
                        } else if self.wm.lift.home_visible()
                            && (self.pins_top..self.pins_top + self.pins_height).contains(&p[1])
                        {
                            self.router.events.push(ShellEvent::Tap(
                                [p[0], p[1] - self.pins_top],
                                Layer::Shortcuts,
                                held,
                            ));
                        }
                    } else if top < 0.01 && (p[0] - start[0]).abs() > 0.12 {
                        self.router
                            .events
                            .push(ShellEvent::Page(if p[0] < start[0] { 1 } else { -1 }));
                    }
                }
            }
            Some(Contact::Navigation { tap_at }) => {
                self.wm.lift.up(now);
                if let Some(start) = tap_at
                    && !self.router.moved
                {
                    // A tentative edge contact that ended as a tap retains its
                    // original device type, coordinates, slot and timestamps.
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
            }
            Some(Contact::Client) => self
                .router
                .client_events
                .push(ClientEvent::Button(ButtonState::Released)),
            None => {}
        }
        if shell {
            self.requests.request(Reason::Shell);
        }
    }
    pub fn cancel(&mut self, now: Instant) {
        self.reset_pointer();
        let shell = !matches!(self.router.contact, None | Some(Contact::Client));
        self.pull = 0.;
        self.router.client_events.push(ClientEvent::Leave);
        match self.router.contact.take() {
            Some(Contact::Settings) => self.router.events.push(ShellEvent::SettingsTouch(
                self.router.pointer,
                TouchPhase::Cancelled,
                now,
            )),
            Some(Contact::Client) => self
                .router
                .client_events
                .push(ClientEvent::Button(ButtonState::Released)),
            Some(Contact::HomeEdge { shade: true, .. } | Contact::Shade { .. }) => {
                self.shade.cancel(now)
            }
            Some(Contact::HomeEdge { shade: false, .. } | Contact::Launcher { .. }) => {
                self.drawer.cancel(now)
            }
            Some(Contact::Navigation { .. } | Contact::Card { .. }) => self.wm.lift.cancel(now),
            _ => {}
        }
        self.router.cancel_touch();
        if shell {
            self.requests.request(Reason::Shell);
        }
    }
    fn touch_input<B: InputBackend>(&mut self, event: InputEvent<B>) {
        let (sample, us) = match event {
            InputEvent::TouchDown { event } => (
                Touch::Down(
                    event.slot(),
                    [event.x_transformed(1), event.y_transformed(1)],
                ),
                event.time(),
            ),
            InputEvent::TouchMotion { event } => (
                Touch::Motion(
                    event.slot(),
                    [event.x_transformed(1), event.y_transformed(1)],
                ),
                event.time(),
            ),
            InputEvent::TouchUp { event } => (Touch::Up(event.slot()), event.time()),
            InputEvent::TouchCancel { event } => (Touch::Cancel, event.time()),
            InputEvent::TouchFrame { .. } => (Touch::Frame, 0),
            _ => return,
        };
        let now = if matches!(sample, Touch::Frame) {
            Instant::now()
        } else {
            event_instant(us)
        };
        self.touch(sample, us, self.motion_time(now));
    }
    pub fn touch(&mut self, sample: Touch, us: u64, now: Instant) {
        if self.dark {
            return;
        }
        if matches!(sample, Touch::Down(..) | Touch::Motion(..) | Touch::Up(_)) {
            self.router.touch_time_us = Some(us);
        }
        let sample = match sample {
            Touch::Down(id, [x, y]) => Touch::Down(id, self.content(x, y)),
            Touch::Motion(id, [x, y]) => Touch::Motion(id, self.content(x, y)),
            other => other,
        };
        let client = match sample {
            Touch::Down(_, p) => {
                self.locked
                    || (!self.top_shade_edge(p) && self.over_app(p) && p[1] < self.handle_top)
            }
            _ => false,
        };
        match self
            .router
            .route(sample, client, self.locked, (us / 1000) as u32)
        {
            Dispatch::Down(p) => {
                self.router.pointer = p;
                self.down(p, now);
            }
            Dispatch::Motion(p) => {
                self.router.pointer = p;
                self.motion(p, now);
            }
            Dispatch::Up(slot, down) => {
                self.finish_contact(now, Some((slot, down, (us / 1000) as u32)));
                self.router.client_events.push(ClientEvent::Leave);
            }
            Dispatch::Cancel => self.cancel(now),
            Dispatch::Consumed => {}
        }
    }

    #[cfg(feature = "phone")]
    pub fn hardware(
        &mut self,
        event: InputEvent<smithay::backend::libinput::LibinputInputBackend>,
    ) {
        self.router.activity = true;
        if let InputEvent::Keyboard { event } = event {
            let code = event.key_code().raw();
            if (122..=124).contains(&code) {
                if code == 124 {
                    if event.state() == KeyState::Pressed {
                        self.router.volume_key = None;
                        self.router.power_toggle = !self.router.power_toggle;
                    }
                } else {
                    let step = if code == 122 { -1 } else { 1 };
                    if event.state() == KeyState::Pressed {
                        let now = Instant::now();
                        self.router.events.push(ShellEvent::Volume(step));
                        // Stop even if a device disappears without a release.
                        self.router.volume_key = Some((
                            step,
                            now + Duration::from_millis(400),
                            now + Duration::from_secs(3),
                        ));
                    } else if self.router.volume_key.is_some_and(|(s, _, _)| s == step) {
                        self.router.volume_key = None;
                    }
                }
                return;
            }
            self.forward_key(event.key_code(), event.state(), event.time_msec());
        } else {
            self.touch_input(event);
        }
    }
    pub(crate) fn forward_key(&mut self, code: Keycode, state: KeyState, time: u32) {
        let target = self.keyboard_target();
        if matches!(
            target,
            KeyboardTarget::Application | KeyboardTarget::Editor | KeyboardTarget::Lock
        ) || state == KeyState::Released
        {
            self.router.forward_key(code, state, time);
        } else if target == KeyboardTarget::Shell && code.raw() == 9 {
            self.escape(self.motion_time(Instant::now()));
        }
    }

    fn escape(&mut self, now: Instant) {
        if self.cards.selected.is_some() {
            self.cards.selected = None;
        } else if self.shade.engaged() {
            self.shade.close(now);
        } else if self.drawer.engaged() {
            self.drawer.close(now);
        } else if self.settings_active() {
            self.router.events.push(ShellEvent::SettingsBack);
        } else {
            return;
        }
        self.requests.request(Reason::Shell);
    }
    pub fn handle(&mut self, event: WinitEvent) {
        let wall = Instant::now();
        let now = self.motion_time(wall);
        self.router.activity |= matches!(event, WinitEvent::Input(_));
        match event {
            WinitEvent::CloseRequested => self.close = true,
            WinitEvent::Focus(false) => self.cancel(now),
            WinitEvent::Resized { .. } => {
                self.cancel(now);
                self.requests.request(Reason::Output);
            }
            WinitEvent::Redraw => self.requests.request(Reason::Output),
            WinitEvent::Input(
                event @ (InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TouchUp { .. }
                | InputEvent::TouchCancel { .. }
                | InputEvent::TouchFrame { .. }),
            ) => self.touch_input(event),
            WinitEvent::Input(InputEvent::Keyboard { event })
                if self.playground.is_some()
                    && matches!(
                        event.logical_key,
                        Key::Named(
                            NamedKey::F1
                                | NamedKey::F2
                                | NamedKey::F3
                                | NamedKey::F4
                                | NamedKey::F5
                                | NamedKey::F6
                                | NamedKey::F7
                                | NamedKey::F8
                        )
                    ) =>
            {
                if event.state() == KeyState::Pressed
                    && let Key::Named(key) = event.logical_key
                {
                    self.playground_key(key, wall);
                }
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if self.playground.is_some() =>
            {
                self.playground_pointer(
                    Some([event.x_transformed(1), event.y_transformed(1)]),
                    event.time(),
                    None,
                );
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if self.playground.is_some() && event.button_code() == 0x110 =>
            {
                self.playground_pointer(
                    None,
                    event.time(),
                    Some(event.state() == ButtonState::Pressed),
                );
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if !self.router.touching() =>
            {
                self.router.pointer = self.content(event.x_transformed(1), event.y_transformed(1));
                self.motion(self.router.pointer, event_instant(event.time()));
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if !self.router.touching() && event.button_code() == 0x110 =>
            {
                if event.state() == ButtonState::Pressed {
                    self.down(self.router.pointer, event_instant(event.time()))
                } else {
                    self.up(event_instant(event.time()))
                }
            }
            WinitEvent::Input(InputEvent::Keyboard { event })
                if matches!(
                    event.logical_key,
                    Key::Named(NamedKey::AudioVolumeDown | NamedKey::AudioVolumeUp)
                ) =>
            {
                if event.state() == KeyState::Pressed {
                    let step = if event.logical_key == Key::Named(NamedKey::AudioVolumeUp) {
                        1
                    } else {
                        -1
                    };
                    self.router.events.push(ShellEvent::Volume(step));
                }
            }
            WinitEvent::Input(InputEvent::Keyboard { event }) => {
                if event.state() == KeyState::Released
                    || self.keyboard_target() != KeyboardTarget::Shell
                {
                    self.forward_key(event.key_code(), event.state(), event.time_msec());
                } else if event.logical_key == Key::Named(NamedKey::Escape) {
                    self.escape(now);
                } else if !self.shade.engaged()
                    && (self.drawer.position >= 0.99 || self.settings_active())
                {
                    let special = match event.logical_key {
                        Key::Named(NamedKey::Backspace) => Some(slint::platform::Key::Backspace),
                        Key::Named(NamedKey::Delete) => Some(slint::platform::Key::Delete),
                        Key::Named(NamedKey::ArrowLeft) => Some(slint::platform::Key::LeftArrow),
                        Key::Named(NamedKey::ArrowRight) => Some(slint::platform::Key::RightArrow),
                        _ => None,
                    };
                    let text = special.map(|k| char::from(k).to_string()).or_else(|| {
                        event
                            .text
                            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    });
                    if let Some(text) = text {
                        self.router.events.push(ShellEvent::Key(text));
                        self.requests.request(Reason::Shell);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sheet::Sheet;

    #[test]
    fn fullscreen_search_receives_taps_below_the_shade_gesture() {
        use crate::panel::{Panel, Rotation};
        let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        input.height_dp = f64::from(panel.app.size.h) / panel.pixels_per_logical;
        input.viewport = [
            0.,
            f64::from(panel.app.loc.y) / 3120.,
            1.,
            f64::from(panel.app.size.h) / 3120.,
        ];
        let search = input.content(1048. / 1440., 73. / 3120.);
        assert!(search[1] < 0.);
        assert!(input.top_shade_edge(search) && !input.over_app(search));
        input.immersive = true;
        assert!(input.over_app(search) && !input.top_shade_edge(search));
        assert!(input.top_shade_edge(input.content(0.5, 12. / 3120.)));
        input.down(search, Instant::now());
        assert!(matches!(input.router.contact, Some(Contact::Client)));
        assert_eq!(input.shade.position, 0.);
    }

    #[test]
    fn hidden_side_status_strip_is_part_of_the_fullscreen_client() {
        for left in [true, false] {
            let mut input = ShellState::new(false);
            input.wm.lift.reconcile(1, 0.);
            input.side_status = true;
            input.height_dp = 411.;
            input.viewport = [if left { 0.05 } else { 0. }, 0., 0.95, 1.];
            let p = input.content(if left { 0.02 } else { 0.98 }, 0.5);
            assert!(!input.over_app(p));
            input.immersive = true;
            assert!(input.over_app(p));
            input.down(p, Instant::now());
            assert!(matches!(input.router.contact, Some(Contact::Client)));
        }
    }

    #[test]
    fn home_routes_the_bottom_edge_to_overview_and_the_workspace_to_all_apps() {
        let t = Instant::now();
        let mut input = ShellState::new(false);
        input.height_dp = 850.;
        input.handle_top = 0.96;
        input.handle_x = [0.35, 0.65];
        input.down([0.19, 0.98], t);
        input.motion([0.20, 0.55], t + Duration::from_millis(320));
        input.up(t + Duration::from_millis(330));
        input.wm.lift.animate(t + Duration::from_secs(1));
        assert!(input.wm.lift.is_empty() && input.wm.lift.in_overview());
        assert_eq!(input.wm.lift.progress, 1.);
        assert_eq!(input.drawer.position, 0.);

        input.down([0.5, 0.4], t + Duration::from_secs(1));
        input.up(t + Duration::from_millis(1050));
        input.wm.lift.animate(t + Duration::from_secs(2));
        assert!(input.wm.lift.home_visible());
        input.down([0.5, 0.78], t + Duration::from_secs(2));
        input.router.pointer = [0.5, 0.24];
        input.motion(input.router.pointer, t + Duration::from_millis(2300));
        input.up(t + Duration::from_millis(2310));
        input.drawer.tick(t + Duration::from_secs(3));
        assert_eq!(input.drawer.position, 1.);
    }

    #[test]
    fn bottom_strip_returns_from_sheets_to_home_even_over_overview() {
        for height in [380., 850.] {
            for shade in [true, false] {
                for (dx, dy, cancel, home) in [
                    (0., 0., false, false),
                    (0., 20., false, false),
                    (0., 90., true, false),
                    (0.25, 50., false, false),
                    (0., 90., false, true),
                ] {
                    let mut input = ShellState::new(false);
                    input.height_dp = height;
                    input.handle_top = 1. - 34. / height;
                    input.handle_x = [0.30, 0.70];
                    input.wm.lift.reconcile(2, 0.);
                    let t = Instant::now();
                    input.wm.lift.center_card(0, t);
                    input.drawer.open(t);
                    if shade {
                        input.shade.open(t);
                    }
                    let t = t + Duration::from_secs(1);
                    input.wm.lift.animate(t);
                    input.drawer.tick(t);
                    input.shade.tick(t);
                    input.down([0.1, 0.98], t);
                    input.router.pointer = [0.1 + dx, 0.98 - dy / height];
                    input.motion(input.router.pointer, t);
                    if cancel {
                        input.cancel(t);
                    } else {
                        input.up(t);
                    }
                    let t = t + Duration::from_secs(1);
                    input.wm.lift.animate(t);
                    input.drawer.tick(t);
                    input.shade.tick(t);
                    assert_eq!(input.wm.lift.home_visible(), home);
                    assert_eq!(input.drawer.position, if home { 0. } else { 1. });
                    assert_eq!(input.shade.position, if shade && !home { 1. } else { 0. });
                    assert!(input.router.events.is_empty());
                }
            }
        }
    }

    #[test]
    fn tapping_the_handle_dismisses_only_the_shade() {
        let t = Instant::now();
        let mut input = ShellState::new(false);
        input.height_dp = 850.;
        input.handle_top = 0.96;
        input.handle_x = [0.3, 0.7];
        input.wm.lift.reconcile(1, 0.);
        input.shade.open(t);
        let t = t + Duration::from_secs(1);
        input.shade.tick(t);
        input.router.pointer = [0.5, 0.98];
        input.down(input.router.pointer, t);
        input.up(t);
        input.shade.tick(t + Duration::from_secs(1));
        assert_eq!(input.shade.position, 0.);
        assert_eq!(input.wm.lift.active_index(), Some(0));
    }

    #[test]
    fn overview_routes_by_start_point_even_when_the_drag_crosses_the_shelf() {
        for count in [0, 2] {
            for height in [380., 850.] {
                for (offset, travel, home, drawer) in [
                    (10., 110., true, 0.),
                    (32., 20., false, 0.),
                    (40., 260., false, 1.),
                    (height * 0.215, 260., false, 1.),
                ] {
                    let mut input = ShellState::new(false);
                    input.height_dp = height;
                    input.handle_top = 1. - 34. / height;
                    input.wm.lift.reconcile(count, 0.);
                    let now = Instant::now();
                    input.down([0.5, 0.99], now);
                    input.motion([0.5, 0.7], now + Duration::from_millis(300));
                    input.up(now + Duration::from_millis(350));
                    let t = now + Duration::from_secs(1);
                    input.wm.lift.animate(t);
                    assert!(input.wm.lift.in_overview());
                    input.down([0.2, 1. - offset / height], t);
                    input.router.pointer = [0.2, 1. - (offset + travel) / height];
                    input.motion(input.router.pointer, t + Duration::from_millis(200));
                    if home {
                        assert!(input.wm.lift.progress > 1.);
                    }
                    input.up(t + Duration::from_millis(210));
                    input.wm.lift.animate(t + Duration::from_secs(1));
                    input.drawer.tick(t + Duration::from_secs(1));
                    assert_eq!(input.wm.lift.home_visible(), home);
                    assert_eq!(input.drawer.position, drawer);
                    assert!(input.wm.lift.close_request.is_none());
                }
            }
        }
    }

    #[test]
    fn side_bar_tap_opens_shade_and_an_inward_swipe_sends_back() {
        let now = Instant::now();
        for (start, end) in [(-0.02, 0.3), (1.02, 0.7)] {
            let mut input = ShellState::new(false);
            input.side_status = true;
            input.height_dp = 411.;
            input.wm.lift.reconcile(1, 0.);
            input.router.pointer = [start, 0.5];
            input.down(input.router.pointer, now);
            input.up(now);
            input.shade.tick(now + Duration::from_secs(1));
            assert_eq!(input.shade.position, 1.);
            input.shade = Sheet::default();
            input.down(input.router.pointer, now);
            input.router.pointer = [end, 0.51];
            input.motion(input.router.pointer, now);
            input.up(now);
            assert!(matches!(
                input.router.client_events.as_slice(),
                [ClientEvent::Back(_)]
            ));
        }
    }
    #[test]
    fn a_tap_beside_the_handle_reaches_the_app_but_a_bottom_swipe_does_not() {
        let now = Instant::now();
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        input.handle_top = 0.96;
        input.handle_x = [0.35, 0.65];
        input.router.pointer = [0.91, 0.98];
        input.down(input.router.pointer, now);
        input.up(now);
        assert!(matches!(
            input.router.client_events.as_slice(),
            [
                ClientEvent::Leave,
                ClientEvent::Motion([0.91, 0.98]),
                ClientEvent::Button(ButtonState::Pressed),
                ClientEvent::Button(ButtonState::Released)
            ]
        ));

        input.router.client_events.clear();
        input.down(input.router.pointer, now);
        input.router.pointer = [0.90, 0.68];
        input.motion(input.router.pointer, now);
        input.up(now);
        assert!(matches!(
            input.router.client_events.as_slice(),
            [ClientEvent::Leave]
        ));
    }

    #[test]
    fn pressing_in_content_immediately_delivers_motion_and_button_and_cancel_releases_it() {
        let now = Instant::now();
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        input.router.pointer = [0.9, 0.8];
        input.down(input.router.pointer, now);
        input.motion([0.8, 0.7], now);
        input.cancel(now);
        assert!(matches!(
            input.router.client_events.as_slice(),
            [
                ClientEvent::Motion([0.9, 0.8]),
                ClientEvent::Button(ButtonState::Pressed),
                ClientEvent::Motion([0.8, 0.7]),
                ClientEvent::Leave,
                ClientEvent::Button(ButtonState::Released)
            ]
        ));
    }
}

#[test]
fn wake_screen_policy_applies_at_start_and_after_power_cycles() {
    for enabled in [false, true] {
        let mut input = ShellState::new(enabled);
        assert_eq!(input.covered, enabled);
        for next in [enabled, !enabled] {
            input.covered = false; // Swipe completed.
            input.wake_screen = next;
            assert!(!input.covered);
            input.toggle_screen_power(false);
            assert!(input.dark && input.covered);
            input.toggle_screen_power(false);
            assert!(!input.dark);
            assert_eq!(input.covered, next);
        }
    }
}

#[test]
fn power_cannot_unlock_an_external_locker() {
    let mut input = ShellState::new(false);
    input.locked = true;
    input.toggle_screen_power(true);
    input.toggle_screen_power(true);
    assert!(input.locked && !input.covered && !input.dark);
}

#[test]
fn cover_consumes_taps_and_rejects_short_or_sideways_swipes() {
    let mut input = ShellState::new(false);
    input.height_dp = 800.;
    input.light.width = 400.;
    input.covered = true;
    let now = Instant::now();
    for end in [[0.5, 0.9], [0.5, 0.83], [1., 0.72]] {
        input.down([0.5, 0.9], now);
        input.router.pointer = end;
        input.up(now);
        assert!(
            input.covered
                && input.router.client_events.is_empty()
                && input.router.events.is_empty()
        );
    }
    input.down([0.5, 0.9], now);
    input.router.pointer = [0.5, 0.55];
    input.up(now);
    assert!(!input.covered);
}

#[cfg(test)]
mod sequences;
