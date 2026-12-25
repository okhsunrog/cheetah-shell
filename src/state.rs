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
    pub keyboard_request: Option<crate::osk::Request>,
    pub editing: bool,
    pub lock: crate::server::LockView,
    /// logind asks for the session to be locked or unlocked.
    pub lock_requested: bool,
    pub unlock_requested: bool,
    pub pin: crate::pin::Pin,
    pub wake_screen: bool,
    screen: Screen,
    /// The display went dark by itself, and until this boot time it comes
    /// back without the cover.
    returns_until: Option<Duration>,
    /// The display is about to go dark. A touch only lights it.
    pub dimmed: bool,
    pub pull: f64,
    pub overlays: crate::system::Overlays,
    pub notices: crate::notifications::Model,
    pub notice_actions: Vec<crate::notifications::Request>,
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
            keyboard_request: None,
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
            returns_until: None,
            dimmed: false,
            pull: 0.,
            overlays: Default::default(),
            notices: Default::default(),
            notice_actions: vec![],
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
        matches!(self.screen, Screen::Blank { .. })
    }

    /// Nothing of the session may be seen or touched.
    pub fn covered(&self) -> bool {
        matches!(
            self.screen,
            Screen::Cover
                | Screen::Blank {
                    require_swipe: true
                }
        ) || (self.screen == Screen::Workspace && self.pin.changing())
    }

    /// Whether a card with the media player is on the screen: on the shade, or
    /// on the cover without the keys of the PIN.
    pub fn shows_media(&self) -> bool {
        let covered = self.covered() && !self.pin.open();
        let shade = self.policy().view().is_some() && self.shade.position > 0.;
        !self.dark() && !self.lock.held() && (covered || shade)
    }

    /// The swipe. With a PIN it only brings the keys.
    pub fn uncover(&mut self) {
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

    /// Whether the display shows a cover or a locker instead of the session.
    /// A PIN that is being changed is work in Settings.
    pub fn at_cover(&self) -> bool {
        self.screen == Screen::Cover || self.lock.held()
    }

    pub fn toggle_screen_power(&mut self) {
        self.returns_until = None;
        self.dimmed = false;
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
