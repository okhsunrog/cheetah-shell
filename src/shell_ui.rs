use anyhow::{Result, anyhow, ensure};
use glow::HasContext;
use i_slint_renderer_femtovg::FemtoVGRendererExt;
use slint::{
    ComponentHandle, PhysicalSize,
    platform::{
        Platform, WindowAdapter, WindowEvent,
        femtovg_renderer::{FemtoVGRenderer, OpenGLInterface},
    },
};
use smithay::backend::renderer::Texture;
use smithay::backend::{
    allocator::dmabuf::Dmabuf,
    egl::{EGLContext, get_proc_address},
    renderer::gles::{GlesRenderer, GlesTexture},
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_void},
    num::NonZeroU32,
    rc::{Rc, Weak},
};

use crate::{input::Layer, lifecycle::Catalog, panel::Panel, settings::Toggle};
mod icons;
mod tiles;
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
        }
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
    fn stencil_height(self) -> i32 {
        self.top.max(self.with_settings(true).settings_height())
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
    ToggleQuiet,
    Card(crate::wm::TaskId, CardAction),
    Settings,
    LeaveSettings,
    Language(Language),
    Scan,
    Connect(String, String),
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
    Toggle(Toggle),
    Close,
}
slint::include_modules!();

type GlResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Target {
    context: Rc<EGLContext>,
    framebuffer: Cell<Option<NonZeroU32>>,
}

// The adapter lives on the compositor thread. EGL owns the procedure addresses.
unsafe impl OpenGLInterface for Target {
    fn ensure_current(&self) -> GlResult {
        unsafe {
            self.context.make_current()?;
        }
        Ok(())
    }
    fn swap_buffers(&self) -> GlResult {
        Ok(())
    }
    fn resize(&self, _: NonZeroU32, _: NonZeroU32) -> GlResult {
        Ok(())
    }
    fn get_proc_address(&self, name: &CStr) -> *const c_void {
        name.to_str()
            .map_or(std::ptr::null(), |s| unsafe { get_proc_address(s) })
    }
    fn take_framebuffer(&self) -> Option<NonZeroU32> {
        self.framebuffer.take()
    }
}

struct Adapter {
    size: Cell<PhysicalSize>,
    #[cfg(feature = "phone")]
    editor: crate::editor::Editor,
    #[cfg(feature = "phone")]
    editing: Cell<bool>,
    window: slint::Window,
    renderer: FemtoVGRenderer,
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
        &self.renderer
    }
}
#[cfg(feature = "phone")]
impl i_slint_core::window::WindowAdapterInternal for Adapter {
    fn input_method_request(&self, request: i_slint_core::window::InputMethodRequest) {
        use i_slint_core::window::InputMethodRequest::*;
        match request {
            Enable(p) | Update(p) => {
                self.editing.set(true);
                let password = p.input_type == i_slint_core::items::InputType::Password;
                self.editor.update(if password {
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
                });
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

/// Rasterize shell chrome into shared textures subsequently sampled by
/// Smithay. The two GL contexts isolate FemtoVG's state from the compositor.
pub fn render_bar(
    renderer: &GlesRenderer,
    atlas: Atlas,
    handle: &smithay::reexports::calloop::LoopHandle<'_, crate::state::ShellState>,
) -> Result<ShellUi> {
    let parent = renderer.egl_context();
    let context = Rc::new(EGLContext::new_shared(parent.display(), parent)?);
    unsafe {
        context.make_current()?;
    }
    let gl = unsafe { glow::Context::from_loader_function(|s| get_proc_address(s)) };
    // All GL names below belong to this current context. FemtoVG takes the
    // framebuffer; Smithay takes the color texture. GL retains the attached stencil.
    unsafe {
        tracing::info!(gpu = %gl.get_parameter_string(glow::RENDERER), "rendering Slint layer");
        let framebuffer = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
        let stencil = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(stencil));
        gl.renderbuffer_storage(
            glow::RENDERBUFFER,
            glow::STENCIL_INDEX8,
            atlas.width,
            atlas.stencil_height(),
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::STENCIL_ATTACHMENT,
            glow::RENDERBUFFER,
            Some(stencil),
        );
        // FemtoVG rebinds its screen target as needed during rendering.
        let target = Target {
            context: context.clone(),
            framebuffer: Cell::new(Some(framebuffer.0)),
        };
        let femto = FemtoVGRenderer::new(target)?;
        let adapter = Rc::new_cyclic(|weak: &Weak<Adapter>| Adapter {
            size: Cell::new(PhysicalSize::new(atlas.width as _, atlas.height as _)),
            window: slint::Window::new(weak.clone()),
            renderer: femto,
            #[cfg(feature = "phone")]
            editor: Default::default(),
            #[cfg(feature = "phone")]
            editing: Cell::new(false),
        });
        slint::platform::set_platform(Box::new(ShellPlatform(adapter.clone())))?;
        let bar = GestureBar::new()?;
        let locale = crate::language::load().apply(&bar)?;
        bar.show()?;
        let status = crate::status::Status::read();
        apply_status(&bar, &status);
        let actions = Rc::new(RefCell::new(Vec::new()));
        macro_rules! on {
            ($name:ident($($arg:ident),*) => $action:expr) => {{
                let queue = actions.clone();
                bar.$name(move |$($arg),*| queue.borrow_mut().push($action));
            }};
        }
        let sys = bar.global::<SystemUi>();
        let queue = actions.clone();
        use crate::notifications::{Action as NoticeAction, NoticeId};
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
        let queue = actions.clone();
        sys.on_toggle_quiet(move || queue.borrow_mut().push(Action::ToggleQuiet));
        let queue = actions.clone();
        sys.on_power_choice(move |row| {
            if let Some(choice) = crate::power_menu::Choice::ALL.get(row as usize) {
                queue.borrow_mut().push(Action::PowerMenu(*choice));
            }
        });
        on!(on_expand() => Action::Expand);
        on!(on_card_action(task, action) => Action::Card(crate::wm::TaskId(task), action));
        on!(on_search(_query) => Action::Search);
        on!(on_turn(n) => Action::Page(n));
        on!(on_launch(tile,x,y,size) => Action::Launch(tile, crate::launcher::Origin::Tile([x,y,size]), crate::launcher::Intent::Activate));
        on!(on_toggle_bar() => Action::ToggleBar);
        on!(on_toggle_rotation() => Action::Rotate);
        on!(on_toggle_wifi() => Action::Toggle(Toggle::Wifi));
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
        setting!(on_show() => Action::Settings);
        setting!(on_leave() => Action::LeaveSettings);
        setting!(on_choose_language(language) => Action::Language(language));
        setting!(on_scan() => Action::Scan);
        setting!(on_connect(key,password) => Action::Connect(key.to_string(), password.to_string()));
        setting!(on_set_volume(v) => Action::Toggle(Toggle::SetVolume(v.round() as u32)));
        setting!(on_output(key) => Action::Toggle(Toggle::Output(key.to_string())));
        let window: Rc<dyn WindowAdapter> = adapter.clone();
        let access = crate::accessibility::Accessibility::new(Rc::downgrade(&window), handle)?;
        let apps = Rc::new(Catalog::load());
        let mut ui = ShellUi {
            headers: Vec::new(),
            revision: 0,
            context,
            tiles: Tiles::default(),
            exporter: None,
            stencil_size: (atlas.width, atlas.stencil_height()),
            fences: {
                let v = gl.version();
                if v.is_embedded {
                    v.major >= 3
                } else {
                    (v.major, v.minor) >= (3, 2)
                }
            } && std::env::var_os("CHEETAH_SYNC_FINISH").is_none(),
            painted_scroll: 0,
            list_inset: 0,
            touch_inset: 0,
            trace: std::env::var_os("CHEETAH_TRACE_FRAMES").is_some(),
            memory: Default::default(),
            access,
            adapter,
            bar,
            gl,
            status,
            observed_status: None,
            atlas,
            framebuffer,
            stencil,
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
        };
        ui.sort_apps();
        ui.configure();
        Ok(ui)
    }
}

fn allocate(
    renderer: &GlesRenderer,
    gl: &glow::Context,
    width: i32,
    height: i32,
) -> Result<GlesTexture> {
    unsafe {
        let t = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for key in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, key, glow::LINEAR as i32);
        }
        Ok(GlesTexture::from_raw(
            renderer,
            Some(glow::RGBA8),
            false,
            t.0.get(),
            (width, height).into(),
        ))
    }
}

/// Allocates textures as DMA-BUFs on the GPU's own node, in a layout that GLES
/// renders and Vulkan samples. Neither API waits for the other on the CPU: the
/// kernel keeps the fences of a DMA-BUF.
pub struct Exporter(Box<dyn FnMut(i32, i32) -> Result<Dmabuf>>);

impl Exporter {
    pub fn new(allocate: impl FnMut(i32, i32) -> Result<Dmabuf> + 'static) -> Self {
        Self(Box::new(allocate))
    }
    fn allocate(&mut self, width: i32, height: i32) -> Result<Dmabuf> {
        (self.0)(width, height)
    }
}

pub struct ShellUi {
    pub headers: Vec<crate::recents::Card>,
    pub revision: u64,
    context: Rc<EGLContext>,
    tiles: Tiles,
    /// Memory for textures that a second graphics API samples.
    exporter: Option<Exporter>,
    stencil_size: (i32, i32),
    fences: bool,
    painted_scroll: i32,
    pub list_inset: i32,
    touch_inset: i32,
    trace: bool,
    memory: (crate::status::Gauge, crate::status::Gauge),
    pub access: crate::accessibility::Accessibility,
    pub atlas: Atlas,
    framebuffer: glow::NativeFramebuffer,
    stencil: glow::NativeRenderbuffer,
    pub actions: Rc<RefCell<Vec<Action>>>,
    pub apps: Rc<Catalog>,
    order: Vec<usize>,
    pub(crate) locale: Language,
    icons: icons::Icons,
    pub pins: Vec<String>,
    recent: Vec<usize>,
    adapter: Rc<Adapter>,
    pub bar: GestureBar,
    gl: glow::Context,
    status: crate::status::Status,
    observed_status: Option<crate::status::Status>,
}
use crate::services::preferences::{PinChange, Pins, config_file, read_pins};
fn apply_status(bar: &GestureBar, status: &crate::status::Status) {
    bar.set_date(chrono::Local::now().format("%d.%m.%Y").to_string().into());
    bar.set_stacked_clock(status.clock.replace(':', "\n").into());
    bar.set_clock(status.clock.as_str().into());
    bar.set_capacity(status.battery);
    bar.set_charging(status.charging);
    bar.set_wifi(status.wifi);
}
impl ShellUi {
    pub fn share_textures(&mut self, exporter: Exporter) {
        self.exporter = Some(exporter);
    }

    // Keep task indices stable when the translated app names change order.
    fn sort_apps(&mut self) {
        let settings = self.bar.get_settings_title();
        self.order
            .sort_by_cached_key(|&i| self.apps[i].title(self.locale, &settings).to_lowercase());
    }
    pub fn change_language(&mut self, choice: Language) -> Result<()> {
        self.locale = choice.apply(&self.bar)?;
        self.bar.set_settings_error(SettingsError::None);
        self.headers.clear();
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
    pub fn refresh_status(&mut self, status: crate::status::Status) -> bool {
        if let Some(observed) = &mut self.observed_status {
            *observed = status;
            false
        } else {
            self.update_status(status)
        }
    }
    /// Only the standalone test socket can supply a simulated reading.
    pub fn test_status(&mut self, value: Option<(String, i32)>) {
        if let Some((clock, battery)) = value {
            self.observed_status
                .get_or_insert_with(|| self.status.clone());
            self.update_status(crate::status::Status {
                clock,
                battery,
                charging: self.status.charging,
                wifi: self.status.wifi,
            });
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
        if self.status.battery != status.battery || self.status.charging != status.charging {
            self.invalidate_settings();
        }
        apply_status(&self.bar, &status);
        self.status = status;
        self.tiles.invalidate(&[Tile::Status, Tile::Shade]);
        true
    }
    fn configure(&mut self) {
        let a = self.atlas;
        let logical = |n: i32| (n as f64 / a.scale) as f32;
        self.adapter.size.set(PhysicalSize::new(
            a.width as _,
            (a.height + a.settings_height()) as _,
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
        let found: Vec<_> = self
            .order
            .iter()
            .copied()
            .filter(|&i| {
                self.apps[i]
                    .title(self.locale, &settings)
                    .to_lowercase()
                    .contains(&q)
            })
            .collect();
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
        self.tiles.invalidate(&[Tile::Sprites, Tile::Drawer]);
        true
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
        }
    }
    fn tiles(&mut self, indices: &[usize]) -> slint::ModelRc<AppTile> {
        let tiles: Vec<_> = indices.iter().map(|&i| self.tile(i)).collect();
        Rc::new(slint::VecModel::from(tiles)).into()
    }
    fn update_rows(&mut self) {
        let pins: Vec<_> = self
            .pins
            .iter()
            .filter_map(|id| self.apps.iter().position(|a| a.id == *id))
            .collect();
        let tiles = self.tiles(&pins);
        self.bar.set_shortcuts(tiles);
        // Prefer apps used this session, then familiar installed apps on a cold start.
        let mut suggestions = self.recent.clone();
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
            .filter_map(|id| self.apps.iter().position(|a| a.id == *id))
            .chain(self.order.iter().copied())
        {
            if suggestions.len() >= 5 {
                break;
            }
            if !suggestions.contains(&i) {
                suggestions.push(i);
            }
        }
        let tiles = self.tiles(&suggestions);
        self.bar.set_suggestions(tiles);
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
    pub fn invalidate_chrome(&mut self) {
        self.tiles
            .invalidate(&[Tile::Sprites, Tile::Drawer, Tile::Shade]);
    }
    pub fn invalidate_sprites(&mut self) {
        self.tiles.invalidate(&[Tile::Sprites]);
    }
    pub fn invalidate_notices(&mut self) {
        self.tiles
            .invalidate(&[Tile::Status, Tile::Shade, Tile::Sprites]);
    }
    pub fn invalidate_settings(&mut self) {
        self.tiles.invalidate(&[Tile::Settings]);
    }
    pub fn resize(&mut self, mut a: Atlas) {
        let prefs = self.bar.global::<Preferences>();
        a.list = SettingsViewport::new(
            a.ph,
            a.scale,
            prefs.get_header_height(),
            prefs.get_bottom_inset(),
        );
        let old = self.atlas;
        if old == a {
            return;
        }
        self.atlas = a;
        self.configure();
        if old.with_settings(false) != a.with_settings(false) {
            self.tiles.resize(a);
        }
        if !a.settings_open {
            self.tiles.release_settings();
            self.list_inset = 0;
        } else {
            self.invalidate_settings();
        }
    }

    // Always flush in the producing context. The receiving context waits
    // on the GPU and rebinds the shared texture before accessing it.
    fn handoff(&self, to: &EGLContext) -> Result<()> {
        unsafe {
            let fence = if self.fences {
                let fence = self
                    .gl
                    .fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)
                    .map_err(|e| anyhow!(e))?;
                self.gl.flush();
                Some(fence)
            } else {
                self.gl.finish();
                None
            };
            to.make_current()?;
            if let Some(fence) = fence {
                self.gl.wait_sync(fence, 0, glow::TIMEOUT_IGNORED);
                self.gl.delete_sync(fence);
            }
        }
        Ok(())
    }

    fn raster(&self, texture: &GlesTexture, left: i32, top: i32) -> Result<()> {
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(glow::NativeTexture(
                    NonZeroU32::new(texture.tex_id()).unwrap(),
                )),
                0,
            );
            ensure!(
                self.gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE,
                "incomplete Slint target"
            );
        }
        let outcome = self.adapter.renderer.render_transformed(
            0.,
            (-left as f32, -top as f32),
            PhysicalSize::new(texture.width(), texture.height()),
        )?;
        ensure!(
            matches!(outcome, i_slint_core::renderer::DrawOutcome::Success),
            "Slint skipped GL target"
        );
        Ok(())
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
    #[cfg(feature = "phone")]
    pub fn editing(&self) -> bool {
        self.adapter.editing.get()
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
