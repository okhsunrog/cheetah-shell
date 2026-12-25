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

/// How long a notification lights the cover.
const GLANCE: Duration = Duration::from_secs(6);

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
    pub editing: bool,
    pub lock: crate::server::LockView,
    /// logind asks for the session to be locked or unlocked.
    pub lock_requested: bool,
    pub unlock_requested: bool,
    pub pin: crate::pin::Pin,
    pub wake_screen: bool,
    screen: Screen,
    pub pull: f64,
    pub overlays: crate::system::Overlays,
    pub notices: crate::notifications::Model,
    /// A notification asks for a glance at the cover.
    pub light_up: bool,
    /// Until when the cover of a blank display is lit for a notification. The
    /// session stays as closed as the dark display has left it.
    glance: Option<Instant>,
    /// Where the shade has them, in dp of the page.
    pub notice_area: smithay::utils::Rectangle<f64, smithay::utils::Logical>,
    pub notice_actions: Vec<crate::notifications::Request>,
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
            editing: false,
            lock: Default::default(),
            lock_requested: false,
            unlock_requested: false,
            pin: Default::default(),
            wake_screen,
            screen: if wake_screen {
                Screen::Cover
            } else {
                Screen::Workspace
            },
            pull: 0.,
            overlays: Default::default(),
            notices: Default::default(),
            light_up: false,
            glance: None,
            notice_area: Default::default(),
            notice_actions: vec![],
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
            || (self.screen == Screen::Workspace && self.pin.changing())
    }

    /// The swipe. With a PIN it only brings the keys.
    pub fn uncover(&mut self) {
        self.stay();
        if self.screen != Screen::Cover || self.lock.held() {
        } else if self.pin.required() {
            self.pin.show();
        } else {
            self.screen = Screen::Workspace;
        }
    }

    /// The PIN was right, or whoever may open the session asks for it.
    pub fn open(&mut self) {
        if self.pin.changing() {
            return;
        }
        self.pin.close();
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
            self.pin.close();
            self.screen = match self.screen {
                Screen::Blank { .. } => Screen::Blank {
                    require_swipe: true,
                },
                _ => Screen::Cover,
            };
        }
    }

    pub fn toggle_screen_power(&mut self) {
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

    /// Another notification during a glance.
    pub fn prolong_glance(&mut self) {
        if self.glance.is_some() {
            self.glance = Some(Instant::now() + GLANCE);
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
                    || self.shade.animating()))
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
}
