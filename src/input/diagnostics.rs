//! Optional, read-only visual inspection for the two developer backends.
use super::{ShellState, Target};
use crate::{
    panel::{Rect, rect},
    snapshot::SceneSnapshot,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    Hit,
    Surfaces,
    Damage,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Hit => "hit",
            Self::Surfaces => "surfaces",
            Self::Damage => "damage",
        }
    }
    pub fn parse(name: &str) -> anyhow::Result<Self> {
        [Self::Off, Self::Hit, Self::Surfaces, Self::Damage]
            .into_iter()
            .find(|mode| mode.name() == name)
            .ok_or_else(|| anyhow::anyhow!("expected off, hit, surfaces or damage"))
    }
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Hit,
            Self::Hit => Self::Surfaces,
            Self::Surfaces => Self::Damage,
            Self::Damage => Self::Off,
        }
    }
}

type Rgba = [u8; 4];

use crate::scene::Overlay;
impl Target {
    fn tint(&self) -> Rgba {
        match self {
            Self::Blocked | Self::Cover | Self::Pad(_) | Self::DismissOpening => [78, 12, 16, 96],
            Self::Audio { .. } | Self::Light | Self::Seek(_) | Self::Media(_) => [16, 108, 68, 124],
            Self::Banner(..) => [105, 42, 18, 120],
            Self::SideBar | Self::Shade(..) => [18, 38, 116, 132],
            Self::Notices(..) => [58, 30, 112, 128],
            Self::Card { .. } | Self::Power(_) => [118, 10, 78, 144],
            Self::Launcher { .. } => [65, 48, 100, 112],
            Self::SettingsEdge => [110, 32, 8, 128],
            Self::Settings => [36, 72, 80, 92],
            Self::Client => [4, 58, 78, 92],
            Self::Layer { .. } => [72, 12, 108, 126],
            Self::HomeEdge { .. } | Self::Navigation { tap: false, .. } => [142, 81, 4, 162],
            Self::Navigation { tap: true, .. } => [97, 82, 12, 114],
        }
    }
}

impl ShellState {
    pub fn diagnostic_overlay(&self, scene: &SceneSnapshot) -> Option<Overlay> {
        let mode = self.playground.as_ref()?.overlay;
        let f = scene.shell.as_ref()?;
        if mode == Mode::Off || f.cover.is_some() || self.lock.held() || self.dark() {
            return None;
        }
        let mut batches: BTreeMap<Rgba, Vec<Rect>> = BTreeMap::new();
        let size = f.panel.output_size;
        match mode {
            Mode::Off => return None,
            Mode::Damage => return Some(Overlay::Damage),
            Mode::Surfaces => {
                for (i, (r, visible)) in scene.surface_boxes().into_iter().enumerate() {
                    let color = if visible {
                        [[10, 208, 169, 224], [204, 84, 38, 224], [160, 90, 214, 224]][i % 3]
                    } else {
                        [116, 46, 54, 170]
                    };
                    let stroke = (f.atlas.scale * 2.).round().max(1.) as i32;
                    let inside = rect(
                        r.loc.x + stroke,
                        r.loc.y + stroke,
                        r.size.w - 2 * stroke,
                        r.size.h - 2 * stroke,
                    );
                    let batch = batches.entry(color).or_default();
                    if inside.is_empty() {
                        batch.push(r)
                    } else {
                        batch.extend(r.subtract_rect(inside));
                    }
                }
            }
            Mode::Hit => {
                // Sample the actual input resolver at cell centres. Bound work
                // independently of the physical resolution. Exact point queries
                // use the same resolver without the grid.
                let cell = ((4. * f.atlas.scale).round() as i32)
                    .max((size.w.max(size.h) + 255) / 256)
                    .max(1);
                for y in (0..size.h).step_by(cell as usize) {
                    let h = (size.h - y).min(cell);
                    let mut x = 0;
                    while x < size.w {
                        let w = (size.w - x).min(cell);
                        let point = self.content(
                            (x as f64 + 0.5 * w as f64) / size.w as f64,
                            (y as f64 + 0.5 * h as f64) / size.h as f64,
                        );
                        let color = self.press_target_in(point, Some(scene)).tint();
                        let batch = batches.entry(color).or_default();
                        if let Some(last) = batch.last_mut()
                            && last.loc.y == y
                            && last.loc.x + last.size.w == x
                        {
                            last.size.w += w;
                        } else {
                            batch.push(rect(x, y, w, h));
                        }
                        x += w;
                    }
                }
            }
        }
        Some(Overlay::Regions(batches))
    }
}
