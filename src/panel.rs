use smithay::utils::{Physical, Rectangle, Size};

#[cfg(test)]
pub const DEVICE_SCALE: f64 = 3.5;
pub type Rect = Rectangle<i32, Physical>;
pub fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rectangle::new((x, y).into(), (w, h).into())
}

/// Clockwise rotation of the physical panel in the nested preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    Upright,
    Right,
    Down,
    Left,
}

impl Rotation {
    pub fn degrees(self) -> u16 {
        match self {
            Self::Upright => 0,
            Self::Right => 90,
            Self::Down => 180,
            Self::Left => 270,
        }
    }

    pub fn transform(self) -> smithay::utils::Transform {
        use smithay::utils::Transform;
        match self {
            Self::Upright => Transform::Normal,
            Self::Right => Transform::_90,
            Self::Down => Transform::_180,
            Self::Left => Transform::_270,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Panel {
    pub rotation: Rotation,
    pub output_size: Size<i32, Physical>,
    pub app: Rect,
    pub pixels_per_logical: f64,
    pub status: Rect,
    pub side_status: bool,
    pub clock: Rect,
    pub indicators: Rect,
    pub handle: Rect,
    pub navigation_height: i32,
    pub layer_zone: Rect,
    /// From the bottom of the output to the top of the on-screen keyboard.
    /// Only the window that is typed into makes room for it.
    pub keyboard: i32,
    pub camera: Rect,
}

/// From the pixels of the upright panel, 1440 × 3120, to those of the output.
pub struct Glass {
    rotation: Rotation,
    scale: f64,
    origin: (f64, f64),
}

impl Glass {
    pub fn new(size: Size<i32, Physical>, rotation: Rotation) -> Self {
        let (w, h) = (f64::from(size.w), f64::from(size.h));
        let (native_w, native_h) = match rotation {
            Rotation::Right | Rotation::Left => (3120., 1440.),
            Rotation::Upright | Rotation::Down => (1440., 3120.),
        };
        let scale = (w / native_w).min(h / native_h);
        let (x, y) = (w - native_w * scale, h - native_h * scale);
        let origin = match rotation {
            Rotation::Upright => (x / 2., 0.),
            Rotation::Right => (x, y / 2.),
            Rotation::Down => (x / 2., y),
            Rotation::Left => (0., y / 2.),
        };
        Self {
            rotation,
            scale,
            origin,
        }
    }

    /// Left, top, right and bottom of something on the glass. Rounds outwards,
    /// so that fractional scaling cannot expose a glyph.
    pub fn project(&self, x: i32, y: i32, r: i32, b: i32) -> Rect {
        let (x, y, r, b) = match self.rotation {
            Rotation::Upright => (x, y, r, b),
            Rotation::Right => (3120 - b, x, 3120 - y, r),
            Rotation::Down => (1440 - r, 3120 - b, 1440 - x, 3120 - y),
            Rotation::Left => (y, 1440 - r, b, 1440 - x),
        };
        let place = |origin: f64, v: i32| origin + f64::from(v) * self.scale;
        let (l, t) = (
            place(self.origin.0, x).floor() as i32,
            place(self.origin.1, y).floor() as i32,
        );
        rect(
            l,
            t,
            place(self.origin.0, r).ceil() as i32 - l,
            place(self.origin.1, b).ceil() as i32 - t,
        )
    }
}

impl Panel {
    /// The bell, do not disturb and VPN follow the clock, or stand below it.
    /// Returns their place in the texture in dp, and on the output.
    pub fn marks(&self) -> ([i32; 4], Rect) {
        let dp = |v: f64| (v * self.pixels_per_logical).round() as i32;
        let at = self.clock.loc;
        if self.side_status {
            let x = at.x + (self.clock.size.w - dp(16.)) / 2;
            let y = at.y + self.clock.size.h + dp(4.);
            ([44, 0, 16, 60], rect(x, y, dp(16.), dp(60.)))
        } else {
            let (x, y) = (at.x + dp(52.), at.y + dp(8.));
            ([0, 40, 60, 16], rect(x, y, dp(60.), dp(16.)))
        }
    }
    pub fn fullscreen(mut self) -> Self {
        self.app = Rectangle::from_size(self.output_size);
        self.navigation_height = 0;
        self.status = Rect::default();
        self.camera = Rect::default();
        self.handle = Rect::default();
        self
    }
    pub fn reserve_layers(
        &mut self,
        total: Size<i32, smithay::utils::Logical>,
        zone: Rectangle<i32, smithay::utils::Logical>,
        keyboard: i32,
    ) {
        // Convert insets rather than endpoints. Zero inset must leave the
        // physical edge intact even at a non-integral logical output size.
        let px = |distance| (f64::from(distance) * self.pixels_per_logical).round() as i32;
        let left = px(zone.loc.x);
        let top = px(zone.loc.y);
        let right = px(total.w - zone.loc.x - zone.size.w);
        let bottom = px(total.h - zone.loc.y - zone.size.h);
        self.keyboard = px(keyboard);
        self.layer_zone = rect(
            left,
            top,
            (self.output_size.w - left - right).max(1),
            (self.output_size.h - top - bottom).max(1),
        );
    }

    pub fn client_area(&self, edge_to_edge: bool) -> Rect {
        let nav = if edge_to_edge {
            0
        } else {
            self.navigation_height
        };
        let app = self.app;
        let zone = self.layer_zone;
        let x = zone.loc.x.clamp(app.loc.x, app.loc.x + app.size.w - 1);
        let y = zone.loc.y.clamp(app.loc.y, app.loc.y + app.size.h - 1);
        let right = (app.loc.x + app.size.w).min(zone.loc.x + zone.size.w);
        let bottom = (app.loc.y + app.size.h - nav).min(zone.loc.y + zone.size.h);
        rect(x, y, (right - x).max(1), (bottom - y).max(1))
    }

    /// The client area above the keyboard.
    pub fn typing_area(&self, edge_to_edge: bool) -> Rect {
        let mut area = self.client_area(edge_to_edge);
        let bottom = self.output_size.h - self.keyboard;
        area.size.h = area.size.h.min(bottom - area.loc.y).max(1);
        area
    }

    pub fn client_height(&self, edge_to_edge: bool) -> i32 {
        self.client_area(edge_to_edge).size.h
    }

    #[cfg(test)]
    pub fn new(size: Size<i32, Physical>, rotation: Rotation, beside_camera: bool) -> Self {
        Self::scaled(size, rotation, beside_camera, DEVICE_SCALE)
    }
    /// `size` is the output in its current orientation: the panel mode on
    /// the phone, the host window in the preview. `density` is the number of
    /// pixels per logical unit at the native 1440 × 3120. A smaller mode
    /// scales it and all native measurements by the same factor, so the
    /// logical layout and its place on the glass stay the same.
    pub fn scaled(
        size: Size<i32, Physical>,
        rotation: Rotation,
        beside_camera: bool,
        density: f64,
    ) -> Self {
        let landscape = matches!(rotation, Rotation::Right | Rotation::Left);
        let glass = Glass::new(size, rotation);
        let (scale, h, w) = (glass.scale, size.h, size.w);
        let project = |x, y, r, b| glass.project(x, y, r, b);
        let camera = project(677, 29, 763, 115);
        let safe = project(653, 0, 798, 144);
        let density = density * scale;
        let dp = |v: f64| (v * density).round() as i32;
        let side_status = landscape && beside_camera;
        let bar_h = if side_status { 0 } else { dp(32.) }.max(if rotation == Rotation::Upright {
            safe.size.h
        } else {
            0
        });
        let bottom = if rotation == Rotation::Down {
            safe.size.h
        } else {
            0
        };
        let left = if rotation == Rotation::Left {
            safe.size.w
        } else {
            0
        };
        let right = if rotation == Rotation::Right {
            safe.size.w
        } else {
            0
        };
        let margin = (120. * scale).ceil() as i32;
        let gap = dp(3.);
        let mid_y = (bar_h - dp(32.)) / 2;
        let (clock_end, icons_start) = if rotation == Rotation::Upright {
            (safe.loc.x - gap, safe.loc.x + safe.size.w + gap)
        } else {
            (w / 2, w / 2)
        };
        let clock_w = dp(78.).min((clock_end - margin).max(0));
        let icons_w = dp(102.).min((w - margin - icons_start).max(0));
        let handle_w = dp(100.).clamp(1, w.max(1));
        let handle_h = dp(4.).max(1);
        let (status, clock, indicators) = if side_status {
            let x = if left > 0 { 0 } else { w - right };
            let width = left + right;
            let group_w = dp(40.).min(width);
            let start = x + (width - group_w) / 2;
            (
                rect(x, 0, width, h),
                rect(start, margin, group_w, dp(40.)),
                rect(start, h - margin - dp(64.), group_w, dp(64.)),
            )
        } else {
            (
                rect(0, 0, w, bar_h),
                rect(margin, mid_y, clock_w, dp(32.)),
                rect(w - margin - icons_w, mid_y, icons_w, dp(32.)),
            )
        };
        Self {
            rotation,
            output_size: size,
            navigation_height: dp(24.),
            layer_zone: Rectangle::from_size(size),
            keyboard: 0,
            pixels_per_logical: density,
            app: rect(
                left,
                bar_h,
                (w - left - right).max(1),
                (h - bar_h - bottom).max(1),
            ),
            side_status,
            status,
            clock,
            indicators,
            handle: rect(
                (w - handle_w) / 2,
                h - bottom - handle_h - dp(9.),
                handle_w,
                handle_h,
            ),
            camera,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const FULL: (i32, i32) = (1440, 3120);
    const SMALL: (i32, i32) = (1080, 2340);
    fn turned((w, h): (i32, i32), rotation: Rotation) -> Size<i32, Physical> {
        if matches!(rotation, Rotation::Right | Rotation::Left) {
            (h, w).into()
        } else {
            (w, h).into()
        }
    }
    #[test]
    fn output_scale_follows_the_mode_width() {
        for (density, small) in [(3.5, 2.625), (3., 2.25), (4., 3.)] {
            for rotation in [Rotation::Upright, Rotation::Right, Rotation::Left] {
                let scale = |mode| {
                    Panel::scaled(turned(mode, rotation), rotation, true, density)
                        .pixels_per_logical
                };
                assert_eq!(scale(FULL), density);
                assert_eq!(scale(SMALL), small);
            }
        }
    }
    #[test]
    fn native_measurements_scale_with_the_mode() {
        let p = Panel::new(SMALL.into(), Rotation::Upright, true);
        // The stock cutout (677, 29)–(763, 115) and exclusion (653, 0)–(798, 144)
        // at three quarters, rounded outwards.
        assert_eq!(p.camera, rect(507, 21, 66, 66));
        assert_eq!(p.status, rect(0, 0, 1080, 108));
        assert_eq!(p.app, rect(0, 108, 1080, 2232));
        // 120 native pixels of corner radius become 90.
        assert_eq!(p.clock, rect(90, 12, 205, 84));
        assert_eq!(p.indicators, rect(722, 12, 268, 84));
        assert_eq!(p.handle, rect(408, 2305, 263, 11));
        assert_eq!(p.navigation_height, 63);
        // Every rectangle is the full-resolution one within a pixel of rounding.
        for rotation in [
            Rotation::Upright,
            Rotation::Right,
            Rotation::Down,
            Rotation::Left,
        ] {
            for beside_camera in [false, true] {
                let full = Panel::new(turned(FULL, rotation), rotation, beside_camera);
                let small = Panel::new(turned(SMALL, rotation), rotation, beside_camera);
                assert_eq!(small.side_status, full.side_status);
                for (a, b) in [
                    (small.app, full.app),
                    (small.status, full.status),
                    (small.clock, full.clock),
                    (small.indicators, full.indicators),
                    (small.handle, full.handle),
                    (small.camera, full.camera),
                ] {
                    let near = |a: i32, b: i32| (f64::from(a) - f64::from(b) * 0.75).abs() <= 1.;
                    assert!(
                        near(a.loc.x, b.loc.x) && near(a.loc.y, b.loc.y),
                        "{a:?} {b:?}"
                    );
                    assert!(near(a.loc.x + a.size.w, b.loc.x + b.size.w), "{a:?} {b:?}");
                    assert!(near(a.loc.y + a.size.h, b.loc.y + b.size.h), "{a:?} {b:?}");
                }
                for item in [small.clock, small.indicators, small.handle, small.app] {
                    assert!(item.intersection(small.camera).is_none());
                }
            }
        }
    }
    #[test]
    fn resolution_keeps_the_logical_layout_and_the_touch_viewport() {
        for rotation in [Rotation::Upright, Rotation::Right, Rotation::Left] {
            let full = Panel::new(turned(FULL, rotation), rotation, true);
            let small = Panel::new(turned(SMALL, rotation), rotation, true);
            // The size configured for a maximized and a fullscreen client.
            let logical = |p: &Panel, px: i32| (f64::from(px) / p.pixels_per_logical).round();
            for edge in [false, true] {
                assert_eq!(
                    logical(&small, small.client_height(edge)),
                    logical(&full, full.client_height(edge))
                );
            }
            assert_eq!(
                logical(&small, small.app.size.w),
                logical(&full, full.app.size.w)
            );
            for (a, b) in [
                (small.output_size.w, full.output_size.w),
                (small.output_size.h, full.output_size.h),
            ] {
                assert_eq!(logical(&small, a), logical(&full, b));
            }
            // Slint lays out the same logical page.
            let page = |p: &Panel| {
                let a = crate::shell_ui::Atlas::new(p);
                [a.pw, a.ph, a.top, a.shelf()].map(|px| f64::from(px) / a.scale)
            };
            for (a, b) in page(&small).into_iter().zip(page(&full)) {
                assert!((a - b).abs() < 0.5, "{a} {b}");
            }
            // libinput reports touches as fractions of the panel. The work
            // area must be the same fraction of both modes.
            let viewport = |p: &Panel| {
                [
                    f64::from(p.app.loc.x) / f64::from(p.output_size.w),
                    f64::from(p.app.loc.y) / f64::from(p.output_size.h),
                    f64::from(p.app.size.w) / f64::from(p.output_size.w),
                    f64::from(p.app.size.h) / f64::from(p.output_size.h),
                ]
            };
            for (a, b) in viewport(&small).into_iter().zip(viewport(&full)) {
                // Within half a pixel of the smaller mode.
                assert!((a - b).abs() < 0.5 / 1080., "{a} {b}");
            }
        }
        // Other densities can differ by the rounding of one physical pixel.
        for density in [3., 3.25, 3.5, 3.75, 4.] {
            let logical = |mode: (i32, i32)| {
                let p = Panel::scaled(mode.into(), Rotation::Upright, true, density);
                f64::from(p.client_height(false)) / p.pixels_per_logical
            };
            assert!((logical(SMALL) - logical(FULL)).abs() < 0.5, "{density}");
        }
    }
    #[test]
    fn side_bar_reclaims_the_top_inset_in_both_landscape_directions() {
        for rotation in [Rotation::Right, Rotation::Left] {
            let size = (3120, 1440).into();
            let top = Panel::new(size, rotation, false);
            let side = Panel::new(size, rotation, true);
            assert_eq!(top.app.size.w, side.app.size.w);
            assert_eq!(side.client_height(false) - top.client_height(false), 112);
            assert_eq!(side.handle, top.handle);
            for item in [side.clock, side.indicators, side.camera] {
                assert!(side.status.contains_rect(item));
            }
            assert!(!side.app.overlaps(side.status));
        }
    }
    #[test]
    fn native_and_fractional_rotated_outputs() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, true);
        assert_eq!(p.camera, rect(677, 29, 86, 86));
        assert_eq!(p.app.loc.y, 144);
        for r in [
            Rotation::Upright,
            Rotation::Right,
            Rotation::Down,
            Rotation::Left,
        ] {
            let size = if matches!(r, Rotation::Right | Rotation::Left) {
                (891, 411)
            } else {
                (411, 891)
            };
            let p = Panel::new(size.into(), r, true);
            for item in [p.clock, p.indicators, p.handle, p.app] {
                assert!(item.intersection(p.camera).is_none());
            }
        }
    }
}

#[test]
fn reservations_intersect_rather_than_double_counting_the_safe_area() {
    let mut panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
    let output = (411, 891).into();
    let original = panel.client_area(false);
    panel.reserve_layers(output, Rectangle::from_size(output), 0);
    assert_eq!(panel.client_area(false), original);
    panel.reserve_layers(
        output,
        Rectangle::new((20, 10).into(), (361, 871).into()),
        0,
    );
    assert_eq!(panel.client_area(false), rect(70, 144, 1265, 2892));
    assert_eq!(panel.client_area(true), rect(70, 144, 1265, 2941));
    assert_eq!(
        panel.fullscreen().client_area(false),
        rect(70, 35, 1265, 3050)
    );
    panel.reserve_layers(output, Rectangle::new((0, 60).into(), (411, 731).into()), 0);
    assert_eq!(panel.client_area(false), rect(0, 210, 1440, 2560));
    // The keyboard takes room only from the window that it types into.
    panel.reserve_layers(output, Rectangle::from_size(output), 274);
    assert_eq!(panel.client_area(false), original);
    for edge_to_edge in [false, true] {
        let mut typing = panel.client_area(edge_to_edge);
        typing.size.h = 3120 - 959 - typing.loc.y;
        assert_eq!(panel.typing_area(edge_to_edge), typing);
    }
}
