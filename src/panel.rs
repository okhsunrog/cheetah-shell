use smithay::utils::{Physical, Rectangle, Size};

#[cfg(test)]
pub const DEVICE_SCALE: f64 = 3.5;
pub type Rect = Rectangle<i32, Physical>;
pub fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rectangle::new((x, y).into(), (w, h).into())
}

/// Clockwise rotation of the physical panel in the nested preview.
#[derive(Clone, Copy, PartialEq)]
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
    pub output_size: Size<i32, Physical>,
    pub app: Rect,
    pub pixels_per_logical: f64,
    pub reduced_buffers: bool,
    pub status: Rect,
    pub side_status: bool,
    pub clock: Rect,
    pub indicators: Rect,
    pub handle: Rect,
    pub navigation_height: i32,
    pub layer_zone: Rect,
    pub camera: Rect,
}

impl Panel {
    /// Only the preferred raster scale changes. Keep geometry, output,
    /// pointer, touch and shell coordinates in native panel space.
    pub fn client_scale(self, logical_scale: f64) -> f64 {
        if self.reduced_buffers {
            (logical_scale * 0.75).max(1.).min(logical_scale)
        } else {
            logical_scale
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
    ) {
        // Convert insets rather than endpoints. Zero inset must leave the
        // physical edge intact even at a non-integral logical output size.
        let px = |distance| (f64::from(distance) * self.pixels_per_logical).round() as i32;
        let left = px(zone.loc.x);
        let top = px(zone.loc.y);
        let right = px(total.w - zone.loc.x - zone.size.w);
        let bottom = px(total.h - zone.loc.y - zone.size.h);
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

    pub fn client_height(&self, edge_to_edge: bool) -> i32 {
        self.client_area(edge_to_edge).size.h
    }

    #[cfg(test)]
    pub fn new(size: Size<i32, Physical>, rotation: Rotation, beside_camera: bool) -> Self {
        Self::scaled(size, rotation, beside_camera, DEVICE_SCALE)
    }
    pub fn scaled(
        size: Size<i32, Physical>,
        rotation: Rotation,
        beside_camera: bool,
        density: f64,
    ) -> Self {
        let (w, h) = (size.w, size.h);
        let landscape = matches!(rotation, Rotation::Right | Rotation::Left);
        let (native_w, native_h) = if landscape {
            (3120., 1440.)
        } else {
            (1440., 3120.)
        };
        let (sx, sy) = (w as f64 / native_w, h as f64 / native_h);
        let scale = sx.min(sy);
        let extra_x = w as f64 - native_w * scale;
        let extra_y = h as f64 - native_h * scale;
        let (ox, oy) = match rotation {
            Rotation::Upright => (extra_x / 2., 0.),
            Rotation::Right => (extra_x, extra_y / 2.),
            Rotation::Down => (extra_x / 2., extra_y),
            Rotation::Left => (0., extra_y / 2.),
        };
        // Pixel 7 Pro stock framework overlay, measured in native panel pixels.
        // Round exclusions outwards so fractional scaling cannot expose a glyph.
        let project = |x: i32, y: i32, r: i32, b: i32| {
            let (x, y, r, b) = match rotation {
                Rotation::Upright => (x, y, r, b),
                Rotation::Right => (3120 - b, x, 3120 - y, r),
                Rotation::Down => (1440 - r, 3120 - b, 1440 - x, 3120 - y),
                Rotation::Left => (y, 1440 - r, b, 1440 - x),
            };
            let (l, t) = (
                (ox + x as f64 * scale).floor() as i32,
                (oy + y as f64 * scale).floor() as i32,
            );
            rect(
                l,
                t,
                (ox + r as f64 * scale).ceil() as i32 - l,
                (oy + b as f64 * scale).ceil() as i32 - t,
            )
        };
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
            output_size: size,
            navigation_height: dp(24.),
            layer_zone: Rectangle::from_size(size),
            pixels_per_logical: density,
            reduced_buffers: false,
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
    #[test]
    fn client_resolution_preserves_layout() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, true);
        let reduced = Panel {
            reduced_buffers: true,
            ..p
        };
        assert_eq!(p.app, reduced.app);
        assert_eq!(reduced.client_scale(3.5), 2.625);
        assert_eq!(p.client_scale(3.5), 3.5);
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
    panel.reserve_layers(output, Rectangle::from_size(output));
    assert_eq!(panel.client_area(false), original);
    panel.reserve_layers(output, Rectangle::new((20, 10).into(), (361, 871).into()));
    assert_eq!(panel.client_area(false), rect(70, 144, 1265, 2892));
    assert_eq!(panel.client_area(true), rect(70, 144, 1265, 2941));
    assert_eq!(
        panel.fullscreen().client_area(false),
        rect(70, 35, 1265, 3050)
    );
    panel.reserve_layers(output, Rectangle::new((0, 60).into(), (411, 731).into()));
    assert_eq!(panel.client_area(false), rect(0, 210, 1440, 2560));
}
