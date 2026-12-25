//! Runtime state shared by calloop sources. Navigation and input ownership
//! are siblings. The router never owns a window or a shell surface.
use crate::{
    input::{InputRouter, Light, Playground},
    scheduler::{Reason, Requests},
    sheet::Sheet,
    wm::WindowManager,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::time::{Duration, Instant};

/// Physical blanking and the wake cover, which takes a swipe and, if there is
/// one, the PIN. The independent Wayland lock has a single writer in server::lock and always takes priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Workspace,
    Cover,
    Blank { require_swipe: bool },
}

/// Why the panel goes on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// Also for sleep, and for a display that comes back because it failed.
    Key,
    Timeout,
    Notice,
    GlanceOver,
}

/// How long a notification lights the cover.
const GLANCE: Duration = Duration::from_secs(6);
/// Where the shell has text fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldPage {
    Drawer,
    Settings,
}

pub struct ShellState {
    pub updates: crate::monitor::Updates,
    pub frames: Option<crate::presentation::DisplayedScene>,
    pub router: InputRouter,
    pub playground: Option<Playground>,
    pub cards: crate::recents::Overlay,
    pub light: Light,
    pub opening: Option<crate::launcher::Opening>,
    pub apps: crate::lifecycle::Applications,
    pub wm: WindowManager<WlSurface>,
    pub shade: Sheet,
    pub drawer: Sheet,
    pub pins_top: f64,
    pub pins_height: f64,
    pub handle_x: [f64; 2],
    pub viewport: [f64; 4],
    pub touch_transform: smithay::utils::Transform,
    pub height_dp: f64,
    pub handle_top: f64,
    pub side_status: bool,
    #[cfg(test)]
    pub simulated_fullscreen: bool,
    pub requests: Requests,
    #[cfg(feature = "phone")]
    pub presented: Option<crate::phone::Flip>,
    pub layer_focus: Option<WlSurface>,
    /// The on-screen keyboard is up. A wish to change that goes to the server.
    pub keyboard_up: bool,
    /// It is not, but there is a field to type into.
    pub keyboard_offered: bool,
    /// It has more than one layout.
    pub keyboard_layouts: bool,
    /// Attached ones, with letters.
    pub hardware_keyboards: usize,
    pub keyboard_request: Option<crate::osk::Request>,
    pub editing: bool,
    pub lock: crate::server::LockView,
    /// logind asks for the session to be locked or unlocked.
    pub lock_requested: bool,
    pub unlock_requested: bool,
    pub pin: crate::pin::Pin,
    pub finger: crate::finger::Finger,
    pub wake_screen: bool,
    screen: Screen,
    /// The display went dark by itself, and until this boot time it comes
    /// back without the cover.
    returns_until: Option<Duration>,
    /// The display is about to go dark. A touch only lights it.
    pub dimmed: bool,
    /// A charger is connected.
    pub plugged: bool,
    pub pull: f64,
    pub overlays: crate::system::Overlays,
    pub notices: crate::notifications::Model,
    /// A notification asks for a glance at the cover.
    pub light_up: bool,
    /// One arrived while the cover was lit. It gets the cover's whole time.
    pub noticed: bool,
    /// Until when the cover of a blank display is lit for a notification. The
    /// session stays as closed as the dark display has left it.
    glance: Option<Instant>,
    pub list: crate::notifications::list::List,
    pub notice_actions: Vec<crate::notifications::Request>,
    /// The next frame of the desktop is to be saved as a picture.
    pub screenshot: bool,
    /// The light of the picture that was taken.
    pub flash: crate::screenshot::Flash,
    pub media: crate::media::Model,
    pub media_orders: Vec<crate::media::Order>,
    pub orientation: crate::panel::Rotation,
    pub rotation_mode: crate::display::RotationMode,
    pub close: bool,
}
impl ShellState {
    pub fn new(wake_screen: bool) -> Self {
        Self {
            frames: None,
            router: Default::default(),
            updates: Default::default(),
            playground: None,
            cards: Default::default(),
            light: Light::default(),
            opening: None,
            apps: Default::default(),
            wm: Default::default(),
            shade: Sheet::default(),
            drawer: Sheet::default(),
            pins_top: 0.28,
            pins_height: 0.1,
            handle_x: [0., 1.],
            viewport: [0., 0., 1., 1.],
            touch_transform: smithay::utils::Transform::Normal,
            height_dp: 1.,
            handle_top: 1.,
            side_status: false,
            #[cfg(test)]
            simulated_fullscreen: false,
            requests: Requests::default(),
            #[cfg(feature = "phone")]
            presented: None,
            layer_focus: None,
            keyboard_up: false,
            keyboard_offered: false,
            keyboard_layouts: false,
            hardware_keyboards: 0,
            keyboard_request: None,
            editing: false,
            lock: Default::default(),
            lock_requested: false,
            unlock_requested: false,
            pin: Default::default(),
            finger: Default::default(),
            wake_screen,
            screen: if wake_screen {
                Screen::Cover
            } else {
                Screen::Workspace
            },
            returns_until: None,
            dimmed: false,
            plugged: false,
            pull: 0.,
            overlays: Default::default(),
            notices: Default::default(),
            light_up: false,
            noticed: false,
            glance: None,
            list: Default::default(),
            notice_actions: vec![],
            screenshot: false,
            flash: Default::default(),
            media: Default::default(),
            media_orders: vec![],
            orientation: crate::panel::Rotation::Upright,
            rotation_mode: Default::default(),
            close: false,
        }
    }
    pub fn launch_grant(&self) -> Option<&smithay::wayland::xdg_activation::XdgActivationToken> {
        self.opening
            .as_ref()
            .and_then(crate::launcher::Opening::grant)
    }

    pub fn shown(&self) -> Option<std::rc::Rc<crate::snapshot::SceneSnapshot>> {
        self.frames.as_ref()?.borrow().shown().cloned()
    }
    pub fn configure_geometry(
        &mut self,
        panel: &crate::panel::Panel,
        atlas: crate::shell_ui::Atlas,
    ) {
        let size = panel.output_size;
        self.wm.lift.rise = atlas.rise() as f64 / panel.app.size.h as f64;
        self.wm.lift.shelf = atlas.overview_shelf() as f64 / panel.app.size.h as f64;
        self.pins_top = atlas.pins_top() as f64 / panel.app.size.h as f64;
        self.pins_height = (80. * atlas.scale).round() / panel.app.size.h as f64;
        // Keep the gesture target generous independently of the visible ink.
        let half_target = (90. * panel.pixels_per_logical).round() as i32;
        self.handle_x = [size.w / 2 - half_target, size.w / 2 + half_target]
            .map(|x| f64::from(x - panel.app.loc.x) / f64::from(panel.app.size.w));
        self.height_dp = f64::from(panel.app.size.h) / panel.pixels_per_logical;
        self.light.width = panel.app.size.w as f64 / panel.pixels_per_logical;
        self.router.back.extent = crate::gesture::back::Extent {
            width: self.light.width,
            height: self.height_dp,
        };
        self.handle_top = 1. - crate::gesture::NAVIGATION_HEIGHT_DP / self.height_dp;
        self.side_status = panel.side_status;
        self.viewport = [
            panel.app.loc.x as f64 / size.w as f64,
            panel.app.loc.y as f64 / size.h as f64,
            panel.app.size.w as f64 / size.w as f64,
            panel.app.size.h as f64 / size.h as f64,
        ];
    }
    pub fn dark(&self) -> bool {
        matches!(self.screen, Screen::Blank { .. }) && self.glance.is_none()
    }

    /// Nothing of the session may be seen or touched.
    pub fn covered(&self) -> bool {
        matches!(
            self.screen,
            Screen::Cover
                | Screen::Blank {
                    require_swipe: true
                }
        ) || self.glance.is_some()
            || (self.screen == Screen::Workspace && (self.pin.changing() || self.finger.adding()))
    }

    /// Whether a card with the media player is on the screen: on the shade, or
    /// on the cover without the keys of the PIN.
    pub fn shows_media(&self) -> bool {
        let covered = self.covered() && !self.pin.open() && !self.finger.adding();
        let shade = self.policy().view().is_some() && self.shade.position > 0.;
        !self.dark() && !self.lock.held() && (covered || shade)
    }

    /// The swipe. With a PIN it only brings the keys.
    pub fn uncover(&mut self) {
        self.stay();
        if self.finger.adding() {
            self.finger.close();
        } else if self.screen != Screen::Cover || self.lock.held() {
        } else if self.pin.required() {
            self.pin.show();
        } else {
            self.screen = Screen::Workspace;
        }
    }

    /// Whether a finger could open what is on the display now.
    pub fn looks_for_finger(&self) -> bool {
        (self.screen == Screen::Cover || self.glancing())
            && !self.dark()
            && !self.lock.held()
            && !self.pin.open()
            && self.pin.known() == crate::pin::Known::On
            && self.overlays.power.is_none()
    }

    /// The PIN was right, or whoever may open the session asks for it.
    pub fn open(&mut self) {
        if self.pin.changing() {
            return;
        }
        self.pin.close();
        self.returns_until = None;
        self.screen = match self.screen {
            Screen::Blank { .. } => Screen::Blank {
                require_swipe: false,
            },
            _ => Screen::Workspace,
        };
    }

    /// Closes the session without waiting for the display to go dark. Without
    /// a PIN or a wake screen there is nothing to close it with.
    pub fn cover(&mut self) {
        if self.wake_screen || self.pin.required() {
            self.finger.close();
            self.pin.close();
            self.returns_until = None;
            self.screen = match self.screen {
                Screen::Blank { .. } => Screen::Blank {
                    require_swipe: true,
                },
                _ => Screen::Cover,
            };
        }
    }

    /// The display goes dark because nobody was there. `now` is boot time.
    pub fn time_out(&mut self, now: Duration) {
        let open = !self.covered() && !self.lock.held();
        self.toggle_screen_power();
        if open {
            self.screen = Screen::Blank {
                require_swipe: false,
            };
            self.returns_until = Some(now + crate::idle::RETURN);
        }
    }

    /// Nobody came back in time. Ask before each wake too: the timer of the
    /// event loop stands still while the system sleeps.
    pub fn close_late(&mut self, now: Duration) {
        if self.returns_until.is_some_and(|until| now >= until) {
            self.returns_until = None;
            self.screen = Screen::Blank {
                require_swipe: true,
            };
        }
    }

    pub fn return_timeout(&self, now: Duration) -> Option<Duration> {
        Some(self.returns_until?.saturating_sub(now))
    }

    /// How long the display stays lit by itself. `seconds` is the setting. A
    /// glance has its own end.
    pub fn display_limit(&self, seconds: i32) -> Option<Duration> {
        if self.dark() || self.glancing() {
            return None;
        }
        crate::idle::limit(seconds, self.at_cover())
    }

    /// Whether the display shows a cover or a locker instead of the session.
    /// A PIN that is being changed is work in Settings.
    pub fn at_cover(&self) -> bool {
        self.screen == Screen::Cover || self.lock.held()
    }

    /// The panel goes on or off, and `dark` with it.
    pub fn switch(&mut self, why: Switch, now: Instant, boot: Duration) {
        let dark = self.dark();
        match why {
            Switch::Key => self.toggle_screen_power(),
            Switch::Timeout => self.time_out(boot),
            Switch::Notice => self.glance(now),
            Switch::GlanceOver => self.end_glance(),
        }
        debug_assert_ne!(dark, self.dark(), "{why:?}");
    }

    pub fn toggle_screen_power(&mut self) {
        // The menu can ask for sleep during a glance. The session keeps the
        // time that it has left to come back.
        if self.glancing() {
            return self.end_glance();
        }
        self.returns_until = None;
        self.dimmed = false;
        self.finger.close();
        self.pin.close();
        self.pin.refresh();
        self.screen = match self.screen {
            Screen::Workspace => Screen::Blank {
                require_swipe: !self.lock.held(),
            },
            Screen::Cover => Screen::Blank {
                require_swipe: true,
            },
            Screen::Blank {
                require_swipe: true,
            } if self.wake_screen || self.pin.required() => Screen::Cover,
            Screen::Blank { .. } => Screen::Workspace,
        };
        self.overlays = Default::default();
        self.screenshot = false;
    }

    /// Lights the cover of the dark display for a moment.
    pub fn glance(&mut self, now: Instant) {
        if self.dark() {
            self.pin.close();
            self.pin.refresh();
            self.overlays = Default::default();
            self.glance = Some(now + GLANCE);
        }
    }

    pub fn glancing(&self) -> bool {
        self.glance.is_some()
    }

    /// Another notification while the cover is lit.
    pub fn prolong_cover(&mut self) {
        if self.glancing() {
            self.glance = Some(Instant::now() + GLANCE);
        } else {
            self.noticed |= self.at_cover();
        }
    }

    /// When the display goes dark again. A finger on it and an open menu hold it.
    pub fn glance_end(&mut self, now: Instant) -> Option<Instant> {
        if self.router.touching() || self.overlays.power.is_some() {
            self.glance = self.glance.map(|_| now + GLANCE);
        }
        self.glance
    }

    pub fn end_glance(&mut self) {
        self.glance = None;
        self.overlays = Default::default();
    }

    /// The power key during a glance, or a swipe, does what it would have done
    /// in the dark, only that the display is on already.
    pub fn stay(&mut self) -> bool {
        let glanced = self.glance.take().is_some();
        if glanced {
            self.toggle_screen_power();
        }
        glanced
    }

    pub fn animating(&self, ui: &crate::shell_ui::ShellUi) -> bool {
        !self.lock.held()
            && ((self.motion_running()
                && (self.router.back.animating()
                    || self.wm.lift.animating()
                    || self.drawer.animating()
                    || self.shade.animating()
                    || self.list.animating()
                    || self.flash.on()))
                || (self.settings_active() && ui.animating())
                || self
                    .opening
                    .as_ref()
                    .is_some_and(crate::launcher::Opening::animating))
    }

    pub fn settings_active(&self) -> bool {
        self.wm
            .active()
            .is_some_and(|t| matches!(t.content, crate::wm::Content::Settings))
    }
    pub fn field_page(&self) -> Option<FieldPage> {
        if self.drawer.engaged() {
            Some(FieldPage::Drawer)
        } else {
            self.settings_active().then_some(FieldPage::Settings)
        }
    }
    pub fn show_settings(&mut self, now: Instant) {
        self.drawer = Sheet::default();
        self.shade.close(now);
        self.wm.show_settings(now);
        self.requests.request(Reason::Shell);
    }
    /// The menu covers every scene, including the wake cover. A locker owns
    /// the display it protects, and a dark panel has nothing to show.
    pub fn show_power_menu(&mut self, now: Instant) {
        if self.dark() || self.lock.held() || self.overlays.power.is_some() {
            return;
        }
        self.cancel(now);
        self.overlays.power = Some(crate::power_menu::Menu::Ready);
        self.requests.request(Reason::Shell);
    }
    /// A choice on its way to logind can no longer be withdrawn.
    pub fn close_power_menu(&mut self) {
        if self.overlays.power == Some(crate::power_menu::Menu::Ready) {
            self.overlays.power = None;
            self.requests.request(Reason::Shell);
        }
    }
    pub fn volume_top(&self) -> f64 {
        ((self.height_dp - 166.) / 2.).max(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::Strategy;

    #[test]
    fn a_glance_opens_nothing_and_goes_dark_by_itself() {
        let now = Instant::now();
        for wake_screen in [true, false] {
            let mut s = ShellState::new(wake_screen);
            s.toggle_screen_power();
            assert!(s.dark());
            s.glance(now);
            assert!(s.covered() && !s.dark() && s.policy().view().is_none());
            assert!(!s.policy().accepts_notices() && !s.policy().accepts_layers());
            assert_eq!(s.glance_end(now), Some(now + GLANCE));
            s.end_glance();
            assert!(s.dark() && s.covered());
            s.toggle_screen_power();
            assert_eq!(s.covered(), wake_screen);
        }
    }

    #[test]
    fn the_power_key_keeps_a_glance_and_a_lit_display_has_none() {
        let now = Instant::now();
        for wake_screen in [true, false] {
            let mut s = ShellState::new(wake_screen);
            s.glance(now);
            assert_eq!(s.glance_end(now), None);
            s.toggle_screen_power();
            s.glance(now);
            assert!(s.stay() && !s.stay());
            assert!(!s.dark());
            assert_eq!(s.covered(), wake_screen);
            assert_eq!(s.glance_end(now), None);
        }
    }

    #[test]
    fn a_session_is_as_open_after_a_glance_as_before() {
        let now = Instant::now();
        let mut s = ShellState::new(true);
        s.toggle_screen_power();
        s.open();
        s.glance(now);
        assert!(s.covered());
        // logind closes it during the glance.
        s.cover();
        s.end_glance();
        s.toggle_screen_power();
        assert!(s.covered());
        s.toggle_screen_power();
        s.open();
        s.glance(now);
        s.end_glance();
        s.toggle_screen_power();
        assert!(!s.covered());
        s.toggle_screen_power();
        s.glance(now);
        s.uncover();
        assert!(!s.covered() && !s.dark(), "a swipe without a PIN");
    }

    /// A session with a PIN, which has been entered.
    fn working() -> ShellState {
        let mut s = ShellState::new(true);
        s.pin = crate::pin::tests::with_pin(crate::pin::Known::On);
        s.screen = Screen::Workspace;
        s
    }

    #[test]
    fn a_message_after_a_timeout_does_not_keep_the_session_open() {
        const S: fn(u64) -> Duration = Duration::from_secs;
        let now = Instant::now();
        let boot = S(1000);
        // Whether the time to come back runs out during the glance or after it.
        for (ends, back, open) in [(3, 4, true), (3, 20, false), (11, 20, false)] {
            let mut s = working();
            s.switch(Switch::Timeout, now, boot);
            assert!(s.dark() && !s.covered());
            s.switch(Switch::Notice, now, boot + S(2));
            assert!(s.covered() && s.policy().view().is_none());
            s.close_late(boot + S(ends));
            s.switch(Switch::GlanceOver, now, boot + S(ends));
            s.close_late(boot + S(back));
            s.switch(Switch::Key, now, boot + S(back));
            assert_eq!(!s.covered(), open, "glance to {ends}, back at {back}");
        }
        // The key and the swipe during the glance ask as they would without it.
        for (late, open) in [(3, true), (6, false)] {
            for swipe in [true, false] {
                let mut s = working();
                s.switch(Switch::Timeout, now, boot);
                s.switch(Switch::Notice, now, boot + S(2));
                s.close_late(boot + S(late));
                if swipe {
                    s.uncover();
                } else {
                    s.stay();
                }
                assert!(!s.dark());
                assert_eq!(!s.covered(), open, "{late} {swipe}");
                assert_eq!(s.pin.open(), swipe && !open);
            }
        }
    }

    #[test]
    fn sleep_from_the_menu_ends_a_glance_with_a_dark_display() {
        let now = Instant::now();
        let mut s = working();
        s.switch(Switch::Key, now, Duration::ZERO);
        s.switch(Switch::Notice, now, Duration::ZERO);
        s.show_power_menu(now);
        assert!(s.overlays.power.is_some());
        s.switch(Switch::Key, now, Duration::ZERO);
        assert!(s.dark() && s.covered() && s.overlays.power.is_none());
    }

    #[test]
    fn a_finger_is_looked_for_on_a_lit_cover_without_keys() {
        let now = Instant::now();
        let mut s = working();
        assert!(!s.looks_for_finger());
        s.switch(Switch::Key, now, Duration::ZERO);
        assert!(s.dark() && !s.looks_for_finger());
        s.switch(Switch::Key, now, Duration::ZERO);
        assert!(s.at_cover() && s.looks_for_finger());
        // The 8 lies on the sensor.
        s.uncover();
        assert!(s.pin.open() && !s.looks_for_finger());
        s.pin.close();
        s.show_power_menu(now);
        assert!(!s.looks_for_finger());
        s.close_power_menu();
        assert!(s.looks_for_finger());
        s.pin = crate::pin::tests::with_pin(crate::pin::Known::Unknown);
        assert!(!s.looks_for_finger());
    }

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Wait(u64),
        Message,
        Key,
        Swipe,
    }

    proptest::proptest! {
        /// The order of `Compositor::update_power`, with a panel that only
        /// knows on and off.
        #[test]
        fn panel_and_session_agree_and_only_the_pin_opens(
            ops in proptest::collection::vec(
                proptest::prop_oneof![
                    4 => (100..9000u64).prop_map(Op::Wait),
                    3 => proptest::strategy::Just(Op::Message),
                    1 => proptest::strategy::Just(Op::Key),
                    1 => proptest::strategy::Just(Op::Swipe),
                ],
                1..60,
            ),
        ) {
            let mut s = working();
            let mut idle = crate::idle::Idle::default();
            let (mut now, mut boot) = (Instant::now(), Duration::from_secs(50));
            let mut lit = true;
            // Until when the session may be open without the PIN.
            let mut allowed = Some(Duration::MAX);
            for op in ops {
                let mut key = false;
                match op {
                    Op::Wait(ms) => {
                        now += Duration::from_millis(ms);
                        boot += Duration::from_millis(ms);
                    }
                    Op::Message if s.dark() => s.light_up = true,
                    Op::Message => {
                        if s.glancing() {
                            s.glance = Some(now + GLANCE);
                        } else {
                            s.prolong_cover();
                        }
                    }
                    Op::Key => key = true,
                    Op::Swipe => s.uncover(),
                }
                proptest::prop_assert!(!s.looks_for_finger() || (lit && s.covered()));
                s.close_late(boot);
                if allowed.is_some_and(|until| boot >= until) {
                    allowed = None;
                }
                let needed = std::mem::take(&mut s.noticed) || matches!(op, Op::Key | Op::Swipe);
                let rest = idle.step(now, s.display_limit(15), needed) == crate::idle::Light::Dark;
                let key = key && !s.stay();
                let lights = std::mem::take(&mut s.light_up) && s.dark() && !key && !rest;
                let over = s.glance_end(now).is_some_and(|t| now >= t);
                let why = if rest {
                    Some(Switch::Timeout)
                } else if key {
                    Some(Switch::Key)
                } else if lights {
                    Some(Switch::Notice)
                } else {
                    over.then_some(Switch::GlanceOver)
                };
                if let Some(why) = why {
                    if why == Switch::Timeout && !s.covered() {
                        allowed = Some(boot + crate::idle::RETURN);
                    } else if why == Switch::Key && lit {
                        allowed = None;
                    }
                    lit = !lit;
                    s.switch(why, now, boot);
                }
                proptest::prop_assert_eq!(lit, !s.dark(), "{:?} {:?}", op, why);
                if lit && !s.covered() {
                    proptest::prop_assert!(allowed.is_some(), "{:?} {:?}", op, why);
                    // Back in time: the session is open again as before.
                    allowed = Some(Duration::MAX);
                }
            }
        }
    }
}
