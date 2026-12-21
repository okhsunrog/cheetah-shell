//! A real SHM xdg_toplevel. It alternates immutable buffers only after the
//! compositor grants a frame callback, so a frozen overview is observable.
//! Use --static for a stationary app or --levels for a fullscreen grid.
use std::{fs::File, io::Write, os::fd::AsFd};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device_manager, wl_registry, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};

// Six columns of square patches fill the 6:13 panel in either of its
// modes. Leave black and reference greys in the same scene so a camera can
// sample them together.
fn patch(col: usize, row: usize) -> u32 {
    const LEVELS: [u32; 26] = [
        0, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 60, 64, 72, 80, 88, 96, 104, 112,
        128, 144, 160, 192,
    ];
    const COLORS: [u32; 13] = [
        0x235c72, 0x102030, 0x804040, 0x408040, 0x404080, 0x808040, 0x804080, 0x408080, 0x202040,
        0x402020, 0x204020, 0xcccccc, 0xffffff,
    ];
    let grey = |i: usize| LEVELS[i] * 0x010101;
    [
        0x080808,
        grey(row),
        grey(row + 13),
        COLORS[row],
        0x606060,
        0x181818,
    ][col]
}

fn levels_buffer(
    shm: &wl_shm::WlShm,
    q: &QueueHandle<Client>,
) -> anyhow::Result<wl_buffer::WlBuffer> {
    let mut file = tempfile::tempfile()?;
    // The viewporter maps this 6:13 buffer to the fullscreen configure.
    let mut pixels = Vec::with_capacity(432 * 936 * 4);
    for y in 0..936 {
        for x in 0..432 {
            pixels.extend_from_slice(&patch(x / 72, y / 72).to_ne_bytes());
        }
    }
    file.write_all(&pixels)?;
    let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, q, ());
    let buffer = pool.create_buffer(0, 432, 936, 432 * 4, wl_shm::Format::Xrgb8888, q, ());
    pool.destroy();
    Ok(buffer)
}

struct Window {
    viewport: wp_viewport::WpViewport,
    role: xdg_surface::XdgSurface,
    surface: wl_surface::WlSurface,
    buffers: Vec<wl_buffer::WlBuffer>,
    frame: usize,
}
struct Client {
    still: bool,
    callback_only: bool,
    stall_resize: bool,
    done: bool,
    windows: Vec<Option<Window>>,
    #[cfg(feature = "phone")]
    direct: Option<scanout::Direct>,
}
delegate_noop!(Client: ignore XdgActivationV1);

// The private Sway output may report zero. GTK clients calculate frame
// intervals from the rate advertised by the nested compositor.
struct CheckOutput;
impl Dispatch<wayland_client::protocol::wl_output::WlOutput, CheckOutput> for Client {
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_output::WlOutput,
        event: wayland_client::protocol::wl_output::Event,
        _: &CheckOutput,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::{WEnum, protocol::wl_output};
        if let wl_output::Event::Mode {
            flags: WEnum::Value(flags),
            refresh,
            ..
        } = event
            && flags.contains(wl_output::Mode::Current)
        {
            assert!(refresh > 0, "nested output advertised an unknown refresh");
            println!("output refresh {refresh}");
        }
    }
}
impl Client {
    fn draw(&mut self, index: usize, q: &QueueHandle<Self>) {
        let Some(window) = &mut self.windows[index] else {
            return;
        };
        if !self.callback_only || window.frame == 0 {
            window.surface.attach(
                Some(&window.buffers[window.frame % window.buffers.len()]),
                0,
                0,
            );
            window.surface.damage(0, 0, i32::MAX, i32::MAX);
        } else if window.frame == 1 {
            eprintln!("callback-only start");
        } else if window.frame == 13 {
            self.done = true;
            return;
        }
        if !self.still {
            window.surface.frame(q, index);
        }
        window.surface.commit();
        window.frame += 1;
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wp_viewport::WpViewport);
delegate_noop!(Client: ignore wp_viewporter::WpViewporter);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, usize> for Client {
    fn event(
        s: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(window) = &s.windows[*index]
        {
            if s.stall_resize && window.frame > 0 {
                return;
            }
            surface.ack_configure(serial);
            if window.frame == 0 {
                s.draw(*index, q);
            } else {
                window.surface.commit();
            }
        }
    }
}
impl Dispatch<wl_callback::WlCallback, usize> for Client {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        index: &usize,
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if s.callback_only && s.windows.len() == 2 {
            // The first task stays in front. Alternate real damage on the
            // off-screen task with the visible task's callback-only commits.
            assert_eq!(*index, 0, "hidden surface received a frame callback");
            if let Some(hidden) = &mut s.windows[1] {
                hidden.surface.attach(
                    Some(&hidden.buffers[hidden.frame % hidden.buffers.len()]),
                    0,
                    0,
                );
                hidden.surface.damage(0, 0, i32::MAX, i32::MAX);
                hidden.surface.commit();
                hidden.frame += 1;
            }
        }
        s.draw(*index, q);
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, usize> for Client {
    fn event(
        s: &mut Self,
        top: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
            && let Some(w) = &s.windows[*index]
        {
            w.viewport.set_destination(width, height);
        }
        if let xdg_toplevel::Event::Close = event
            && let Some(window) = s.windows[*index].take()
        {
            top.destroy();
            window.role.destroy();
            window.surface.destroy();
            for buffer in window.buffers {
                buffer.destroy();
            }
        }
    }
}
#[cfg(feature = "phone")]
mod scanout {
    use super::*;
    use smithay::reexports::gbm::{BufferObjectFlags, Device, Format, Modifier};
    use wayland_client::{WEnum, protocol::wl_output};
    use wayland_protocols::wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{Flags, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    };
    delegate_noop!(Client: ignore ZwpLinuxDmabufV1);
    delegate_noop!(Client: ignore ZwpLinuxBufferParamsV1);

    /// The primary plane takes a buffer of exactly the panel mode. Follow
    /// wl_output so the same window stays direct across a resolution switch.
    pub(super) struct Direct {
        api: ZwpLinuxDmabufV1,
        gpu: Device<File>,
        _output: wl_output::WlOutput,
        mode: Option<(i32, i32)>,
    }

    impl Direct {
        pub(super) fn new(
            globals: &wayland_client::globals::GlobalList,
            q: &QueueHandle<Client>,
        ) -> anyhow::Result<Self> {
            let path = std::env::var_os("CHEETAH_DRM_DEVICE").unwrap_or_else(|| {
                "/dev/dri/by-path/platform-1c240000.display-controller-card".into()
            });
            Ok(Self {
                api: globals.bind(q, 3..=4, ())?,
                gpu: Device::new(File::options().read(true).write(true).open(path)?)?,
                _output: globals.bind(q, 1..=4, ())?,
                mode: None,
            })
        }

        pub(super) fn buffer(
            &self,
            q: &QueueHandle<Client>,
        ) -> anyhow::Result<wl_buffer::WlBuffer> {
            let (width, height) = self.mode.ok_or_else(|| anyhow::anyhow!("no output mode"))?;
            let mut bo = self.gpu.create_buffer_object_with_modifiers2::<()>(
                width as u32,
                height as u32,
                Format::Xrgb8888,
                [Modifier::Linear].into_iter(),
                BufferObjectFlags::RENDERING | BufferObjectFlags::SCANOUT,
            )?;
            bo.map_mut(0, 0, width as u32, height as u32, |m| {
                let stride = m.stride() as usize;
                for (y, row) in m.buffer_mut().chunks_mut(stride).enumerate() {
                    for pixel in row.as_chunks_mut::<4>().0 {
                        pixel.copy_from_slice(if y < height as usize / 2 {
                            &[0x38, 0x86, 0xe9, 0xff]
                        } else {
                            &[0xaf, 0x51, 0x28, 0xff]
                        });
                    }
                }
            })?;
            let params = self.api.create_params(q, ());
            let fd = bo.fd()?;
            params.add(fd.as_fd(), 0, bo.offset(0), bo.stride(), 0, 0);
            let wl = params.create_immed(
                width,
                height,
                Format::Xrgb8888 as u32,
                Flags::empty(),
                q,
                (),
            );
            params.destroy();
            Ok(wl)
        }
    }

    impl Dispatch<wl_output::WlOutput, ()> for Client {
        fn event(
            s: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            _: &(),
            _: &Connection,
            q: &QueueHandle<Self>,
        ) {
            let wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } = event
            else {
                return;
            };
            let Some(direct) = &mut s.direct else { return };
            if !flags.contains(wl_output::Mode::Current)
                || direct.mode.replace((width, height)) == Some((width, height))
            {
                return;
            }
            // The next frame callback attaches the buffer for the new mode.
            for window in s.windows.iter_mut().flatten() {
                match direct.buffer(q) {
                    Ok(buffer) => {
                        for old in std::mem::replace(&mut window.buffers, vec![buffer]) {
                            old.destroy();
                        }
                    }
                    Err(e) => eprintln!("allocate {width}x{height} scanout buffer: {e}"),
                }
            }
        }
    }
}

/// Private session fixture. Its desktop entry deliberately has a different
/// name from the Wayland app_id. Do not export a service on a user's bus.
fn wait_for_activation() -> anyhow::Result<()> {
    use std::{collections::HashMap, sync::mpsc};
    use zbus::zvariant::OwnedValue;
    anyhow::ensure!(std::env::var_os("CHEETAH_PRIVATE_TEST_BUS").is_some());
    struct Application(mpsc::Sender<()>);
    #[zbus::interface(name = "org.freedesktop.Application")]
    impl Application {
        fn activate(&self, data: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
            let token = data
                .get("activation-token")
                .and_then(|v| <&str>::try_from(v).ok());
            if token.is_none_or(str::is_empty) {
                return Err(zbus::fdo::Error::InvalidArgs(
                    "missing activation-token".into(),
                ));
            }
            println!("received activation");
            let _ = self.0.send(());
            Ok(())
        }
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let _bus = zbus::connection::Builder::session()
                    .unwrap()
                    .name("org.cheetah.Probe")
                    .unwrap()
                    .serve_at("/org/cheetah/Probe", Application(tx))
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                std::future::pending::<()>().await;
            });
    });
    rx.recv_timeout(std::time::Duration::from_secs(10))?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let dbus = std::env::args().any(|arg| arg == "--dbus");
    if dbus {
        wait_for_activation()?;
    }
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Client>(&conn)?;
    let q = queue.handle();
    if dbus {
        let _: wayland_client::protocol::wl_output::WlOutput =
            globals.bind(&q, 1..=1, CheckOutput)?;
    }
    let compositor: wl_compositor::WlCompositor = globals.bind(&q, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&q, 1..=1, ())?;
    // GTK requires this global before it will create any Wayland windows.
    let _: wl_data_device_manager::WlDataDeviceManager = globals.bind(&q, 1..=3, ())?;
    let viewporter: wp_viewporter::WpViewporter = globals.bind(&q, 1..=1, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&q, 1..=1, ())?;
    let levels = std::env::args().any(|a| a == "--levels");
    let purple = std::env::args().any(|a| a == "--purple");
    let direct = std::env::args().any(|a| a == "--scanout");
    let mut s = Client {
        still: levels || std::env::args().any(|a| a == "--static"),
        windows: Vec::new(),
        stall_resize: std::env::args().any(|a| a == "--stall-resize"),
        callback_only: std::env::args().any(|a| a == "--callback-only"),
        done: false,
        #[cfg(feature = "phone")]
        direct: None,
    };
    #[cfg(feature = "phone")]
    if direct {
        s.direct = Some(scanout::Direct::new(&globals, &q)?);
        // The current mode arrives with the output's initial events.
        queue.roundtrip(&mut s)?;
    }
    let count = if std::env::args().any(|arg| arg == "--pair") {
        2
    } else {
        1
    };
    anyhow::ensure!(
        !levels || (!s.callback_only && count == 1 && !direct),
        "--levels requires a single static SHM window"
    );
    anyhow::ensure!(
        !s.still || !s.callback_only,
        "a static window cannot request callbacks"
    );
    for index in 0..count {
        let surface = compositor.create_surface(&q, ());
        let xdg = wm.get_xdg_surface(&surface, &q, index);
        let top = xdg.get_toplevel(&q, index);
        top.set_app_id("org.cheetah.FrameProbe".into());
        top.set_title("Frame callback probe".into());
        if index + 1 == count && std::env::args().any(|arg| arg == "--activate-last") {
            let token = std::env::var("XDG_ACTIVATION_TOKEN")?;
            let activation: XdgActivationV1 = globals.bind(&q, 1..=1, ())?;
            activation.activate(token, &surface);
            activation.destroy();
        }
        if levels || direct {
            top.set_fullscreen(None);
        }
        let buffers = if levels {
            vec![levels_buffer(&shm, &q)?]
        } else if direct {
            #[cfg(feature = "phone")]
            {
                vec![s.direct.as_ref().unwrap().buffer(&q)?]
            }
            #[cfg(not(feature = "phone"))]
            {
                anyhow::bail!("--scanout requires the phone feature")
            }
        } else {
            let mut file: File = tempfile::tempfile()?;
            let length = 200 * 400 * 4;
            let phases: i32 = if s.still { 1 } else { 48 };
            for phase in 0..phases {
                let level = phase.min(phases - phase) as u32;
                let accent = 0xff297aa0_u32 + (level << 8);
                let pixels: Vec<_> = (0..400)
                    .flat_map(|y| {
                        (0..200).flat_map(move |x| {
                            let color = if y >= 376 {
                                0xffeeeeee
                            } else if x > 18 && x < 182 && (72..175).contains(&y) {
                                if (x - 22 - phase * 3).abs() < 3 {
                                    0xff9ed5de
                                } else {
                                    accent
                                }
                            } else if (y / 38 + x / 50) % 2 == 0 {
                                0xff254956
                            } else {
                                0xff2b5261
                            };
                            let color = if index == 1 || purple {
                                color ^ 0x00603018
                            } else {
                                color
                            };
                            color.to_ne_bytes()
                        })
                    })
                    .collect();
                file.write_all(&pixels)?;
            }
            let pool = shm.create_pool(file.as_fd(), length * phases, &q, ());
            let buffers = (0..phases)
                .map(|phase| length * phase)
                .map(|offset| {
                    pool.create_buffer(offset, 200, 400, 800, wl_shm::Format::Xrgb8888, &q, ())
                })
                .collect();
            pool.destroy();
            buffers
        };
        surface.commit();
        s.windows.push(Some(Window {
            viewport: viewporter.get_viewport(&surface, &q, ()),
            role: xdg,
            surface,
            buffers,
            frame: 0,
        }));
    }
    while !s.done && s.windows.iter().any(Option::is_some) {
        queue.blocking_dispatch(&mut s)?;
    }
    if s.done {
        eprintln!("callback-only complete");
    }
    Ok(())
}
