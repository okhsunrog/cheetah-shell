//! Runtime state shared by calloop sources. Navigation and input ownership
//! are siblings. The router never owns a window or a shell surface.
use crate::{
    input::{InputRouter, Light, Playground},
    scheduler::{Reason, Requests},
    sheet::Sheet,
    wm::WindowManager,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::time::Instant;

pub struct ShellState {
    pub updates: crate::monitor::Updates,
    pub frames: Option<crate::presentation::DisplayedScene>,
    pub router: InputRouter,
    pub playground: Option<Playground>,
    pub cards: crate::recents::Overlay,
    pub light: Light,
    pub opening: Option<crate::launcher::Opening>,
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
    pub immersive: bool,
    pub requests: Requests,
    #[cfg(feature = "phone")]
    pub presented: Option<crate::phone::Flip>,
    pub layer_focus: Option<WlSurface>,
    pub editing: bool,
    pub locked: bool,
    pub lock_requested: bool,
    pub wake_screen: bool,
    pub covered: bool,
    pub dark: bool,
    pub pull: f64,
    pub volume_until: Option<Instant>,
    pub power_menu: Option<crate::power_menu::Menu>,
    pub banner: i32,
    pub notice_actions: Vec<(i32, i32)>,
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
            immersive: false,
            requests: Requests::default(),
            #[cfg(feature = "phone")]
            presented: None,
            layer_focus: None,
            editing: false,
            locked: false,
            lock_requested: false,
            wake_screen,
            covered: wake_screen,
            dark: false,
            pull: 0.,
            volume_until: None,
            power_menu: None,
            banner: 0,
            notice_actions: vec![],
            orientation: crate::panel::Rotation::Upright,
            rotation_mode: Default::default(),
            close: false,
        }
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
        self.handle_top = 1. - crate::gesture::NAVIGATION_HEIGHT_DP / self.height_dp;
        self.side_status = panel.side_status;
        self.immersive = false;
        self.viewport = [
            panel.app.loc.x as f64 / size.w as f64,
            panel.app.loc.y as f64 / size.h as f64,
            panel.app.size.w as f64 / size.w as f64,
            panel.app.size.h as f64 / size.h as f64,
        ];
    }
    pub fn toggle_screen_power(&mut self, session_locked: bool) {
        self.dark = !self.dark;
        self.power_menu = None;
        // Block desktop input while blank even when no swipe is required.
        // An external session lock owns its own surfaces and unlock path.
        if self.dark {
            if !session_locked {
                self.covered = true;
            }
        } else {
            self.covered &= self.wake_screen;
        }
    }

    pub fn animating(&self, ui: &crate::shell_ui::ShellUi) -> bool {
        !self.locked
            && ((self.motion_running()
                && (self.wm.lift.animating() || self.drawer.animating() || self.shade.animating()))
                || (self.settings_active() && ui.animating())
                || self
                    .opening
                    .as_ref()
                    .is_some_and(|o| !o.expanded || !o.waiting()))
    }

    pub fn settings_active(&self) -> bool {
        self.wm.active().is_some_and(|t| t.surface().is_none())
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
        if self.dark || self.locked || self.power_menu.is_some() {
            return;
        }
        self.cancel(now);
        self.volume_until = None;
        self.power_menu = Some(Default::default());
        self.requests.request(Reason::Shell);
    }
    /// A choice on its way to logind can no longer be withdrawn.
    pub fn close_power_menu(&mut self) {
        if self.power_menu.is_some_and(|menu| !menu.busy) {
            self.power_menu = None;
            self.requests.request(Reason::Shell);
        }
    }
    pub fn volume_top(&self) -> f64 {
        (self.height_dp * 0.23).min((self.height_dp - 178.).max(0.))
    }
}
