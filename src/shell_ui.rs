use anyhow::Result;
use slint::{
    ComponentHandle, PhysicalSize,
    platform::{Platform, WindowAdapter, WindowEvent},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use crate::{input::Layer, lifecycle::Catalog, panel::Panel, settings::Toggle, state::FieldPage};
use i_slint_core::window::WindowInner;
mod icons;
mod media;
mod notices;
mod painter;
mod tiles;
pub use icons::decode as load_image;
pub use painter::Painter;
use tiles::{Tile, Tiles};
/// Physical boundaries in the Settings page. Only the middle slice
/// scrolls. Its displayed offset may differ from the last rasterized one.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct SettingsViewport {
    pub top: i32,
    pub bottom: i32,
}
impl SettingsViewport {
    fn new(height: i32, scale: f64, header: f32, footer: f32) -> Self {
        let pixels = |dp: f32| (f64::from(dp) * scale).round() as i32;
        let top = pixels(header).clamp(0, height);
        let bottom = (height - pixels(footer)).clamp(top, height);
        Self { top, bottom }
    }

    pub fn contains(self, y: f64) -> bool {
        (f64::from(self.top)..f64::from(self.bottom)).contains(&y)
    }

    fn offset(self, y: f64, inset: i32, overscan: i32) -> i32 {
        if y < f64::from(self.top) {
            0
        } else if self.contains(y) {
            inset
        } else {
            overscan
        }
    }

    pub fn slices(self, height: i32, offset: i32, overscan: i32) -> [(i32, i32, i32); 3] {
        [
            (0, self.top, 0),
            (self.top, self.bottom, offset.clamp(0, overscan)),
            (self.bottom, height, overscan),
        ]
    }
}

/// Layout of the single logical Slint window. Each paint target uses a subrectangle.
#[derive(Clone, Copy, PartialEq)]
pub struct Atlas {
    pub scale: f64,
    pub side_status: bool,
    pub width: i32,
    pub height: i32,
    pub pw: i32,
    pub ph: i32,
    pub top: i32,
    pub shade_x: i32,
    pub shade_y: i32,
    pub settings_x: i32,
    pub settings_y: i32,
    pub settings_open: bool,
    pub list: SettingsViewport,
    /// The size of the strip with the cards of the notifications.
    pub cards: (i32, i32),
    /// A picture of the user's is the wallpaper. It has a texture of its own.
    pub photo: bool,
    /// Counts the wallpapers of this session, for what is made from them.
    pub wallpaper: u32,
}
impl Atlas {
    pub fn new(p: &Panel) -> Self {
        let scale = p.pixels_per_logical;
        let (pw, ph) = (p.app.size.w, p.app.size.h);
        let top = (524. * scale).ceil() as i32;
        let (shade_x, shade_y) = if pw < ph { (pw, top) } else { (0, top + ph) };
        Self {
            side_status: p.side_status,
            scale,
            width: (shade_x + pw)
                .max(pw.max((240. * scale).ceil() as i32) + (482. * scale).ceil() as i32),
            height: shade_y + ph,
            pw,
            ph,
            top,
            shade_x,
            shade_y,
            settings_x: 0,
            settings_y: 0,
            settings_open: false,
            list: SettingsViewport::default(),
            cards: (0, 0),
            photo: false,
            wallpaper: 0,
        }
    }
    /// Where the wallpaper is painted. The drawn ones are stretched, so they
    /// have a small place among the sprites, and its rim is not theirs.
    pub fn wallpaper_place(&self) -> crate::panel::Rect {
        if self.photo {
            return self.photo_place();
        }
        let px = |dp: f64| (dp * self.scale).round() as i32;
        let x = self.pw.max(px(240.)) + 1;
        crate::panel::rect(x, 1, px(286.) - 2, px(292.) - 2)
    }
    fn photo_place(&self) -> crate::panel::Rect {
        crate::panel::rect(2 * self.pw, self.height, self.pw, self.ph)
    }
    /// Where the cards are painted: beside Settings.
    pub fn strip(&self) -> crate::panel::Rect {
        crate::panel::rect(self.pw, self.height, self.cards.0, self.cards.1)
    }
    pub fn overscan(&self) -> i32 {
        if !self.settings_open {
            return 0;
        }
        let extra = (1320. * self.scale - f64::from(self.ph))
            .clamp(240. * self.scale, 620. * self.scale)
            .round() as i32;
        extra.min((8192 - self.ph).max(0))
    }
    pub fn with_settings(mut self, open: bool) -> Self {
        self.settings_open = open;
        self.settings_y = if open { self.height } else { 0 };
        self
    }
    // All tiles share one stencil attachment.
    pub fn stencil(self) -> (i32, i32) {
        let height = self.top.max(self.with_settings(true).settings_height());
        (self.width, height)
    }
    fn settings_height(self) -> i32 {
        if self.settings_open {
            self.ph + self.overscan()
        } else {
            0
        }
    }
    pub fn shelf(&self) -> i32 {
        (128. * self.scale).min(f64::from(self.ph) * 0.21).round() as i32
    }
    pub fn rise(&self) -> i32 {
        // Keep short landscape windows usable.
        if self.ph as f64 >= 575. * self.scale {
            (48. * self.scale).round() as i32
        } else {
            0
        }
    }
    pub fn overview_shelf(&self) -> i32 {
        self.shelf() + self.rise()
    }
    pub fn raised(&self, lift: &crate::gesture::Lift, drawer: f64) -> i32 {
        let amount = (1. - (lift.progress - 1.).abs()).clamp(0., 1.);
        (f64::from(self.rise()) * amount * amount * (3. - 2. * amount) * (1. - drawer)).round()
            as i32
    }
    pub fn pins_top(&self) -> i32 {
        (150. * self.scale).min(f64::from(self.ph) * 0.43).round() as i32
    }
    pub fn empty_overview_label(&self, panel: Panel) -> (crate::panel::Rect, crate::panel::Rect) {
        let px = |dp: f64| (dp * self.scale).round() as i32;
        let src = crate::panel::rect(px(32.), px(64.), self.pw - px(32.), px(96.) - px(64.));
        let dst = crate::panel::rect(
            panel.app.loc.x + (self.pw - src.size.w) / 2,
            panel.app.loc.y + (self.ph - self.overview_shelf() - src.size.h) / 2,
            src.size.w,
            src.size.h,
        );
        (src, dst)
    }
}
pub enum Action {
    Notification(crate::notifications::Action),
    ToggleNotices(crate::notifications::Setting),
    ToggleNotice(crate::notifications::list::Spot),
    Card(crate::wm::TaskId, CardAction),
    Settings,
    LeaveSettings,
    Language(Language),
    Scan,
    Connect(String, String),
    Disconnect(String),
    Forget(String),
    Search,
    Page(i32),
    Launch(AppTile, crate::launcher::Origin, crate::launcher::Intent),
    Pin(usize),
    Expand,
    Rotate,
    PowerMenu(crate::power_menu::Choice),
    Power(String, i64),
    ToggleBar,
    ToggleWakeScreen,
    ScreenLock(crate::pin::Change),
    Android(crate::android::Request),
    OtherSystem,
    Toggle(Toggle),
    Close,
    Bluetooth(crate::bluetooth::Command),
    CountStorage,
    Application(crate::applications::Command),
    Layout(crate::layouts::Command),
    TextSize(i32),
    Wallpaper(String),
    Media(crate::media::Command),
    Show(crate::screenshot::Open),
}
slint::include_modules!();

struct Adapter {
    size: Cell<PhysicalSize>,
    #[cfg(feature = "phone")]
    editor: crate::editor::Editor,
    #[cfg(feature = "phone")]
    editing: Cell<bool>,
    #[cfg(feature = "phone")]
    tapped: Cell<bool>,
    window: slint::Window,
    painter: Rc<Painter>,
    /// The part painted last, until something that it shows changes.
    current: Cell<Option<Tile>>,
}
impl WindowAdapter for Adapter {
    #[cfg(feature = "phone")]
    fn internal(
        &self,
        _: i_slint_core::InternalToken,
    ) -> Option<&dyn i_slint_core::window::WindowAdapterInternal> {
        Some(self)
    }
    fn window(&self) -> &slint::Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
    fn renderer(&self) -> &dyn slint::platform::Renderer {
        self.painter.renderer()
    }
    fn request_redraw(&self) {
        self.current.set(None);
    }
}
#[cfg(feature = "phone")]
impl i_slint_core::window::WindowAdapterInternal for Adapter {
    fn input_method_request(&self, request: i_slint_core::window::InputMethodRequest) {
        use i_slint_core::window::InputMethodRequest::*;
        // Slint enables again for a tap into the field that has the focus.
        let tapped = matches!(request, Enable(_));
        match request {
            Enable(p) | Update(p) => {
                self.editing.set(true);
                self.tapped.set(self.tapped.get() || tapped);
                let password = p.input_type == i_slint_core::items::InputType::Password;
                let surrounding = if password {
                    crate::editor::Surrounding {
                        password: true,
                        ..Default::default()
                    }
                } else {
                    crate::editor::Surrounding {
                        password: false,
                        text: p.text.to_string(),
                        cursor: p.cursor_position as i32,
                        anchor: p.anchor_position.unwrap_or(p.cursor_position) as i32,
                    }
                };
                self.editor.update(surrounding, tapped);
            }
            Disable => self.editing.set(false),
            _ => {}
        }
    }
}
struct ShellPlatform(Rc<Adapter>);
impl Platform for ShellPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The window of the shell chrome. `painter` turns its parts into textures.
pub fn render_bar(
    painter: Painter,
    atlas: Atlas,
    handle: &smithay::reexports::calloop::LoopHandle<'_, crate::state::ShellState>,
) -> Result<ShellUi> {
    let painter = Rc::new(painter);
    let adapter = Rc::new_cyclic(|weak: &Weak<Adapter>| Adapter {
        size: Cell::new(PhysicalSize::new(atlas.width as _, atlas.height as _)),
        window: slint::Window::new(weak.clone()),
        painter: painter.clone(),
        current: Cell::new(None),
        #[cfg(feature = "phone")]
        editor: Default::default(),
        #[cfg(feature = "phone")]
        editing: Cell::new(false),
        #[cfg(feature = "phone")]
        tapped: Cell::new(false),
    });
    slint::platform::set_platform(Box::new(ShellPlatform(adapter.clone())))?;
    let bar = GestureBar::new()?;
    let locale = crate::language::load().apply(&bar)?;
    bar.show()?;
    #[cfg(feature = "phone")]
    if matches!(*painter, Painter::Skia(_)) {
        bar.global::<Preferences>()
            .set_graphics("Skia · Vulkan".into());
    }
    let status = crate::status::Status::read(None);
    apply_status(&bar, &status, locale);
    let actions = Rc::new(RefCell::new(Vec::new()));
    macro_rules! on {
        ($name:ident($($arg:ident),*) => $action:expr) => {{
            let queue = actions.clone();
            bar.$name(move |$($arg),*| queue.borrow_mut().push($action));
        }};
    }
    let sys = bar.global::<SystemUi>();
    let queue = actions.clone();
    use crate::notifications::{Action as NoticeAction, NoticeId, Setting, list::Spot};
    sys.on_invoke_notice(move |id, key| {
        queue
            .borrow_mut()
            .push(Action::Notification(NoticeAction::Invoke(
                NoticeId(id as u32),
                key.to_string(),
            )))
    });
    let queue = actions.clone();
    sys.on_dismiss_notice(move |id| {
        queue
            .borrow_mut()
            .push(Action::Notification(NoticeAction::Dismiss(NoticeId(
                id as u32,
            ))))
    });
    let queue = actions.clone();
    sys.on_clear_notices(move || {
        queue
            .borrow_mut()
            .push(Action::Notification(NoticeAction::Clear))
    });
    let toggle = |setting| {
        let queue = actions.clone();
        move || queue.borrow_mut().push(Action::ToggleNotices(setting))
    };
    sys.on_toggle_quiet(toggle(Setting::Quiet));
    sys.on_toggle_wake_notices(toggle(Setting::Wake));
    sys.on_toggle_cover_names(toggle(Setting::Names));
    let queue = actions.clone();
    sys.on_power_choice(move |row| {
        if let Some(choice) = crate::power_menu::Choice::ALL.get(row as usize) {
            queue.borrow_mut().push(Action::PowerMenu(*choice));
        }
    });
    let queue = actions.clone();
    bar.global::<MediaUi>().on_press(move |key| {
        use crate::media::Command;
        let command = match key {
            MediaKey::Previous => Command::Previous,
            MediaKey::Toggle => Command::Toggle,
            MediaKey::Next => Command::Next,
        };
        queue.borrow_mut().push(Action::Media(command));
    });
    let queue = actions.clone();
    sys.on_expand_notice(move |id| {
        let spot = Spot::Expand(NoticeId(id as u32));
        queue.borrow_mut().push(Action::ToggleNotice(spot))
    });
    let queue = actions.clone();
    sys.on_spread_notices(move |group| {
        let spot = Spot::More(group.to_string());
        queue.borrow_mut().push(Action::ToggleNotice(spot))
    });
    on!(on_expand() => Action::Expand);
    on!(on_card_action(task, action) => Action::Card(crate::wm::TaskId(task), action));
    on!(on_search(_query) => Action::Search);
    on!(on_turn(n) => Action::Page(n));
    on!(on_launch(tile,x,y,size) => Action::Launch(tile, crate::launcher::Origin::Tile([x,y,size]), crate::launcher::Intent::Activate));
    on!(on_toggle_bar() => Action::ToggleBar);
    on!(on_toggle_rotation() => Action::Rotate);
    on!(on_toggle_wifi() => Action::Toggle(Toggle::Wifi));
    on!(on_toggle_torch() => Action::Toggle(Toggle::Torch));
    on!(on_toggle_sound() => Action::Toggle(Toggle::Sound));
    on!(on_close_shade() => Action::Close);
    let prefs = bar.global::<Preferences>();
    macro_rules! setting {
        ($name:ident($($arg:ident),*) => $action:expr) => {{
            let queue = actions.clone();
            prefs.$name(move |$($arg),*| queue.borrow_mut().push($action));
        }};
    }
    let power_queue = actions.clone();
    bar.global::<PowerUi>().on_change(move |key, value| {
        power_queue
            .borrow_mut()
            .push(Action::Power(key.to_string(), value.into()))
    });
    setting!(on_toggle_wake_screen() => Action::ToggleWakeScreen);
    setting!(on_change_pin() => Action::ScreenLock(crate::pin::Change::Set));
    setting!(on_set_text_size(percent) => Action::TextSize(percent));
    setting!(on_restart_other() => Action::OtherSystem);
    setting!(on_android_run(on) => Action::Android(crate::android::Request::Run(on)));
    setting!(on_android_start_with_phone(on) => Action::Android(crate::android::Request::AtStart(on)));
    setting!(on_add_finger() => Action::ScreenLock(crate::pin::Change::AddFinger));
    setting!(on_forget_finger(id) => Action::ScreenLock(crate::pin::Change::ForgetFinger(id)));
    setting!(on_remove_pin() => Action::ScreenLock(crate::pin::Change::Remove));
    setting!(on_show() => Action::Settings);
    setting!(on_leave() => Action::LeaveSettings);
    setting!(on_choose_language(language) => Action::Language(language));
    setting!(on_scan() => Action::Scan);
    setting!(on_connect(key,password) => Action::Connect(key.to_string(), password.to_string()));
    setting!(on_disconnect(key) => Action::Disconnect(key.to_string()));
    setting!(on_forget(key) => Action::Forget(key.to_string()));
    setting!(on_set_volume(v) => Action::Toggle(Toggle::SetVolume(v.round() as u32)));
    setting!(on_output(key) => Action::Toggle(Toggle::Output(key.to_string())));
    crate::bluetooth::listen(&bar, &actions);
    crate::layouts::listen(&bar.global::<KeyboardUi>(), &actions);
    crate::wallpaper::listen(&bar.global::<WallpaperUi>(), &actions);
    crate::applications::listen(&bar.global::<AppsUi>(), &actions);
    let queue = actions.clone();
    bar.global::<StorageUi>()
        .on_count(move || queue.borrow_mut().push(Action::CountStorage));
    let window: Rc<dyn WindowAdapter> = adapter.clone();
    let access = crate::accessibility::Accessibility::new(Rc::downgrade(&window), handle)?;
    let apps = Rc::new(Catalog::load());
    let notices = notices::Notices::new(&sys);
    let mut ui = ShellUi {
        headers: Vec::new(),
        revision: 0,
        painter,
        tiles: Tiles::default(),
        painted_scroll: 0,
        list_inset: 0,
        touch_inset: 0,
        trace: std::env::var_os("CHEETAH_TRACE_FRAMES").is_some(),
        memory: Default::default(),
        access,
        adapter,
        fields: None,
        bar,
        status,
        observed_status: None,
        atlas,
        actions,
        order: (0..apps.len()).collect(),
        locale,
        apps,
        icons: Default::default(),
        pins: config_file("home-apps")
            .and_then(|p| {
                read_pins(&p)
                    .inspect_err(
                        |e| tracing::warn!(path = %p.display(), "read home shortcuts: {e}"),
                    )
                    .ok()
            })
            .unwrap_or_default(),
        recent: Vec::new(),
        hidden: crate::applications::load(crate::applications::HIDDEN),
        notices,
    };
    ui.sort_apps();
    ui.configure();
    Ok(ui)
}

pub struct ShellUi {
    pub headers: Vec<crate::recents::Card>,
    pub revision: u64,
    painter: Rc<Painter>,
    tiles: Tiles,
    painted_scroll: i32,
    pub list_inset: i32,
    touch_inset: i32,
    trace: bool,
    memory: (crate::status::Gauge, crate::status::Gauge),
    pub access: crate::accessibility::Accessibility,
    pub atlas: Atlas,
    pub actions: Rc<RefCell<Vec<Action>>>,
    pub apps: Rc<Catalog>,
    order: Vec<usize>,
    pub(crate) locale: Language,
    icons: icons::Icons,
    pub pins: Vec<String>,
    recent: Vec<usize>,
    /// Applications that the drawer shows only to a search.
    pub hidden: std::collections::BTreeSet<String>,
    notices: notices::Notices,
    adapter: Rc<Adapter>,
    fields: Option<FieldPage>,
    pub bar: GestureBar,
    status: crate::status::Status,
    observed_status: Option<crate::status::Status>,
}
use crate::services::preferences::{PinChange, Pins, config_file, read_pins};
fn apply_status(bar: &GestureBar, status: &crate::status::Status, locale: Language) {
    bar.set_date(crate::language::day(locale, chrono::Local::now().date_naive()).into());
    bar.set_stacked_clock(status.clock.replace(':', "\n").into());
    bar.set_clock(status.clock.as_str().into());
    bar.set_capacity(status.battery);
    bar.set_charging(status.charging);
    bar.set_plugged(status.plugged);
    let link = status.wifi.clone().unwrap_or_default();
    bar.set_wifi(status.wifi.is_some());
    bar.set_wifi_bars(link.bars.into());
    bar.set_wifi_name(link.name.into());
    bar.set_internet(link.internet);
    bar.set_vpn(status.vpn);
}
impl ShellUi {
    /// Another list of installed applications. Tells whether it is another.
    pub fn set_installed(&mut self, apps: Vec<crate::launcher::App>) -> bool {
        let Some(next) = self.apps.replaced(apps) else {
            return false;
        };
        self.apps = Rc::new(next);
        self.order = self.apps.installed().collect();
        self.recent.retain(|&i| self.apps.has(crate::wm::AppKey(i)));
        self.headers.clear();
        self.notices.refresh();
        self.sort_apps();
        self.update_rows();
        self.update_page(self.bar.get_page());
        self.tiles.invalidate(&[Tile::Sprites, Tile::Drawer]);
        true
    }
    // Keep task indices stable when the translated app names change order.
    fn sort_apps(&mut self) {
        let settings = self.bar.get_settings_title();
        self.order
            .sort_by_cached_key(|&i| self.apps[i].title(self.locale, &settings).to_lowercase());
    }
    pub fn change_language(&mut self, choice: Language) -> Result<()> {
        self.locale = choice.apply(&self.bar)?;
        apply_status(&self.bar, &self.status, self.locale);
        self.bar.set_settings_error(SettingsError::None);
        self.headers.clear();
        self.notices.refresh();
        self.sort_apps();
        self.update_rows();
        self.update_page(0);
        Ok(())
    }
    pub fn animating(&self) -> bool {
        self.bar.window().has_active_animations()
    }
    pub fn reset_settings(&self) {
        let prefs = self.bar.global::<Preferences>();
        prefs.set_section(Section::Main);
        prefs.set_secret("".into());
        prefs.set_selected(Default::default());
    }
    pub fn access_event(&mut self, e: crate::accessibility::Event, locked: bool) {
        self.access.event(e, &self.adapter.window, locked);
    }
    pub fn refresh_memory(&mut self, memory: (crate::status::Gauge, crate::status::Gauge)) -> bool {
        if self.memory == memory {
            return false;
        }
        let (ram, swap) = memory;
        self.bar.set_ram_label(ram.label.as_str().into());
        self.bar.set_swap_label(swap.label.as_str().into());
        self.bar.set_ram_used(ram.fraction);
        self.bar.set_swap_used(swap.fraction);
        self.memory = (ram, swap);
        true
    }
    pub fn status(&self) -> &crate::status::Status {
        &self.status
    }
    pub fn refresh_status(&mut self, status: crate::status::Status) -> bool {
        if let Some(observed) = &mut self.observed_status {
            *observed = status;
            false
        } else {
            self.update_status(status)
        }
    }
    /// Only the standalone test socket can supply a simulated reading.
    pub fn test_status(&mut self, value: Option<crate::status::Status>) {
        if let Some(status) = value {
            self.observed_status
                .get_or_insert_with(|| self.status.clone());
            self.update_status(status);
        } else if let Some(latest) = self.observed_status.take() {
            self.update_status(latest);
        }
    }
    fn update_status(&mut self, status: crate::status::Status) -> bool {
        if self.status == status {
            return false;
        }
        if self.status.clock != status.clock {
            self.invalidate_sprites();
        }
        let power = |s: &crate::status::Status| (s.battery, s.charging, s.plugged);
        if power(&self.status) != power(&status) || self.status.wifi != status.wifi {
            self.invalidate_settings();
        }
        apply_status(&self.bar, &status, self.locale);
        self.status = status;
        self.tiles.invalidate(&[Tile::Status, Tile::Shade]);
        true
    }
    fn configure(&mut self) {
        let a = self.atlas;
        let logical = |n: i32| (n as f64 / a.scale) as f32;
        // With room for the strip of cards, however long it gets, and the
        // wallpaper beside it.
        self.adapter.size.set(PhysicalSize::new(
            a.width.max(3 * a.pw) as _,
            (a.height + a.with_settings(true).settings_height()) as _,
        ));
        self.adapter
            .window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: a.scale as f32,
            });
        self.adapter.window.dispatch_event(WindowEvent::Resized {
            size: self.adapter.size().to_logical(a.scale as f32),
        });
        self.bar.set_side_status(a.side_status);
        self.bar.set_page_w(logical(a.pw));
        self.bar.set_page_h(logical(a.ph));
        self.bar.set_page_y(logical(a.top));
        self.bar
            .global::<Preferences>()
            .set_overscan(logical(a.overscan()));
        self.bar.set_shade_x(logical(a.shade_x));
        self.bar.set_shade_y(logical(a.shade_y));
        self.bar.set_settings_x(logical(a.settings_x));
        self.bar.set_settings_y(logical(a.settings_y));
        self.bar.set_settings_open(a.settings_open);
        let wall = self.bar.global::<WallpaperUi>();
        wall.set_pixels_y(logical(a.height));
        wall.set_photo(a.photo);
        // 2.625 at the smaller panel mode needs its third decimal.
        let scale = format!("{:.3}", a.scale);
        let scale = scale.trim_end_matches('0').trim_end_matches('.');
        self.bar
            .global::<Preferences>()
            .set_resolution(format!("{} × {} px · {scale}×", a.pw, a.ph).into());
        self.bar.set_shelf_height(logical(a.shelf()));
        self.update_rows();
        self.update_page(self.bar.get_page());
    }
    pub fn update_page(&mut self, page: i32) {
        let width = self.bar.get_page_w();
        let height = self.bar.get_page_h();
        let columns = ((width - 32.) / 92.).floor().clamp(1., 9.) as usize;
        let grid_y = self.bar.get_shelf_height() + 114.;
        let rows = ((height - grid_y - 78.) / 85.).floor().clamp(1., 12.) as usize;
        let count = columns * rows;
        let q = self.bar.get_query().to_lowercase();
        let settings = self.bar.get_settings_title();
        let mut found: Vec<_> = self
            .order
            .iter()
            .filter(|&&i| !q.is_empty() || !self.hidden.contains(&self.apps[i].id))
            .filter_map(|&i| {
                let app = &self.apps[i];
                Some((app.found(&q, app.title(self.locale, &settings))?, i))
            })
            .collect();
        // Titles first, each group in the order of the alphabet.
        found.sort_by_key(|(rank, _)| *rank);
        let found: Vec<_> = found.into_iter().map(|(_, i)| i).collect();
        let pages = found.len().div_ceil(count).max(1);
        let page = page.clamp(0, pages as i32 - 1);
        let visible: Vec<_> = found
            .into_iter()
            .skip(page as usize * count)
            .take(count)
            .collect();
        let tiles = self.tiles(&visible);
        self.bar.set_apps(tiles);
        self.bar.set_page(page);
        self.bar.set_pages(pages as i32);
        self.bar.set_columns(columns as i32);
    }
    pub fn update_icons(&mut self, services: &crate::services::Services) -> bool {
        if !self.icons.poll(services) {
            return false;
        }
        self.headers.clear();
        self.update_rows();
        self.update_page(self.bar.get_page());
        self.notices.refresh();
        self.tiles.invalidate(&[Tile::Sprites, Tile::Drawer]);
        true
    }

    /// All applications as the drawer has them, by their titles.
    pub fn ordered(&self) -> Vec<usize> {
        self.order.clone()
    }
    pub fn update_drawer(&mut self) {
        self.update_rows();
        self.update_page(self.bar.get_page());
    }
    /// As with a tap on its tile, but it comes from the middle of the screen.
    pub fn open(&mut self, app: crate::wm::AppKey) {
        let tile = self.tile(app.0);
        let origin = crate::launcher::Origin::Card([0.5, 0.5]);
        self.actions.borrow_mut().push(Action::Launch(
            tile,
            origin,
            crate::launcher::Intent::Activate,
        ));
    }

    pub fn tile(&mut self, i: usize) -> AppTile {
        let app = &self.apps[i];
        let settings = self.bar.get_settings_title();
        let icon = if app.id == crate::launcher::SETTINGS_ID {
            self.bar.get_settings_icon()
        } else {
            app.icon
                .as_ref()
                .map(|name| self.icons.image(name))
                .unwrap_or_default()
        };
        AppTile {
            app_index: i as i32,
            title: app.title(self.locale, &settings).into(),
            initial: app
                .title(self.locale, &settings)
                .chars()
                .take(1)
                .collect::<String>()
                .into(),
            has_icon: icon.size().width > 0,
            icon,
            android: app.package.is_some(),
        }
    }
    fn tiles(&mut self, indices: &[usize]) -> slint::ModelRc<AppTile> {
        let tiles: Vec<_> = indices.iter().map(|&i| self.tile(i)).collect();
        Rc::new(slint::VecModel::from(tiles)).into()
    }
    fn installed(&self, id: &str) -> Option<usize> {
        self.apps.installed().find(|&i| self.apps[i].id == id)
    }
    fn update_rows(&mut self) {
        let pins: Vec<_> = self
            .pins
            .iter()
            .filter_map(|id| self.installed(id))
            .collect();
        let tiles = self.tiles(&pins);
        self.bar.set_shortcuts(tiles);
        // Prefer apps used this session, then familiar installed apps on a cold start.
        let mut suggestions = self.recent.clone();
        suggestions.retain(|&i| !self.hidden.contains(&self.apps[i].id));
        let defaults = [
            "firefox",
            "google-chrome",
            "org.gnome.Nautilus",
            "org.kde.dolphin",
            crate::launcher::SETTINGS_ID,
            "org.kde.kate",
        ];
        for i in defaults
            .iter()
            .filter_map(|id| self.installed(id))
            .chain(self.order.iter().copied())
        {
            if suggestions.len() >= 5 {
                break;
            }
            if !suggestions.contains(&i) && !self.hidden.contains(&self.apps[i].id) {
                suggestions.push(i);
            }
        }
        let tiles = self.tiles(&suggestions);
        self.bar.set_suggestions(tiles);
    }
    /// What a notification about a screenshot says.
    pub fn screenshot_words(&self) -> crate::screenshot::Words {
        let bar = &self.bar;
        crate::screenshot::Words {
            app: bar.get_shot_app().into(),
            saved: bar.get_shot_saved().into(),
            failed: bar.get_shot_failed().into(),
            open: bar.get_shot_open().into(),
            delete: bar.get_shot_delete().into(),
        }
    }
    /// The next search starts empty.
    pub fn leave_drawer(&mut self) {
        if !self.bar.get_query().is_empty() {
            self.bar.set_query("".into());
            self.update_page(0);
            self.tiles.invalidate(&[Tile::Drawer]);
        }
    }
    pub fn launched(&mut self, index: usize) {
        self.recent.retain(|i| *i != index);
        self.recent.insert(0, index);
        self.recent.truncate(5);
        self.bar.set_query("".into());
        self.update_rows();
        self.update_page(0);
    }
    pub fn set_pins(&mut self, pins: Pins) {
        self.pins = pins.ids;
        self.update_rows();
        self.bar.set_launch_notice(match pins.change {
            PinChange::Added => LaunchNotice::Added,
            PinChange::Removed => LaunchNotice::Removed,
            PinChange::Full => LaunchNotice::Full,
        });
    }
    /// The keys of the PIN on the cover. Slint paints them where `pin::Grid`
    /// looks for the finger.
    pub fn show_pin(&mut self, view: crate::pin::View) {
        use crate::pin::{Note, Title};
        let sys = self.bar.global::<SystemUi>();
        let a = self.atlas;
        let place = crate::pin::Place::new(f64::from(a.pw) / a.scale, f64::from(a.ph) / a.scale);
        sys.set_pad(PadView {
            open: view.open,
            left: place.left as f32,
            top: place.top as f32,
            key: place.key as f32,
            gap: place.gap as f32,
            title: match view.title {
                Title::Enter => PadTitle::Enter,
                Title::Old => PadTitle::Old,
                Title::New => PadTitle::New,
                Title::Repeat => PadTitle::Repeat,
            },
            note: match view.note {
                Note::None => PadNote::None,
                Note::Wrong => PadNote::Wrong,
                Note::Wait => PadNote::Wait,
                Note::Different => PadNote::Different,
                Note::Easy => PadNote::Easy,
                Note::Unavailable => PadNote::Unavailable,
            },
            time: format!("{}:{:02}", view.seconds / 60, view.seconds % 60).into(),
            typed: view.typed as i32,
            pressed: view.pressed.map_or(-1, |i| i as i32),
        });
        self.tiles.invalidate(&[Tile::Shade]);
    }
    /// The mark on the sensor, and the page of a new finger. `at` is the
    /// sensor on the cover's page, in pixels.
    pub fn show_finger(&mut self, view: crate::finger::View, at: crate::panel::Rect, scale: f64) {
        use crate::finger::{Mark, Why};
        let dp = |px: i32| (f64::from(px) / scale) as f32;
        self.bar.global::<SystemUi>().set_finger(FingerView {
            mark: match view.mark {
                Mark::None => FingerMark::None,
                Mark::Waits => FingerMark::Waits,
                Mark::Sees => FingerMark::Sees,
                Mark::Again => FingerMark::Again,
                Mark::No => FingerMark::No,
            },
            left: dp(at.loc.x),
            top: dp(at.loc.y),
            size: dp(at.size.w),
            adding: view.adding.is_some(),
            done: view
                .adding
                .filter(|a| a.of > 0)
                .map_or(0., |a| 1. - a.left as f32 / a.of as f32),
            tired: view.why == Some(Why::Tired),
            old: view.why == Some(Why::Old),
        });
        self.tiles.invalidate(&[Tile::Shade]);
    }
    pub fn invalidate_chrome(&mut self) {
        self.tiles
            .invalidate(&[Tile::Sprites, Tile::Drawer, Tile::Shade]);
    }
    /// The tiles of the shade, and the icons of the status bar that go with them.
    pub fn invalidate_shade(&mut self) {
        self.tiles.invalidate(&[Tile::Status, Tile::Shade]);
    }
    pub fn invalidate_sprites(&mut self) {
        self.tiles.invalidate(&[Tile::Sprites]);
    }
    /// Whether the texture of Settings shows what Slint would paint now. False
    /// if that is not known.
    pub fn settings_current(&self) -> bool {
        self.adapter.current.get() == Some(Tile::Settings)
    }
    pub fn invalidate_settings(&mut self) {
        self.tiles.invalidate(&[Tile::Settings]);
    }
    /// True if the page has another size now, and the picture behind it has to
    /// be cut again.
    pub fn resize(&mut self, mut a: Atlas) -> bool {
        let prefs = self.bar.global::<Preferences>();
        a.list = SettingsViewport::new(
            a.ph,
            a.scale,
            prefs.get_header_height(),
            prefs.get_bottom_inset(),
        );
        a.cards = self.atlas.cards;
        a.wallpaper = self.atlas.wallpaper;
        // It has been cut to the size of the page.
        a.photo = self.atlas.photo && (a.pw, a.ph) == (self.atlas.pw, self.atlas.ph);
        let old = self.atlas;
        if old == a {
            return false;
        }
        self.atlas = a;
        self.configure();
        if old.with_settings(false) != a.with_settings(false) {
            self.tiles.resize(a);
        }
        if !a.settings_open {
            self.tiles.release(Tile::Settings);
            self.list_inset = 0;
        } else {
            self.invalidate_settings();
        }
        old.photo && !a.photo
    }

    /// One of the drawn ones. Returns whether that is a change.
    pub fn draw_wallpaper(&mut self, drawn: i32) -> bool {
        let state = self.bar.global::<WallpaperUi>();
        if !self.atlas.photo && state.get_drawn() == drawn {
            return false;
        }
        state.set_drawn(drawn);
        state.set_pixels(Default::default());
        self.change_wallpaper(false);
        self.tiles.release(Tile::Wallpaper);
        true
    }

    /// `picture` has the size of the page.
    pub fn show_wallpaper(&mut self, picture: slint::Image) {
        let size = picture.size();
        if (size.width as i32, size.height as i32) != (self.atlas.pw, self.atlas.ph) {
            // For the page before it was turned. The next one is on its way.
            return;
        }
        self.bar.global::<WallpaperUi>().set_pixels(picture);
        self.tiles.invalidate(&[Tile::Wallpaper]);
        self.change_wallpaper(true);
    }

    fn change_wallpaper(&mut self, photo: bool) {
        self.atlas.photo = photo;
        self.atlas.wallpaper += 1;
        self.bar.global::<WallpaperUi>().set_photo(photo);
        self.invalidate_chrome();
    }

    pub fn scroll_px(&self) -> i32 {
        (self.bar.global::<Preferences>().get_scroll_y() as f64 * self.atlas.scale).round() as i32
    }
    pub fn list_offset(&self) -> i32 {
        self.list_inset + self.painted_scroll - self.scroll_px()
    }
    pub fn tap(&self, p: [f64; 2], layer: Layer, held: bool) {
        let a = self.atlas;
        let (x, y) = match layer {
            Layer::Recents => (0, 0),
            Layer::Shade => (a.shade_x, a.shade_y),
            Layer::Drawer => (0, a.top),
            Layer::Shortcuts => (0, (208. * a.scale).round() as i32),
        };
        let first = self.actions.borrow().len();
        let position = slint::LogicalPosition::new(
            ((x as f64 + p[0] * a.pw as f64) / a.scale) as f32,
            ((y as f64 + p[1] * a.ph as f64) / a.scale) as f32,
        );
        let button = slint::platform::PointerEventButton::Left;
        self.adapter
            .window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.adapter
            .window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        if held {
            for action in &mut self.actions.borrow_mut()[first..] {
                if let Action::Launch(tile, ..) = action {
                    *action = Action::Pin(tile.app_index as usize);
                }
            }
        }
    }
    pub fn settings_touch(
        &mut self,
        point: [f64; 2],
        phase: i_slint_core::input::TouchPhase,
        time: std::time::Instant,
    ) {
        let a = self.atlas;
        if !a.settings_open {
            return;
        }
        // Keep the content coordinate system for the entire contact,
        // including a drag that crosses the fixed header.
        if phase == i_slint_core::input::TouchPhase::Started {
            self.touch_inset =
                a.list
                    .offset(point[1] * f64::from(a.ph), self.list_inset, a.overscan());
        }
        let position = i_slint_core::lengths::LogicalPoint::new(
            ((f64::from(a.settings_x) + point[0] * f64::from(a.pw)) / a.scale) as f32,
            ((f64::from(a.settings_y) + point[1] * f64::from(a.ph) + f64::from(self.touch_inset))
                / a.scale) as f32,
        );
        // One contact owns Settings. Preserve original libinput sample timing
        // when a slow frame has batched several events in the event loop.
        let event_time = Some(i_slint_core::animations::current_tick() - time.elapsed());
        self.adapter.window.dispatch_event(WindowEvent::internal(
            i_slint_core::platform::InternalEvent::Touch {
                id: 0,
                position,
                phase,
                event_time,
                history: Default::default(),
            },
        ));
    }
    #[cfg(feature = "phone")]
    pub fn editor(&self) -> &crate::editor::Editor {
        &self.adapter.editor
    }
    /// A field that went away with its page does not say so.
    #[cfg(feature = "phone")]
    pub fn editing(&self) -> bool {
        self.adapter.editing.get() && self.focused().is_some()
    }
    /// A tap into a field since the last call.
    #[cfg(feature = "phone")]
    pub fn take_tapped(&self) -> bool {
        self.adapter.tapped.take()
    }
    fn focused(&self) -> Option<i_slint_core::items::ItemRc> {
        WindowInner::from_pub(&self.adapter.window)
            .focus_item
            .borrow()
            .upgrade()
    }
    /// Slint leaves the focus in a field that only the compositor hides. Take
    /// it back, or the next page types into the last one.
    pub fn show_fields(&mut self, page: Option<FieldPage>) {
        if std::mem::replace(&mut self.fields, page) != page
            && let Some(item) = self.focused()
        {
            WindowInner::from_pub(&self.adapter.window).set_focus_item(
                &item,
                false,
                i_slint_core::input::FocusReason::Programmatic,
            );
            // Without the caret.
            self.invalidate_chrome();
        }
    }
    pub fn search(&self) {
        self.bar.invoke_focus_search();
    }
    pub fn key(&self, text: String) {
        self.adapter.window.dispatch_event(WindowEvent::KeyPressed {
            text: text.as_str().into(),
        });
        self.adapter
            .window
            .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
    }
}

#[test]
fn settings_page_uses_one_pixel_boundary_for_scroll_touch_and_paint() {
    let list = SettingsViewport::new(700, 1.75, 43., 19.);
    assert_eq!(
        list.slices(700, 87, 100),
        [(0, 75, 0), (75, 667, 87), (667, 700, 100)]
    );
    for (y, offset) in [(74.99, 0), (75., 87), (666.99, 87), (667., 100)] {
        assert_eq!(list.offset(y, 87, 100), offset);
        assert_eq!(list.contains(y), offset == 87);
    }
    let small = SettingsViewport::new(20, 1.75, 43., 19.);
    assert_eq!(
        small.slices(20, 5, 0),
        [(0, 20, 0), (20, 20, 0), (20, 20, 0)]
    );
    assert!(!small.contains(20.));
}
