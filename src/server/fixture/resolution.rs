//! Another panel mode changes pixels and scale, not the logical layout.
use super::*;
use wayland_client::{WEnum, protocol::wl_output};
use wayland_protocols::{
    wp::fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1 as scale,
    },
    xdg::xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1,
        zxdg_output_v1::{self, ZxdgOutputV1},
    },
};

pub(super) type Manager = WpFractionalScaleManagerV1;
pub(super) type Outputs = ZxdgOutputManagerV1;
delegate_noop!(Client: ignore WpFractionalScaleManagerV1);
delegate_noop!(Client: ignore ZxdgOutputManagerV1);

impl Dispatch<wl_output::WlOutput, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => s.mode = Some((width, height)),
            wl_output::Event::Scale { factor } => s.output_scale = factor,
            _ => {}
        }
    }
}

impl Dispatch<scale::WpFractionalScaleV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &scale::WpFractionalScaleV1,
        event: scale::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let scale::Event::PreferredScale { scale } = event {
            s.preferred = scale;
        }
    }
}

impl Fixture {
    /// What the compositor does when the backend draws for another mode.
    fn set_mode(&mut self, size: (i32, i32)) {
        let mut panel = Panel::new(size.into(), Rotation::Upright, false);
        let output = self.server.output.clone().unwrap();
        let old = output.current_mode();
        let mode = Mode {
            size: panel.output_size,
            refresh: 120_000,
        };
        self.input.cancel(Instant::now());
        self.server.cancel_touch();
        self.server.frames.borrow_mut().invalidate();
        output.change_current_state(
            Some(mode),
            None,
            Some(Scale::Fractional(panel.pixels_per_logical)),
            None,
        );
        output.set_preferred(mode);
        if let Some(old) = old.filter(|old| *old != mode) {
            output.delete_mode(old);
        }
        self.server.layout_layers(&mut panel);
        self.server.configure_work_area(&panel);
        self.input.configure_geometry(&panel, Atlas::new(&panel));
        self.sync();
    }
}

#[test]
fn resolution_switch_keeps_the_client_layout_and_the_touch_point() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let q = f.queue.handle();
    let _scale = f.client.scales.as_ref().unwrap().get_fractional_scale(
        f.client.surface.as_ref().unwrap(),
        &q,
        (),
    );
    f.sync();
    let slot = Some(0).into();
    let contact = [0.3, 0.6];
    let tap = |f: &mut Fixture, ms| {
        f.client.touch.clear();
        f.send(ms, Touch::Down(slot, contact));
        f.send(ms + 1, Touch::Up(slot));
        match f.client.touch.first() {
            Some(wl_touch::Event::Down { x, y, .. }) => Some((*x, *y)),
            _ => None,
        }
    };
    let id = f.submit();
    assert!(f.server.frames.borrow_mut().complete(id));
    let full = tap(&mut f, 1).unwrap();
    let client = |f: &Fixture| {
        let c = &f.client;
        (c.size, c.mode, c.output_scale, c.preferred)
    };
    // 3.5 logical pixels at full resolution, 420 / 120.
    assert_eq!(client(&f), ((411, 891), Some((1440, 3120)), 4, 420));
    let configures = f.client.serials.len();

    f.set_mode((1080, 2340));
    // The same logical window at 2.625, 315 / 120. No configure is due,
    // so the layout transaction has nothing to wait for.
    assert_eq!(client(&f), ((411, 891), Some((1080, 2340)), 3, 315));
    assert_eq!(f.client.serials.len(), configures);
    // The frame of the old size routes nothing, nor does an unseen new one.
    let id = f.submit();
    assert_eq!(tap(&mut f, 3), None);
    assert!(f.server.frames.borrow_mut().complete(id));
    let small = tap(&mut f, 5).unwrap();
    assert!(
        (full.0 - small.0).abs() < 0.5 && (full.1 - small.1).abs() < 0.5,
        "{full:?} {small:?}"
    );

    f.set_mode((1440, 3120));
    assert_eq!(client(&f), ((411, 891), Some((1440, 3120)), 4, 420));
    let id = f.submit();
    assert!(f.server.frames.borrow_mut().complete(id));
    assert_eq!(tap(&mut f, 7), Some(full));
}

impl Dispatch<ZxdgOutputV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event {
            s.logical = Some((width, height));
        }
    }
}

#[test]
fn the_logical_size_of_the_output_tells_its_fractional_scale() {
    let mut f = Fixture::new();
    let _output = f.client.outputs.as_ref().unwrap().get_xdg_output(
        f.client.output.as_ref().unwrap(),
        &f.queue.handle(),
        (),
    );
    f.sync();
    let (_, height) = f.client.logical.unwrap();
    // As droidloom reckons it, in the 120ths of fractional-scale-v1.
    assert_eq!((3120. * 120. / f64::from(height)).round(), 3.5 * 120.);
}
