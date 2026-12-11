//! A real SHM xdg_toplevel. It alternates immutable buffers only after the
//! compositor grants a frame callback, so a frozen overview is observable.
use std::{fs::File, io::Write, os::fd::AsFd};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

struct Client {
    surface: wl_surface::WlSurface,
    buffers: Vec<wl_buffer::WlBuffer>,
    frame: usize,
    running: bool,
}
impl Client {
    fn draw(&mut self, q: &QueueHandle<Self>) {
        self.surface
            .attach(Some(&self.buffers[self.frame % self.buffers.len()]), 0, 0);
        self.surface.damage(0, 0, 200, 400);
        self.surface.frame(q, ());
        self.surface.commit();
        self.frame += 1;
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
delegate_noop!(Client: ignore wl_surface::WlSurface);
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
impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        s: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            s.draw(q);
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        s.draw(q);
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            s.running = false;
        }
    }
}
fn main() -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Client>(&conn)?;
    let q = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&q, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&q, 1..=1, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&q, 1..=1, ())?;
    let surface = compositor.create_surface(&q, ());
    let xdg = wm.get_xdg_surface(&surface, &q, ());
    let top = xdg.get_toplevel(&q, ());
    top.set_title("Frame callback probe".into());
    let mut file: File = tempfile::tempfile()?;
    let length = 200 * 400 * 4;
    const PHASES: i32 = 48;
    for phase in 0..PHASES {
        let level = phase.min(PHASES - phase) as u32;
        let accent = 0xff297aa0_u32 + (level << 8);
        let pixels: Vec<_> = (0..400)
            .flat_map(|y| {
                (0..200).flat_map(move |x| {
                    let color = if x > 18 && x < 182 && (72..175).contains(&y) {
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
                    color.to_ne_bytes()
                })
            })
            .collect();
        file.write_all(&pixels)?;
    }
    let pool = shm.create_pool(file.as_fd(), length * PHASES, &q, ());
    let buffers = (0..PHASES)
        .map(|phase| length * phase)
        .map(|offset| pool.create_buffer(offset, 200, 400, 800, wl_shm::Format::Xrgb8888, &q, ()))
        .collect();
    let mut s = Client {
        surface,
        buffers,
        frame: 0,
        running: true,
    };
    s.surface.commit();
    while s.running {
        queue.blocking_dispatch(&mut s)?;
    }
    Ok(())
}
