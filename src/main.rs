mod capture;
mod gesture;
mod scene;
mod server;
mod shell_ui;

use anyhow::{Context, Result, anyhow, ensure};
use capture::Capture;
use gesture::Lift;
use server::Server;
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::context::GlAttributes,
        input::{
            AbsolutePositionEvent, ButtonState, InputEvent, PointerButtonEvent, TouchEvent,
            TouchSlot,
        },
        renderer::{ExportMem, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    desktop::utils::send_frames_surface_tree,
    output::{Output, PhysicalProperties, Subpixel},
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

struct Input {
    lift: Lift,
    pointer_y: f64,
    touch_slot: Option<TouchSlot>,
    redraw: bool,
    close: bool,
}
impl Input {
    fn handle(&mut self, event: WinitEvent) {
        let old = self.lift.progress;
        match event {
            WinitEvent::CloseRequested => self.close = true,
            WinitEvent::Focus(false) => {
                self.touch_slot = None;
                self.lift.cancel();
            }
            WinitEvent::Resized { .. } => {
                self.redraw = true;
            }
            WinitEvent::Redraw => self.redraw = true,
            WinitEvent::Input(InputEvent::TouchDown { event }) if self.touch_slot.is_none() => {
                self.touch_slot = Some(event.slot());
                self.lift.down(event.y_transformed(1));
            }
            WinitEvent::Input(InputEvent::TouchMotion { event })
                if Some(event.slot()) == self.touch_slot =>
            {
                self.lift.motion(event.y_transformed(1));
            }
            WinitEvent::Input(InputEvent::TouchUp { event })
                if Some(event.slot()) == self.touch_slot =>
            {
                self.touch_slot = None;
                self.lift.up(Instant::now());
            }
            WinitEvent::Input(InputEvent::TouchCancel { event })
                if Some(event.slot()) == self.touch_slot =>
            {
                self.touch_slot = None;
                self.lift.cancel();
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if self.touch_slot.is_none() =>
            {
                self.pointer_y = event.y_transformed(1);
                self.lift.motion(self.pointer_y);
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if self.touch_slot.is_none() && event.button_code() == 0x110 =>
            {
                match event.state() {
                    ButtonState::Pressed => self.lift.down(self.pointer_y),
                    ButtonState::Released => self.lift.up(Instant::now()),
                }
            }
            _ => {}
        }
        self.redraw |= self.lift.progress != old;
    }
}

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
        .with_inner_size(PhysicalSize::new(400, 800));
    let (mut backend, winit) = winit::init_from_attributes_with_gl_attr::<GlesRenderer>(
        attributes,
        GlAttributes {
            version: (3, 0),
            profile: None,
            debug: false,
            vsync: true,
        },
    )
    .map_err(|e| anyhow!("initialize nested backend: {e:?}"))?;
    let bar = shell_ui::render_bar(backend.renderer())?;
    let mut display = Display::<Server>::new()?;
    let mut dh = display.handle();
    let mut server = Server::new(&dh);
    let listener = ListeningSocket::bind_auto("cheetah-shell", 0..32)?;
    let socket = listener
        .socket_name()
        .context("missing socket name")?
        .to_owned();
    tracing::info!(socket=?socket, "nested display ready");
    let output = Output::new(
        "nested".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "nested".into(),
            model: "desktop".into(),
        },
    );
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

    let mut events = EventLoop::try_new()?;
    let handle = events.handle();
    handle
        .insert_source(winit, |event, _, input: &mut Input| input.handle(event))
        .map_err(|e| anyhow!(e.error))?;
    for fd in [listener.as_fd(), display.as_fd()] {
        handle
            .insert_source(
                Generic::new(fd.try_clone_to_owned()?, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            )
            .map_err(|e| anyhow!(e.error))?;
    }
    let mut input = Input {
        lift: Lift::default(),
        pointer_y: 0.,
        touch_slot: None,
        redraw: true,
        close: false,
    };
    let start = Instant::now();
    loop {
        if capture.is_some() {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "timed out waiting for animated frame-client"
            );
        }
        let timeout = if input.lift.settling() {
            Some(Duration::from_millis(8))
        } else if input.redraw {
            Some(Duration::ZERO)
        } else {
            capture.as_ref().map(|_| Duration::from_secs(1))
        };
        events.dispatch(timeout, &mut input)?;
        input.redraw |= input.lift.animate(Instant::now());
        if input.close {
            ensure!(
                capture.is_none(),
                "host closed before the frame check completed"
            );
            break;
        }
        server.accept(&listener, &mut dh)?;
        display.dispatch_clients(&mut server)?;
        display.flush_clients()?;
        let committed = std::mem::take(&mut server.dirty);
        if !committed && !input.redraw {
            continue;
        }
        input.redraw = false;
        let size = backend.window_size();
        if size.w == 0 || size.h == 0 {
            continue;
        }
        let damage = Rectangle::from_size(size);
        let surface = server.surface();
        let (renderer, mut target) = backend.bind()?;
        let client_visible = scene::draw(
            renderer,
            &mut target,
            size,
            surface.as_ref(),
            &bar,
            &input.lift,
        )?;
        let mapping = if capture.is_some() && committed && client_visible {
            Some(renderer.copy_framebuffer(
                &target,
                Rectangle::from_size((size.w, size.h).into()),
                Fourcc::Abgr8888,
            )?)
        } else {
            None
        };
        drop(target);
        backend.submit(Some(&[damage]))?;
        // Mapping a readback makes the EGL context surfaceless. Do it only
        // after submitting the window surface.
        if let (Some(c), Some(mapping)) = (&mut capture, mapping) {
            let first = c.first();
            c.record(backend.renderer(), &mapping, size)?;
            if first {
                input.lift.down(0.98);
                input.lift.motion(0.87);
            }
        }
        if let Some(surface) = surface {
            send_frames_surface_tree(&surface, &output, start.elapsed(), None, |_, _| {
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
