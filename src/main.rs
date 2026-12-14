mod accessibility;
mod backend;
mod battery;
mod capture;
mod control_path;
use input::control::Control;
mod display;
#[cfg(feature = "phone")]
mod dqe;
#[cfg(feature = "phone")]
mod editor;
mod gesture;
#[cfg(feature = "phone")]
mod haptics;
#[cfg(feature = "phone")]
mod kms;
#[cfg(feature = "phone")]
mod transaction;
use slint::ComponentHandle as _;
mod notifications;
mod panel;
#[cfg(feature = "phone")]
mod phone;
mod presentation;
mod protocols;
mod recents;
mod scene;
mod scheduler;
use scheduler::{FrameScheduler, Reason, Work};
mod sensor;
mod server;
mod shell_ui;
mod sleep;
mod snapshot;
mod status;

use anyhow::{Context, Result, anyhow, ensure};
use capture::Capture;
mod input;
mod language;
mod launcher;
mod layers;
mod lock;
mod session;
mod settings;
mod sheet;
#[cfg(test)]
mod touch_test;
mod wifi;
use input::Input;
use server::Server;
use smithay::{
    backend::{allocator::Fourcc, renderer::ExportMem},
    desktop::utils::{OutputPresentationFeedback, take_presentation_feedback_surface_tree},
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
        wayland_server::{Display, ListeningSocket},
        winit::{dpi::PhysicalSize, window::Window},
    },
    utils::Rectangle,
};
use std::{
    ffi::OsString,
    os::fd::AsFd,
    path::PathBuf,
    process::{Child, Command},
    time::{Duration, Instant},
};

struct Spawned(Option<Child>);
impl Drop for Spawned {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();
    let mut args = std::env::args_os().skip(1).peekable();
    let mut forced_rotation = if args.peek().is_some_and(|s| s == "--rotation") {
        args.next();
        Some(
            match args.next().and_then(|v| v.into_string().ok()).as_deref() {
                Some("0") => panel::Rotation::Upright,
                Some("90") => panel::Rotation::Right,
                Some("180") => panel::Rotation::Down,
                Some("270") => panel::Rotation::Left,
                _ => anyhow::bail!("--rotation requires 0, 90, 180 or 270 degrees clockwise"),
            },
        )
    } else {
        None
    };
    let test_mode = args.peek().is_some_and(|s| s == "--test-mode");
    let playground = test_mode || args.peek().is_some_and(|s| s == "--playground");
    if playground {
        args.next();
    }
    let native = args.peek().is_some_and(|s| s == "--drm");
    ensure!(
        !(native && playground),
        "playground requires the nested backend"
    );
    if native {
        args.next();
    }
    let fullscreen = args.peek().is_some_and(|s| s == "--fullscreen");
    if fullscreen {
        args.next();
    }
    let bench = args.peek().is_some_and(|s| s == "--bench");
    if bench {
        args.next();
    }
    let mut capture = if args.peek().is_some_and(|s| s == "--check") {
        args.next();
        let dir = PathBuf::from(
            args.next()
                .context("--check requires an artifact directory")?,
        );
        Some(Capture::new(&dir)?)
    } else {
        None
    };
    if args.peek().is_some_and(|s| s == "--") {
        args.next();
    }
    ensure!(
        !test_mode || (!bench && !fullscreen && capture.is_none()),
        "test mode uses its own output"
    );
    let command: Vec<OsString> = args.collect();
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
    let mut events = EventLoop::try_new()?;
    let handle = events.handle();
    let frames = presentation::DisplayedScene::default();
    let mut backend = if test_mode {
        backend::Backend::headless(matches!(
            forced_rotation,
            Some(panel::Rotation::Left | panel::Rotation::Right)
        ))?
    } else if native {
        #[cfg(feature = "phone")]
        {
            backend::Backend::Phone(Box::new(phone::Phone::open(&handle, frames.clone())?))
        }
        #[cfg(not(feature = "phone"))]
        anyhow::bail!("build with --features phone for the DRM backend");
    } else {
        backend::Backend::nested(attributes, &handle)?
    };
    if native && forced_rotation.is_none() {
        sensor::listen(&handle)?;
    }
    let display_transform = |rotation: panel::Rotation| {
        if native {
            rotation.transform()
        } else {
            smithay::utils::Transform::Normal
        }
    };
    let mut screen = display::load();
    let mut saved = screen.clone();
    let trace_frames = std::env::var_os("CHEETAH_TRACE_FRAMES").is_some();
    let density = std::cell::Cell::new(screen.density as f64 / 100.);
    let reduced = std::cell::Cell::new(screen.reduced == 1);
    let layout =
        |size: smithay::utils::Size<i32, smithay::utils::Physical>, rotation, beside_camera| {
            let mut panel = panel::Panel::scaled(
                display_transform(rotation).transform_size(size),
                rotation,
                beside_camera,
                density.get(),
            );
            panel.reduced_buffers = reduced.get();
            panel
        };
    let mut rotation = forced_rotation.unwrap_or(if backend.size().w > backend.size().h {
        panel::Rotation::Right
    } else {
        panel::Rotation::Upright
    });
    let beside_camera = settings::load_side_bar();
    let initial = shell_ui::Atlas::new(&layout(backend.size(), rotation, beside_camera));
    let mut bar = shell_ui::render_bar(backend.renderer(), initial, &handle)?;
    bar.bar
        .global::<shell_ui::Preferences>()
        .set_screen(screen.clone());
    let mut scheduler = FrameScheduler::default();
    scheduler.invalidate();
    let mut hour = display::current_hour();
    let mut scene = scene::Scene::new(backend.renderer())?;
    let mut session = session::Session::new(beside_camera);
    let mut sleep = sleep::ManualSleep::default();
    bar.bar.set_can_sleep(native);
    bar.bar.set_beside_camera(beside_camera);
    let mut display = Display::<Server>::new()?;
    let mut dh = display.handle();
    let mut protocol_events = EventLoop::try_new()?;
    let scanout = match &backend {
        #[cfg(feature = "phone")]
        backend::Backend::Phone(phone) => Some(phone.scanout_formats()?),
        backend::Backend::Nested(_) | backend::Backend::Headless(_) => None,
    };
    let mut server = Server::new(
        &dh,
        Some(backend.renderer()),
        protocol_events.handle(),
        scanout,
        frames.clone(),
    )?;
    server.reload_edge_apps();
    #[cfg(feature = "phone")]
    if native {
        bar.editor()
            .connect(server.editor_socket(&mut dh)?, &handle)?;
    }
    if native {
        server.lock_manager = Some(
            smithay::wayland::session_lock::SessionLockManagerState::new::<Server, _>(&dh, |_| {
                true
            }),
        );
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
    let output = Output::new(
        if native { "DSI-1" } else { "nested" }.into(),
        PhysicalProperties {
            size: if native { (71, 155) } else { (0, 0) }.into(),
            subpixel: Subpixel::Unknown,
            make: if native { "Google" } else { "nested" }.into(),
            model: if native { "Pixel 7 Pro" } else { "desktop" }.into(),
        },
    );
    let mut output_size = backend.size();
    let configure_output = |size, refresh, rotation| {
        let mode = OutputMode { size, refresh };
        let old_mode = output.current_mode();
        output.change_current_state(
            Some(mode),
            Some(display_transform(rotation)),
            Some(smithay::output::Scale::Fractional(
                layout(size, rotation, beside_camera).pixels_per_logical,
            )),
            None,
        );
        output.set_preferred(mode);
        if let Some(old) = old_mode.filter(|old| *old != mode) {
            output.delete_mode(old);
        }
    };
    server.configure_work_area(&layout(output_size, rotation, beside_camera));
    configure_output(output_size, backend.refresh(), rotation);
    output.create_global::<Server>(&dh);
    server.output = Some(output.clone());
    let _keyboard = Spawned(if native {
        match Command::new("squeekboard")
            .env("WAYLAND_DISPLAY", &socket)
            .env_remove("WAYLAND_SOCKET")
            .spawn()
        {
            Ok(child) => {
                server.keyboard_pid = Some(child.id() as i32);
                Some(child)
            }
            Err(e) => {
                tracing::warn!(%e, "start on-screen keyboard");
                None
            }
        }
    } else {
        None
    });
    let _child = Spawned(if let Some((program, args)) = command.split_first() {
        Some(
            Command::new(program)
                .args(args)
                .env("WAYLAND_DISPLAY", &socket)
                .env_remove("WAYLAND_SOCKET")
                .spawn()
                .with_context(|| format!("launch {program:?}"))?,
        )
    } else {
        None
    });

    for fd in [listener.as_fd(), display.as_fd(), protocol_events.as_fd()] {
        handle
            .insert_source(
                Generic::new(fd.try_clone_to_owned()?, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            )
            .map_err(|e| anyhow!(e.error))?;
    }
    let wake_screen = !playground && settings::load_wake_screen(native);
    let mut input = Input::new(wake_screen);
    if playground {
        input.playground = Some(input::Playground::new(Instant::now()));
        tracing::info!(
            "F1 Home · F2 Drawer · F3 Shade · F4 Overview · F5 App · F6 Pause/resume · F7 Step · F8 Slow/normal"
        );
    }
    bar.bar
        .global::<shell_ui::Preferences>()
        .set_wake_screen(wake_screen);
    let mut notices = notifications::Hub::new(
        &handle,
        native || (!playground && std::env::var_os("CHEETAH_NOTIFICATIONS").is_some()),
    )?;
    let mut covered = false;
    #[cfg(feature = "phone")]
    let mut feedback = native.then(haptics::Haptics::connect).flatten();
    let mut surfaces = Vec::new();
    let mut bench_frames = Vec::new();
    let mut previous_submit = None;
    let start = Instant::now();
    let mut control = None;
    let mut next_status = Instant::now() + Duration::from_secs(5);
    loop {
        if bench {
            ensure!(
                start.elapsed() < Duration::from_secs(90),
                "benchmark timed out waiting for live client frames"
            );
        }
        if capture.is_some() {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "timed out waiting for animated frame-client"
            );
        }
        #[cfg(feature = "phone")]
        if let backend::Backend::Phone(phone) = &backend {
            phone.flush_state()?;
        }
        let now = Instant::now();
        scheduler.collect(&mut input.requests);
        scheduler.collect(&mut server.requests);
        let timeout = [
            sleep.timeout(now, session.sleep_requested),
            #[cfg(feature = "phone")]
            match &backend {
                backend::Backend::Phone(phone) => phone.timeout(now),
                backend::Backend::Nested(_) | backend::Backend::Headless(_) => None,
            },
            backend.frame_wait(now),
            scheduler.timeout(
                now,
                backend.ready(),
                backend.refresh(),
                input.animating(&bar),
            ),
            input.hold_wait(now),
            capture.as_ref().map(|_| Duration::from_secs(1)),
            slint::platform::duration_until_next_timer_update(),
            notices.timeout(),
            input
                .volume_key
                .map(|(_, due, _)| due.saturating_duration_since(Instant::now())),
            input
                .volume_until
                .filter(|_| !input.audio_held())
                .map(|t| t.saturating_duration_since(Instant::now())),
            input
                .opening
                .as_ref()
                .filter(|o| o.waiting())
                .map(|o| o.deadline().saturating_duration_since(now)),
            if input.locked {
                None
            } else {
                session.timeout(Instant::now())
            },
        ]
        .into_iter()
        .flatten()
        .min();
        let wait = next_status.saturating_duration_since(Instant::now());
        events.dispatch(Some(timeout.unwrap_or(wait).min(wait)), &mut input)?;
        #[cfg(feature = "phone")]
        if let Some(timestamp) = input.presented.take() {
            scheduler.presented(timestamp);
        }
        if let Some(ctl) = &mut control {
            Control::dispatch(ctl, &mut input, &mut backend, &mut forced_rotation);
        }
        let power = std::mem::take(&mut input.power_toggle);
        let request = std::mem::take(&mut session.sleep_requested);
        let toggle = sleep.step(
            Instant::now(),
            native && request && !server.lock.held() && !input.covered,
            power,
            input.dark,
        );
        if bar.bar.get_sleep_failed() != sleep.failed() {
            bar.bar.set_sleep_failed(sleep.failed());
            bar.invalidate_chrome();
            scheduler.request(Reason::Shell);
        }
        if toggle {
            if !input.dark && !server.lock.held() {
                input.volume_until = None;
                input.cancel(Instant::now());
                input.events.clear();
                input.client_events.clear();
                input.shade = Default::default();
                input.cards = Default::default();
                server.clear_focus();
            }
            if server.lock.held() {
                input.cancel(Instant::now());
                input.client_events.clear();
                server.cancel_touch();
            }
            backend.toggle_power();
            frames.borrow_mut().invalidate();
            input.toggle_screen_power(server.lock.held());
            if sleep.failed() && !input.covered && !server.lock.held() {
                input.shade.open(Instant::now());
            }
            scheduler.invalidate();
        }
        server.lock.confirm_shown(frames.borrow().shown_id());
        input.repeat_volume(Instant::now());
        if covered != input.covered {
            covered = input.covered;
            bar.bar.global::<shell_ui::SystemUi>().set_covered(covered);
            bar.invalidate_chrome();
            scene.invalidate();
            scheduler.request(Reason::Shell);
        }
        if !input.audio_held() && input.volume_until.is_some_and(|t| Instant::now() >= t) {
            input.volume_until = None;
            scene.invalidate();
            scheduler.request(Reason::Shell);
        }
        protocol_events.dispatch(Duration::ZERO, &mut server)?;
        server.update_inhibitors();
        let activity = std::mem::take(&mut input.activity);
        if activity {
            server.notify_activity();
        }
        for e in input.access.drain(..) {
            bar.access_event(e, server.lock.held() || covered);
        }
        for event in input.client_events.drain(..) {
            if !covered || server.lock.held() {
                server.client_event(event, start.elapsed().as_millis() as u32);
            }
        }
        if Instant::now() >= next_status {
            hour = display::current_hour();
            server
                .activation
                .retain_tokens(|_, t| t.timestamp.elapsed().as_secs() < 10);
            if server.reload_edge_apps() {
                scheduler.request(Reason::Layout);
            }
            if bar.refresh(input.lift.in_overview()) {
                scheduler.request(Reason::Layout);
            }
            next_status = Instant::now() + Duration::from_secs(5);
        }
        let now = Instant::now();
        let animate = input.take_step()
            || backend.ready()
                && input.animating(&bar)
                && scheduler.sample_animation(now, backend.refresh());
        if animate {
            let now = input.motion_time(now);
            input.drawer.tick(now);
            input.shade.tick(now);
        }
        if covered {
            input.events.retain(|e| {
                matches!(
                    e,
                    input::ShellEvent::Volume(_)
                        | input::ShellEvent::VolumeTo(_)
                        | input::ShellEvent::Mute
                )
            });
            bar.actions.borrow_mut().clear();
        }
        if !server.lock.held()
            && session.update(
                &mut bar,
                &mut input,
                &surfaces,
                &socket,
                &mut server.activation,
            )
        {
            scheduler.request(Reason::Shell);
        }
        notices.update(&mut input, &mut bar);
        let now = Instant::now();
        if (animate || input.hold_wait(now) == Some(Duration::ZERO))
            && input.lift.animate(input.motion_time(now))
        {
            scheduler.request(Reason::Animation);
        }
        #[cfg(feature = "phone")]
        if let Some(h) = &mut feedback {
            h.update(&input);
        }

        if std::mem::take(&mut input.reload_edges) && server.reload_edge_apps() {
            scheduler.request(Reason::Layout);
        }
        if let Some(index) = input.lift.close_request.take() {
            if Some(index) == input.settings_index {
                input.settings_index = None;
                input.lift.reconcile(surfaces.len(), 0.);
                bar.reset_settings();
            } else if let Some(surface) = surfaces.get(index) {
                server.request_close(surface);
            }
        }
        if input.close {
            ensure!(
                capture.is_none(),
                "host closed before the frame check completed"
            );
            break;
        }
        server.accept(&listener, &mut dh)?;
        display.dispatch_clients(&mut server)?;
        if input.locked != server.lock.held() {
            bar.reset_settings();
            bar.invalidate_settings();
            input.opening = None;
            scene.invalidate();
            input.cancel(Instant::now());
            input.events.clear();
            input.client_events.clear();
            input.locked = server.lock.held();
            scheduler.request(Reason::Output);
        }
        server.import_buffers(backend.renderer());
        display.flush_clients()?;
        scheduler.collect(&mut input.requests);
        scheduler.collect(&mut server.requests);
        let prefs = bar.bar.global::<shell_ui::Preferences>();
        let mut next = prefs.get_screen();
        if let Some(value) = input.light.pending.take() {
            next.brightness = value;
            prefs.set_screen(next.clone());
        } else if !input.sliding() {
            input.light.value = (next.brightness as f64 - 1.) / 99.;
        }
        let rescaled = screen.density != next.density;
        if !playground && saved != next && !input.sliding() {
            if let Err(e) = settings::save_option("display", &display::encode(&next)) {
                tracing::warn!(%e,"save display preferences");
            }
            saved = next.clone();
        }
        if screen != next {
            if rescaled || screen.reduced != next.reduced || input.settings_active() {
                scheduler.request(Reason::Shell);
            }
            screen = next;
            density.set(screen.density as f64 / 100.);
            reduced.set(screen.reduced == 1);
        }
        let mut settings_changed = false;
        let was_night = prefs.get_night_active();
        let night = display::night(&screen, hour);
        if was_night != night {
            prefs.set_night_active(night);
            settings_changed = true;
        }
        #[cfg(feature = "phone")]
        if let backend::Backend::Phone(phone) = &mut backend {
            let hz = scheduler.refresh_target(
                Instant::now(),
                screen.hz,
                activity || input.touching() || input.animating(&bar),
            );
            phone.configure(&screen, hz, hour);
            // Only publish the confirmed refresh. A rate-only completion
            // leaves both the displayed snapshot and the framebuffer intact.
            let mode = phone.mode();
            if phone.ready()
                && output
                    .current_mode()
                    .is_some_and(|old| old.refresh != mode.refresh)
            {
                configure_output(output_size, mode.refresh, rotation);
                display.flush_clients()?;
            }
            if prefs.get_depth() != phone.depth {
                prefs.set_depth(phone.depth);
                settings_changed = true;
            }
            if prefs.get_calibrated() != phone.calibrated() {
                prefs.set_calibrated(phone.calibrated());
                settings_changed = true;
            }
        }
        if settings_changed {
            bar.invalidate_settings();
            if input.settings_index.is_some() {
                scheduler.request(Reason::Layout);
            }
        }
        if playground {
            match &backend {
                backend::Backend::Headless(_) => {}
                backend::Backend::Nested(nested) => input.update_title(nested.window()),
                #[cfg(feature = "phone")]
                backend::Backend::Phone(_) => unreachable!(),
            }
        }
        let mut requests = match scheduler.work(Instant::now(), backend.ready()) {
            Work::Idle => continue,
            Work::Callbacks => {
                if let Some(shown) = frames.borrow().shown() {
                    shown.send_callbacks(start.elapsed());
                    display.flush_clients()?;
                }
                continue;
            }
            Work::Prepare(requests) => requests,
        };
        let prepare_start = Instant::now();
        let committed = requests.has(Reason::Client);
        let size = backend.size();
        if size.w == 0 || size.h == 0 {
            continue;
        }
        let next_rotation = forced_rotation.unwrap_or(if native {
            if input.rotation_locked {
                rotation
            } else {
                input.orientation
            }
        } else if size.w > size.h {
            panel::Rotation::Right
        } else {
            panel::Rotation::Upright
        });
        if size != output_size
            || rotation != next_rotation
            || output
                .current_mode()
                .is_some_and(|m| m.refresh != backend.refresh())
            || rescaled
            || output.current_scale().fractional_scale()
                != layout(size, next_rotation, session.beside_camera).pixels_per_logical
        {
            if size != output_size || rotation != next_rotation || rescaled {
                input.cancel(input.motion_time(Instant::now()));
                server.cancel_touch();
                frames.borrow_mut().invalidate();
            }
            requests.request(Reason::Output);
            rotation = next_rotation;
            configure_output(size, backend.refresh(), rotation);
            smithay::desktop::layer_map_for_output(&output).arrange();

            output_size = size;
        }
        let damage = Rectangle::from_size(size);
        let mut panel = layout(size, rotation, session.beside_camera);
        layers::layout(&output, &mut panel, &mut input.layers);
        input.touch_transform = display_transform(rotation);
        let size = panel.output_size;
        bar.resize(shell_ui::Atlas::new(&panel).with_settings(input.settings_index.is_some()));
        input.configure_geometry(&panel, bar.atlas);
        let prefs = bar.bar.global::<shell_ui::Preferences>();
        input.light.settings_y = (prefs.get_section() == shell_ui::Section::Display)
            .then(|| 66. + f64::from(prefs.get_light_y() + prefs.get_scroll_y()));
        server.configure_work_area(&panel);
        if server.lock.held() {
            input.cards = Default::default();
            bar.access.update(&input, panel, bar.atlas, bar.list_inset);
            input.events.clear();
            let transform = display_transform(rotation).invert();
            let mode = backend.size();
            let snapshot =
                std::rc::Rc::new(snapshot::SceneSnapshot::lock(server.lock.surface(), &panel));
            let Some(id) = scheduler.begin(&frames, &snapshot, requests, true, backend.refresh())
            else {
                if scheduler.take_callbacks(Instant::now()) {
                    snapshot.send_callbacks(start.elapsed());
                }
                display.flush_clients()?;
                continue;
            };
            let (renderer, mut target, _) = backend.bind()?;
            let sync = lock::Lock::draw(
                &snapshot,
                renderer,
                &mut target,
                mode,
                transform,
                panel.pixels_per_logical,
            )?;
            drop(target);
            let mut feedback = OutputPresentationFeedback::new(&output);
            if let Some(surface) = server.lock.surface() {
                take_presentation_feedback_surface_tree(
                    surface,
                    &mut feedback,
                    |_, _| Some(output.clone()),
                    |_, _| {
                        smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::empty()
                    },
                );
            }
            if !backend.submit(id, &[damage], sync, feedback, input.touch_time_us.take())? {
                scheduler.invalidate();
                continue;
            }
            scheduler.submitted(prepare_start, Instant::now(), !native);
            snapshot.send_callbacks(start.elapsed());
            server.lock.submitted(id);
            display.flush_clients()?;
            continue;
        }
        let expanding = input
            .opening
            .as_ref()
            .is_some_and(launcher::Opening::expanding);
        let mapped = server.surfaces();
        // Keep the source workspace under the growing tile. Continue tracking
        // removals, but delay the first automatic fullscreen activation.
        if mapped != surfaces && !(expanding && surfaces.is_empty()) {
            input.cards = Default::default();
            for surface in surfaces.iter().filter(|s| !mapped.contains(s)) {
                output.leave(surface);
            }
            for surface in mapped.iter().filter(|s| !surfaces.contains(s)) {
                output.enter(surface);
            }
            // Keep the nearest surviving window under the finger when a client exits.
            let anchor = surfaces
                .iter()
                .enumerate()
                .filter_map(|(old, s)| {
                    let new = mapped.iter().position(|candidate| candidate == s)?;
                    Some((old, new))
                })
                .chain(input.settings_index.map(|old| (old, mapped.len())))
                .min_by(|(a, _), (b, _)| {
                    ((*a as f64 - input.lift.row).abs())
                        .total_cmp(&(*b as f64 - input.lift.row).abs())
                });
            let shift = anchor.map_or(0., |(old, new)| new as f64 - old as f64);
            input.settings_index = input.settings_index.map(|_| mapped.len());
            input.lift.reconcile(
                mapped.len() + usize::from(input.settings_index.is_some()),
                shift,
            );
            surfaces = mapped;
        }
        if !expanding && let Some(surface) = server.activation_target.as_ref() {
            if let Some(i) = surfaces.iter().position(|s| s == surface) {
                input.lift.open_app(i, input.motion_time(Instant::now()));
                input.drawer = Default::default();
                server.activation_target = None;
            } else if !smithay::reexports::wayland_server::Resource::is_alive(surface) {
                server.activation_target = None;
            }
        }
        if session.focus_launch(&surfaces, &dh, &mut input, &mut bar) {
            bar.bar.set_launch_notice(shell_ui::LaunchNotice::None);
            bar.invalidate_chrome();
        }
        if recents::update(&mut input, &mut bar, &surfaces, &panel) {
            bar.invalidate_chrome();
        }
        let active = input
            .lift
            .active_index()
            .and_then(|i| surfaces.get(i))
            .filter(|_| !covered);
        input.client_height =
            f64::from(panel.client_height(active.is_some_and(server::edge_to_edge)))
                / f64::from(panel.app.size.h);
        #[cfg(feature = "phone")]
        let editing = native
            && !covered
            && bar.editing()
            && (input.drawer.position >= 0.99 || input.settings_active())
            && input.shade.position == 0.;
        #[cfg(not(feature = "phone"))]
        let editing = false;
        server.activate(&dh, active, editing, start.elapsed().as_millis() as u32);
        if bench && !surfaces.is_empty() {
            // Same fullscreen-to-overview trajectory on every run.
            input.lift.progress =
                0.5 - 0.5 * (bench_frames.len() as f64 * std::f64::consts::TAU / 120.).cos();
        }
        scene.transform = if native {
            display_transform(rotation).invert()
        } else {
            backend.transform()
        };
        let immersive = active.is_some_and(|s| server.fullscreen.contains(s))
            && input.opening.is_none()
            && input.shade.position == 0.
            && input.drawer.position == 0.;
        input.immersive = immersive;
        // Leave hidden chrome pending while an immersive client owns the screen.
        if !immersive || input.overlays() {
            let revision = bar.revision;
            bar.paint_pending(backend.renderer())?;
            if bar.revision != revision {
                requests.request(Reason::Shell);
            }
        }
        bar.access.update(&input, panel, bar.atlas, bar.list_inset);
        let scene_panel = if immersive { panel.fullscreen() } else { panel };
        let snapshot = std::rc::Rc::new(snapshot::SceneSnapshot::build(
            &input,
            &scene_panel,
            &surfaces,
            &server.dialogs,
            &output,
        ));
        let Some(id) = scheduler.begin(&frames, &snapshot, requests, false, backend.refresh())
        else {
            if scheduler.take_callbacks(Instant::now()) {
                snapshot.send_callbacks(start.elapsed());
            }
            display.flush_clients()?;
            continue;
        };
        #[cfg(feature = "phone")]
        if immersive
            && !input.overlays()
            && rotation == panel::Rotation::Upright
            && !bench
            && capture.is_none()
            && let (Some(root), backend::Backend::Phone(phone)) =
                (snapshot.scanout_candidate(), &mut backend)
            && phone.try_scanout(id, root, &output, input.touch_time_us)
        {
            scene.invalidate();
            input.touch_time_us = None;
            scheduler.submitted(prepare_start, Instant::now(), false);
            snapshot.send_callbacks(start.elapsed());
            display.flush_clients()?;
            continue;
        }
        let submit_start = Instant::now();
        let (renderer, mut target, age) = backend.bind()?;
        scene.age = age;
        let visible = &snapshot.windows;
        let sync = scene.draw(renderer, &mut target, &snapshot, &bar, &input, &scene_panel)?;
        let mapping = if control.as_ref().is_some_and(Control::capture)
            || (capture.is_some() && committed && !visible.is_empty())
        {
            Some(renderer.copy_framebuffer(
                &target,
                Rectangle::from_size((size.w, size.h).into()),
                Fourcc::Abgr8888,
            )?)
        } else {
            None
        };
        drop(target);
        let mut feedback = OutputPresentationFeedback::new(&output);
        for tree in snapshot.trees() {
            take_presentation_feedback_surface_tree(
                tree,
                &mut feedback,
                |_, _| Some(output.clone()),
                |_, _| {
                    smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::empty()
                },
            );
        }
        let damage = if native && rotation != panel::Rotation::Upright {
            std::slice::from_ref(&damage)
        } else {
            &scene.damage
        };
        if !backend.submit(id, damage, sync, feedback, input.touch_time_us.take())? {
            scene.invalidate();
            scheduler.invalidate();
            continue;
        }
        scheduler.submitted(prepare_start, Instant::now(), !native);
        if !native {
            // Nested submission is the best available estimate of host presentation.
            assert!(frames.borrow_mut().complete(id));
            server.update_inhibitors();
        }
        if trace_frames {
            tracing::info!(
                submit_us = submit_start.elapsed().as_micros() as u64,
                "scene submitted"
            );
        }
        if bench && committed && !visible.is_empty() {
            let now = Instant::now();
            if let Some(last) = previous_submit.replace(now) {
                bench_frames.push(now.duration_since(last).as_micros());
            }
            if bench_frames.len() == 360 {
                println!(
                    "nested_size={}x{} submit_intervals_us={:?}",
                    size.w,
                    size.h,
                    &bench_frames[120..]
                );
                break;
            }
        }
        // Mapping a readback makes the EGL context surfaceless. Do it only
        // after submitting the window surface.
        if let Some(ctl) = &mut control {
            let pixels = mapping
                .as_ref()
                .map(|m| capture::read_pixels(backend.renderer(), m, size.w))
                .transpose()?;
            ctl.finish(&input, &server, rotation, pixels);
        } else if let (Some(c), Some(mapping)) = (&mut capture, mapping) {
            let first = c.first();
            c.record(
                backend.renderer(),
                &mapping,
                size,
                &panel,
                server::edge_to_edge(&visible[0].root),
            )?;
            if first {
                input.lift.down(0.5, 0.98, input.height_dp, Instant::now());
                // Hold at the detent. A slow PNG readback can otherwise span
                // the hold timer and change geometry between the two frames.
                let y = 0.98 - (1. - input.lift.card_scale() + input.lift.shelf) * 0.5;
                input.lift.motion(0.5, y, Instant::now());
            }
        }
        snapshot.send_callbacks(start.elapsed());
        display.flush_clients()?;
        if test_mode && control.is_none() {
            control = Some(Control::listen(
                &handle,
                start,
                socket.to_string_lossy().into_owned(),
            )?);
        }
        if capture.as_ref().is_some_and(Capture::done) {
            tracing::info!("frame check passed");
            break;
        }
    }
    Ok(())
}
