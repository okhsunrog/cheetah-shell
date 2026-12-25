//! Lifetime and ordering of the single-output compositor.
mod applications;
mod events;
mod frame;
mod helpers;
mod keyboard;
mod locker;
mod output;
mod probes;
mod rest;
mod submit;

use crate::{
    Options, backend, input, notifications, panel, presentation, render,
    scheduler::{FrameScheduler, Reason, Work},
    sensor,
    server::Server,
    session, settings, shell_ui, sleep,
    state::ShellState,
};
#[cfg(feature = "phone")]
use crate::{haptics, phone};
use anyhow::{Context, Result, anyhow, ensure};
use helpers::Helper;
use output::OutputState;
use slint::ComponentHandle as _;
use smithay::reexports::{
    calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
    wayland_server::{Display, ListeningSocket},
    winit::{dpi::PhysicalSize, window::Window},
};
use std::{
    ffi::OsString,
    os::fd::AsFd,
    process::Command,
    time::{Duration, Instant},
};

pub struct Compositor {
    // Drop children before their Wayland server, and GL resources before the backend.
    _helpers: Vec<Helper>,
    keyboard: Option<keyboard::Keyboard>,
    protocol_events: EventLoop<'static, Server>,
    listener: ListeningSocket,
    socket: OsString,
    display: Display<Server>,
    server: Server,
    shell: ShellState,
    session: session::Session,
    notices: notifications::Hub,
    media: crate::media::Media,
    screenshots: crate::screenshot::Screenshots,
    sleep: sleep::ManualSleep,
    idle_sleep: sleep::IdleSleep,
    low_battery: crate::low_battery::LowBattery,
    idle: crate::idle::Idle,
    /// The display may go dark by itself.
    resting: bool,
    accelerometer: Option<tokio::sync::watch::Sender<bool>>,
    shutdown: crate::power_menu::Shutdown,
    /// What the cover shows of it, and the page size that was painted for.
    pin_shown: (crate::pin::View, (i32, i32)),
    finger_shown: Option<(crate::finger::View, crate::panel::Rect, f64)>,
    locker: Option<locker::Locker>,
    #[cfg(feature = "phone")]
    feedback: Option<haptics::Haptics>,
    start: Instant,
    monitor: crate::monitor::Monitor,
    scheduler: FrameScheduler,
    frames: presentation::DisplayedScene,
    output: OutputState,
    probes: probes::Probes,
    record_input: Option<std::path::PathBuf>,
    composition: render::Composer,
    bar: shell_ui::ShellUi,
    backend: backend::Backend,
    services: crate::services::Services,
    events: EventLoop<'static, ShellState>,
}

impl Compositor {
    pub fn new(options: Options) -> Result<Self> {
        let Options {
            native,
            forced_rotation,
            fullscreen,
            bench,
            capture,
            command,
            playground,
            record_input,
            test_mode,
        } = options;
        let attributes = Window::default_attributes()
            .with_title("Cheetah Shell")
            .with_fullscreen((bench || fullscreen).then_some(
                smithay::reexports::winit::window::Fullscreen::Borderless(None),
            ))
            .with_inner_size(
                if matches!(
                    forced_rotation,
                    Some(panel::Rotation::Left | panel::Rotation::Right)
                ) {
                    PhysicalSize::new(891, 411)
                } else {
                    PhysicalSize::new(411, 891)
                },
            );
        let events = EventLoop::try_new()?;
        let handle = events.handle();
        let services = crate::services::Services::new(&handle)?;
        let locker = locker::Locker::new(native)?;
        if native {
            locker::follow_logind(&handle, &services)?;
        }
        let monitor = crate::monitor::Monitor::start(&handle, &services, native)?;
        let frames = presentation::DisplayedScene::default();
        let mut backend = if test_mode {
            backend::Backend::headless(matches!(
                forced_rotation,
                Some(panel::Rotation::Left | panel::Rotation::Right)
            ))?
        } else if native {
            #[cfg(feature = "phone")]
            {
                backend::Backend::Phone(Box::new(phone::Phone::open(
                    &handle,
                    frames.clone(),
                    &services,
                )?))
            }
            #[cfg(not(feature = "phone"))]
            anyhow::bail!("build with --features phone for the DRM backend");
        } else {
            backend::Backend::nested(attributes, &handle)?
        };
        let accelerometer = (native && forced_rotation.is_none())
            .then(|| sensor::listen(&handle, &services))
            .transpose()?;
        let rotation_mode = crate::display::RotationMode::load();
        let output = OutputState::new(&backend, native, forced_rotation, rotation_mode);
        let beside_camera = settings::load_side_bar();
        let panel = output.panel(beside_camera);
        let initial = shell_ui::Atlas::new(&panel);
        #[cfg_attr(not(feature = "phone"), allow(unused_mut))]
        let mut bar = shell_ui::render_bar(painter(&mut backend, initial)?, initial, &handle)?;
        bar.bar
            .global::<shell_ui::Preferences>()
            .set_screen(output.screen.clone());
        #[cfg(feature = "phone")]
        if let backend::Backend::Phone(phone) = &backend {
            output::offer_sizes(&bar.bar.global::<shell_ui::Preferences>(), phone);
        }
        let mut scheduler = FrameScheduler::default();
        scheduler.invalidate();
        #[cfg(feature = "phone")]
        if native {
            scheduler.cadence.panel_idles = phone::panel_idles();
        }

        let composition = match &mut backend {
            #[cfg(feature = "phone")]
            backend::Backend::Phone(phone) if phone.has_vulkan() => render::Composer::Vulkan(
                Box::new(crate::vulkan::Composition::new()),
                crate::vulkan::Shots::from_env(),
            ),
            backend => {
                let gles = backend.renderer().context("no renderer")?;
                render::Composer::Gles(Box::new(render::Composition::new(gles)?))
            }
        };
        let mut session = session::Session::new(beside_camera);
        // Another session leaves the Bluetooth of its computer alone.
        if native || std::env::var_os("CHEETAH_BLUETOOTH").is_some() {
            session.bluetooth.start(&services);
        }

        bar.bar.set_beside_camera(beside_camera);
        #[cfg(feature = "phone")]
        if native && let Err(e) = bar.warm(backend.renderer().map(|r| &*r)) {
            tracing::warn!(%e, "warm the interface");
        }
        let display = Display::<Server>::new()?;
        let dh = display.handle();
        let protocol_events = EventLoop::try_new()?;
        let scanout = match &backend {
            #[cfg(feature = "phone")]
            backend::Backend::Phone(phone) => Some(phone.scanout_formats()?),
            backend::Backend::Nested(_) | backend::Backend::Headless(_) => None,
        };
        let mut server = Server::new(
            &dh,
            backend.offer(),
            protocol_events.handle(),
            scanout,
            frames.clone(),
        )?;
        if let Some(path) = crate::services::preferences::config_file("edge-to-edge")
            && let Ok(rules) = crate::monitor::read_rules(&path)
        {
            server.set_edge_apps(rules);
        }
        let keyboard = keyboard::Keyboard::new(native, test_mode);
        #[cfg(feature = "phone")]
        if keyboard.is_some() {
            bar.editor().connect(server.editor_socket()?, &handle)?;
        }
        if native {
            server.enable_session_lock();
            smithay::wayland::presentation::PresentationState::new::<Server>(
                &dh,
                smithay::utils::Clock::<smithay::utils::Monotonic>::new().id() as u32,
            );
        }
        let listener = ListeningSocket::bind_auto("cheetah-shell", 0..32)?;
        let socket = listener
            .socket_name()
            .context("missing socket name")?
            .to_owned();
        tracing::info!(socket=?socket, "Wayland display ready");
        server.configure_work_area(&panel);
        output.publish(backend.refresh(), panel.pixels_per_logical);
        output.wayland.create_global::<Server>(&dh);
        server.output = Some(output.wayland.clone());
        let mut helpers = Vec::new();
        if native && let Some(paths) = std::env::var_os("CHEETAH_LAYER_CLIENTS") {
            for path in std::env::split_paths(&paths) {
                if !path.is_absolute() {
                    tracing::warn!(?path, "layer executable must be an absolute path");
                    continue;
                }
                match server.spawn_layer(path.as_os_str(), &socket) {
                    Ok(child) => helpers.push(Helper::watch(child, &handle)),
                    Err(e) => tracing::warn!(%e, ?path, "start layer client"),
                }
            }
        }
        if let Some((program, args)) = command.split_first() {
            let child = Command::new(program)
                .args(args)
                .env("WAYLAND_DISPLAY", &socket)
                .env_remove("WAYLAND_SOCKET")
                .spawn()
                .with_context(|| format!("launch {program:?}"))?;
            helpers.push(Helper::watch(child, &handle));
        }

        for fd in [listener.as_fd(), display.as_fd(), protocol_events.as_fd()] {
            handle
                .insert_source(
                    Generic::new(fd.try_clone_to_owned()?, Interest::READ, Mode::Level),
                    |_, _, _| Ok(PostAction::Continue),
                )
                .map_err(|e| anyhow!(e.error))?;
        }
        let wake_screen = !playground && settings::load_wake_screen(native);
        let mut shell = ShellState::new(wake_screen);
        if !playground || test_mode {
            shell.pin = crate::pin::Pin::load();
            shell.finger = crate::finger::Finger::load();
            if shell.pin.required() {
                shell.cover();
            }
        }
        shell.rotation_mode = rotation_mode;
        bar.bar
            .set_rotation_locked(rotation_mode != crate::display::RotationMode::Sensor);
        tracing::info!(?rotation_mode, "restored rotation preference");
        shell.frames = Some(frames.clone());
        shell.lock = server.lock.view();
        shell
            .apps
            .init(&mut shell.wm, bar.apps.clone(), native, playground);
        if playground {
            let mut session = input::Playground::new(Instant::now());
            if record_input.is_some() {
                session.arm();
            }
            shell.playground = Some(session);
            tracing::info!(
                "F1 Home · F2 Drawer · F3 Shade · F4 Overview · F5 App · F6 Pause/resume · F7 Step · F8 Slow/normal · F9 Overlay · F10 Parameter · F11/F12 −/+"
            );
        }
        bar.bar
            .global::<shell_ui::Preferences>()
            .set_wake_screen(wake_screen);
        let own_notices = native
            || ((!playground || test_mode) && std::env::var_os("CHEETAH_NOTIFICATIONS").is_some());
        let notices = notifications::Hub::new(&handle, &services, own_notices)?;
        let low_battery = crate::low_battery::LowBattery::new(&services, own_notices);
        let screenshots = crate::screenshot::Screenshots::new(&services, own_notices);
        // Another session leaves the players of its computer alone.
        let media = if native || std::env::var_os("CHEETAH_MEDIA").is_some() {
            crate::media::Media::start(&handle, &services)?
        } else {
            Default::default()
        };
        #[cfg(feature = "phone")]
        let feedback = native
            .then(|| haptics::Haptics::connect(&services))
            .flatten();

        let start = Instant::now();
        Ok(Self {
            _helpers: helpers,
            keyboard,
            events,
            services,
            protocol_events,
            listener,
            socket,
            display,
            server,
            shell,
            session,
            notices,
            media,
            screenshots,
            sleep: Default::default(),
            idle_sleep: Default::default(),
            low_battery,
            idle: Default::default(),
            resting: Self::rests(native),
            accelerometer,
            shutdown: Default::default(),
            pin_shown: Default::default(),
            finger_shown: None,
            #[cfg(feature = "phone")]
            feedback,
            start,
            monitor,
            locker,
            scheduler,
            frames,
            output,
            record_input,
            probes: probes::Probes::new(start, test_mode, bench, capture),
            composition,
            bar,
            backend,
        })
    }

    pub fn run(mut self) -> Result<()> {
        loop {
            self.probes.check_timeout(self.start)?;
            self.dispatch()?;
            self.update_shell();
            if self.shell.close {
                ensure!(
                    self.probes.capture.is_none(),
                    "host closed before the frame check completed"
                );
                break;
            }
            self.dispatch_clients()?;
            self.update_output()?;
            let now = Instant::now();
            if self.server.layout.timeout(now) == Some(Duration::ZERO) {
                self.scheduler.request(Reason::Layout);
            }
            match self.scheduler.work(now, self.backend.ready()) {
                Work::Idle => continue,
                Work::Callbacks => {
                    self.probes
                        .count(cheetah_shell::timing::Event::CallbackOnly);
                    if let Some(shown) = self.shell.shown() {
                        shown.send_callbacks(self.start.elapsed());
                    }
                }
                Work::Prepare(requests) => {
                    if let Some(frame) = self.prepare(requests)? {
                        self.submit(frame)?;
                    }
                }
            }
            // Also flush configures while a layout transaction holds the frame.
            self.display.flush_clients()?;
            if self.probes.done() {
                break;
            }
        }
        if let Some(path) = self.record_input {
            use std::os::unix::fs::OpenOptionsExt;
            let trace = self
                .shell
                .playground
                .as_mut()
                .unwrap()
                .stop(Instant::now())?;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            let mut writer = std::io::BufWriter::new(file);
            serde_json::to_writer(&mut writer, &trace)?;
            std::io::Write::flush(&mut writer)?;
            tracing::info!(?path, events = trace.samples.len(), "wrote input recording");
        }
        Ok(())
    }

    fn collect_requests(&mut self) {
        self.scheduler.collect(&mut self.shell.requests);
        self.scheduler.collect(&mut self.server.requests);
    }
}

fn painter(backend: &mut backend::Backend, atlas: shell_ui::Atlas) -> Result<shell_ui::Painter> {
    #[cfg(feature = "phone")]
    if let backend::Backend::Phone(phone) = backend
        && let Some(skia) = phone.take_skia()
    {
        return Ok(shell_ui::Painter::Skia(Box::new(skia)));
    }
    shell_ui::Painter::gles(backend.renderer().context("no renderer")?, atlas.stencil())
}
