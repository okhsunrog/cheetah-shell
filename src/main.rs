mod backend;
mod capture;
mod gesture;
mod panel;
#[cfg(feature = "phone")]
mod phone;
mod scene;
mod server;
mod shell_ui;
mod status;

use anyhow::{Context, Result, anyhow, ensure};
use capture::Capture;
mod input;
mod launcher;
mod session;
mod settings;
mod sheet;
use input::Input;
use server::Server;
use smithay::{
    backend::{allocator::Fourcc, renderer::ExportMem},
    desktop::utils::{
        OutputPresentationFeedback, send_frames_surface_tree,
        take_presentation_feedback_surface_tree,
    },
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
    let forced_rotation = if args.peek().is_some_and(|s| s == "--rotation") {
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
    let native = args.peek().is_some_and(|s| s == "--drm");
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
    let mut backend = if native {
        #[cfg(feature = "phone")]
        {
            backend::Backend::Phone(Box::new(phone::Phone::open(&handle)?))
        }
        #[cfg(not(feature = "phone"))]
        anyhow::bail!("build with --features phone for the DRM backend");
    } else {
        backend::Backend::nested(attributes, &handle)?
    };
    let layout = |size: smithay::utils::Size<i32, smithay::utils::Physical>| {
        panel::Panel::new(
            size,
            forced_rotation.unwrap_or(if size.w > size.h {
                panel::Rotation::Right
            } else {
                panel::Rotation::Upright
            }),
        )
    };
    let initial = shell_ui::Atlas::new(&layout(backend.size()));
    let mut bar = shell_ui::render_bar(backend.renderer(), initial)?;
    let mut scene = scene::Scene::new(backend.renderer())?;
    let mut session = session::Session::default();
    let mut display = Display::<Server>::new()?;
    let mut dh = display.handle();
    let mut server = Server::new(&dh, backend.renderer())?;
    server.reload_edge_apps();
    if native {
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
    let configure_output = |size, refresh| {
        let mode = OutputMode { size, refresh };
        let old_mode = output.current_mode();
        output.change_current_state(
            Some(mode),
            None,
            Some(smithay::output::Scale::Fractional(
                layout(size).pixels_per_logical,
            )),
            None,
        );
        output.set_preferred(mode);
        if let Some(old) = old_mode.filter(|old| *old != mode) {
            output.delete_mode(old);
        }
    };
    server.configure_work_area(&layout(output_size));
    configure_output(output_size, backend.refresh());
    output.create_global::<Server>(&dh);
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

    for fd in [listener.as_fd(), display.as_fd()] {
        handle
            .insert_source(
                Generic::new(fd.try_clone_to_owned()?, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            )
            .map_err(|e| anyhow!(e.error))?;
    }
    let mut input = Input::new();
    let mut surfaces = Vec::new();
    let mut bench_frames = Vec::new();
    let mut previous_submit = None;
    let start = Instant::now();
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
        let timeout = if input.redraw && backend.ready() {
            Some(Duration::ZERO)
        } else if let Some(wait) = input.lift.timeout(Instant::now()) {
            Some(wait)
        } else {
            capture.as_ref().map(|_| Duration::from_secs(1))
        };
        let timeout = [
            timeout,
            input.shade.timeout(),
            input.drawer.timeout(),
            session.timeout(Instant::now()),
        ]
        .into_iter()
        .flatten()
        .min();
        let wait = next_status.saturating_duration_since(Instant::now());
        events.dispatch(Some(timeout.unwrap_or(wait).min(wait)), &mut input)?;
        for event in input.client_events.drain(..) {
            let event = match event {
                input::ClientPointer::Motion([x, y]) => {
                    input::ClientPointer::Motion([x, y / input.client_height])
                }
                other => other,
            };
            server.client_pointer(event, start.elapsed().as_millis() as u32);
        }
        if Instant::now() >= next_status {
            input.redraw |= server.reload_edge_apps();
            input.redraw |= bar.refresh(backend.renderer())?;
            next_status = Instant::now() + Duration::from_secs(5);
        }
        input.redraw |= input.drawer.tick(Instant::now());
        input.redraw |= input.shade.tick(Instant::now());
        input.redraw |=
            session.update(&mut bar, &mut input, &surfaces, &socket, backend.renderer())?;
        input.redraw |= input.lift.animate(Instant::now());
        if let Some(index) = input.lift.close_request.take()
            && let Some(surface) = surfaces.get(index)
        {
            server.request_close(surface);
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
        server.import_buffers(backend.renderer());
        display.flush_clients()?;
        let committed = std::mem::take(&mut server.dirty);
        if !committed && !input.redraw {
            continue;
        }
        if !backend.ready() {
            input.redraw = true;
            continue;
        }
        input.redraw = false;
        let size = backend.size();
        if size.w == 0 || size.h == 0 {
            continue;
        }
        if size != output_size {
            configure_output(size, backend.refresh());
            output_size = size;
        }
        let damage = Rectangle::from_size(size);
        let panel = layout(size);
        bar.resize(shell_ui::Atlas::new(&panel), backend.renderer())?;
        input.shelf_fraction = bar.atlas.shelf() as f64 / panel.app.size.h as f64;
        input.pins_top = bar.atlas.pins_top() as f64 / panel.app.size.h as f64;
        input.pins_height = (84. * bar.atlas.scale).round() / panel.app.size.h as f64;
        // Keep the gesture target generous independently of the visible ink.
        let half_target = (90. * panel.pixels_per_logical).round() as i32;
        input.handle_x = [size.w / 2 - half_target, size.w / 2 + half_target]
            .map(|x| f64::from(x - panel.app.loc.x) / f64::from(panel.app.size.w));
        input.handle_top = 1. - 34. * panel.pixels_per_logical / f64::from(panel.app.size.h);
        input.viewport = [
            panel.app.loc.x as f64 / size.w as f64,
            panel.app.loc.y as f64 / size.h as f64,
            panel.app.size.w as f64 / size.w as f64,
            panel.app.size.h as f64 / size.h as f64,
        ];
        server.configure_work_area(&panel);
        let mapped = server.surfaces();
        if mapped != surfaces {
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
                .min_by(|(a, _), (b, _)| {
                    ((*a as f64 - input.lift.row).abs())
                        .total_cmp(&(*b as f64 - input.lift.row).abs())
                });
            let shift = anchor.map_or(0., |(old, new)| new as f64 - old as f64);
            input.lift.reconcile(mapped.len(), shift);
            surfaces = mapped;
        }
        if session.focus_launch(&surfaces, &dh, &mut input, &mut bar) {
            bar.bar.set_launch_message("".into());
            bar.paint(backend.renderer())?;
        }
        let active = input.lift.active_index().and_then(|i| surfaces.get(i));
        input.client_height =
            f64::from(panel.client_height(active.is_some_and(server::edge_to_edge)))
                / f64::from(panel.app.size.h);
        server.activate(&dh, active, start.elapsed().as_millis() as u32);
        if bench && !surfaces.is_empty() {
            // Same fullscreen-to-overview trajectory on every run.
            input.lift.progress =
                0.5 - 0.5 * (bench_frames.len() as f64 * std::f64::consts::TAU / 120.).cos();
        }
        scene.transform = backend.transform();
        let (renderer, mut target) = backend.bind()?;
        let (visible, sync) = scene.draw(renderer, &mut target, &surfaces, &bar, &input, &panel)?;
        let mapping = if capture.is_some() && committed && !visible.is_empty() {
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
        for &idx in &visible {
            take_presentation_feedback_surface_tree(
                &surfaces[idx],
                &mut feedback,
                |_, _| Some(output.clone()),
                |_, _| {
                    smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::empty()
                },
            );
        }
        backend.submit(damage, sync, feedback, input.touch_time_us.take())?;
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
        if let (Some(c), Some(mapping)) = (&mut capture, mapping) {
            let first = c.first();
            c.record(
                backend.renderer(),
                &mapping,
                size,
                &panel,
                server::edge_to_edge(&surfaces[visible[0]]),
            )?;
            if first {
                input.lift.down(0.5, 0.98, Instant::now());
                input.lift.motion(0.5, 0.87, Instant::now());
            }
        }
        for index in visible {
            send_frames_surface_tree(&surfaces[index], &output, start.elapsed(), None, |_, _| {
                Some(output.clone())
            });
        }
        display.flush_clients()?;
        if capture.as_ref().is_some_and(Capture::done) {
            tracing::info!("frame check passed");
            break;
        }
    }
    Ok(())
}
