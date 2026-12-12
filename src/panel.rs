use smithay::utils::{Physical, Rectangle, Size};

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
    pub status: Rect,
    pub clock: Rect,
    pub indicators: Rect,
    pub handle: Rect,
    pub navigation_height: i32,
    pub layer_inset: i32,
    pub camera: Rect,
}

impl Panel {
    pub fn fullscreen(mut self) -> Self {
        self.app = Rectangle::from_size(self.output_size);
        self.navigation_height = 0;
        self.status = Rect::default();
        self.camera = Rect::default();
        self.handle = Rect::default();
        self
    }
    pub fn client_height(&self, edge_to_edge: bool) -> i32 {
        let nav = if edge_to_edge {
            0
        } else {
            self.navigation_height
        };
        (self.app.size.h - nav.max(self.layer_inset)).max(1)
    }
    pub fn new(size: Size<i32, Physical>, rotation: Rotation) -> Self {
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
        let density = DEVICE_SCALE * scale;
        let dp = |v: f64| (v * density).round() as i32;
        let bar_h = dp(32.).max(if rotation == Rotation::Upright {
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
        Self {
            output_size: size,
            navigation_height: dp(24.),
            layer_inset: 0,
            pixels_per_logical: density,
            app: rect(
                left,
                bar_h,
                (w - left - right).max(1),
                (h - bar_h - bottom).max(1),
            ),
            status: rect(0, 0, w, bar_h),
            clock: rect(margin, mid_y, clock_w, dp(32.)),
            indicators: rect(w - margin - icons_w, mid_y, icons_w, dp(32.)),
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
    fn native_and_fractional_rotated_outputs() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright);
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
            let p = Panel::new(size.into(), r);
            for item in [p.clock, p.indicators, p.handle, p.app] {
                assert!(item.intersection(p.camera).is_none());
            }
        }
    }
}
