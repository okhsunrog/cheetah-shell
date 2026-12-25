//! Independent raster targets in one logical Slint coordinate system.
//! On a miss we paint the whole tile, preserving FemtoVG's normal clear.
use super::{Atlas, painter::Picture};
use crate::{
    panel::{Rect, rect},
    scene::Plan,
};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tile {
    Status,
    Sprites,
    Drawer,
    Shade,
    Settings,
    Notices,
    Wallpaper,
}

impl Tile {
    const ALL: [Self; 7] = [
        Self::Status,
        Self::Sprites,
        Self::Drawer,
        Self::Shade,
        Self::Settings,
        Self::Notices,
        Self::Wallpaper,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Sprites => "sprites",
            Self::Drawer => "drawer",
            Self::Shade => "shade",
            Self::Settings => "settings",
            Self::Notices => "notices",
            Self::Wallpaper => "wallpaper",
        }
    }

    fn bounds(self, a: Atlas) -> Rect {
        let px = |dp: f64| (dp * a.scale).round() as i32;
        match self {
            // The camera mask is on the last row of this strip.
            Self::Status => rect(0, 0, px(194.).max(1), px(96.).max(1)),
            Self::Sprites => rect(0, 0, a.width, a.top),
            Self::Drawer => rect(0, a.top, a.pw, a.ph),
            Self::Shade => rect(a.shade_x, a.shade_y, a.pw, a.ph),
            Self::Settings => rect(a.settings_x, a.settings_y, a.pw, a.settings_height()),
            Self::Notices => a.strip(),
            Self::Wallpaper => a.photo_place(),
        }
    }

    fn source(a: Atlas, src: Rect) -> Self {
        if src.loc.y >= a.height && src.loc.x >= 2 * a.pw {
            Self::Wallpaper
        } else if src.loc.y >= a.height && src.loc.x >= a.pw {
            Self::Notices
        } else if src.loc.y >= a.height {
            Self::Settings
        } else if src.loc.y >= a.shade_y && src.loc.x >= a.shade_x {
            Self::Shade
        } else if src.loc.y >= a.top {
            Self::Drawer
        } else if Self::Status.bounds(a).contains_rect(src) {
            Self::Status
        } else {
            Self::Sprites
        }
    }
}

#[derive(Default)]
struct Slot {
    picture: Option<Picture>,
    dirty: bool,
    paints: u64,
}

#[derive(Default)]
pub(super) struct Tiles([Slot; Tile::ALL.len()]);

impl Tiles {
    pub fn invalidate(&mut self, tiles: &[Tile]) {
        for tile in tiles {
            self.0[*tile as usize].dirty = true;
        }
    }
    pub fn resize(&mut self, a: Atlas) {
        for tile in Tile::ALL {
            let slot = &mut self.0[tile as usize];
            let size = tile.bounds(a).size;
            if slot
                .picture
                .as_ref()
                .is_some_and(|p| p.size() != (size.w, size.h))
            {
                slot.picture = None;
            }
            // Its pixels are gone. They come again for another size.
            slot.dirty |= tile != Tile::Wallpaper;
        }
    }
    pub fn release(&mut self, tile: Tile) {
        self.0[tile as usize].picture = None;
    }
    fn needs_paint(&self, tile: Tile, required: &[bool; Tile::ALL.len()]) -> bool {
        let slot = &self.0[tile as usize];
        required[tile as usize] && (slot.picture.is_none() || slot.dirty)
    }
    pub fn report(&self, atlas: Atlas) -> serde_json::Value {
        let mut result = serde_json::Map::new();
        for tile in Tile::ALL {
            let slot = &self.0[tile as usize];
            let size = tile.bounds(atlas).size;
            result.insert(
                tile.name().into(),
                serde_json::json!({
                    "width":size.w,"height":size.h,"resident":slot.picture.is_some(),
                    "dirty":slot.dirty || slot.picture.is_none(),"paints":slot.paints,
                    "bytes":if slot.picture.is_some(){i64::from(size.w)*i64::from(size.h)*4}else{0}
                }),
            );
        }
        result.into()
    }
}

impl crate::render::Textures for super::ShellUi {
    /// Translate a Slint source rectangle to bottom-origin texture pixels.
    fn sample(&self, src: Rect) -> Option<(&GlesTexture, Rect)> {
        let (picture, src, bounds) = self.locate(src);
        match picture.expect("visible tile must be painted") {
            Picture::Gles(texture) => Some((texture, from_bottom(src, bounds))),
            #[cfg(feature = "phone")]
            Picture::Skia(_) => None,
        }
    }

    #[cfg(feature = "phone")]
    fn canvas(&self, src: Rect) -> Option<(&crate::vulkan::Texture, Rect)> {
        match self.locate(src) {
            (Some(Picture::Skia(canvas)), src, _) => Some((&canvas.texture, src)),
            _ => None,
        }
    }
}

fn from_bottom(src: Rect, bounds: Rect) -> Rect {
    rect(
        src.loc.x,
        bounds.size.h - src.loc.y - src.size.h,
        src.size.w,
        src.size.h,
    )
}

impl super::ShellUi {
    /// The picture that has `src`, where in it, and the picture's part of the window.
    fn locate(&self, src: Rect) -> (Option<&Picture>, Rect, Rect) {
        let tile = Tile::source(self.atlas, src);
        let bounds = tile.bounds(self.atlas);
        debug_assert!(bounds.contains_rect(src), "{tile:?} {bounds:?} {src:?}");
        (
            self.tiles.0[tile as usize].picture.as_ref(),
            Rect::new(src.loc - bounds.loc, src.size),
            bounds,
        )
    }
}
impl super::ShellUi {
    /// Drop whole hidden targets, never a source in the published plan.
    /// Return logical allocation bytes, not an estimate of physical RSS.
    pub fn trim_hidden(&mut self, plan: Option<&Plan>) -> u64 {
        let mut keep = [false; Tile::ALL.len()];
        if let Some(plan) = plan {
            for src in plan.sources() {
                keep[Tile::source(self.atlas, src) as usize] = true;
            }
        }
        let mut bytes = 0;
        for tile in Tile::ALL {
            let slot = &mut self.tiles.0[tile as usize];
            if !keep[tile as usize]
                && tile != Tile::Wallpaper
                && let Some(picture) = slot.picture.take()
            {
                let (w, h) = picture.size();
                bytes += w as u64 * h as u64 * 4;
                slot.dirty = true;
            }
        }
        bytes
    }

    /// Paints the shade and Settings once for nobody. Their first paint loads
    /// glyphs and icons and takes longer than a frame has time for.
    #[cfg(feature = "phone")]
    pub fn warm(&mut self, parent: Option<&GlesRenderer>) -> anyhow::Result<()> {
        let start = std::time::Instant::now();
        let closed = self.atlas;
        self.resize(closed.with_settings(true));
        self.painter.begin(parent, self.atlas.stencil())?;
        for tile in [Tile::Shade, Tile::Settings] {
            let bounds = tile.bounds(self.atlas);
            let (w, h) = (bounds.size.w, bounds.size.h);
            let picture = self.painter.picture(parent, w, h)?;
            self.painter.paint(&picture, bounds)?;
        }
        self.painter.end(parent)?;
        self.painter.settle();
        self.resize(closed);
        tracing::info!(took = ?start.elapsed(), "warmed the shade and Settings");
        Ok(())
    }

    pub fn texture_report(&self) -> serde_json::Value {
        self.tiles.report(self.atlas)
    }

    /// `parent` composes the screen, if GLES does.
    pub fn paint_tiles(
        &mut self,
        parent: Option<&GlesRenderer>,
        plan: &Plan,
    ) -> anyhow::Result<()> {
        let mut required = [false; Tile::ALL.len()];
        for src in plan.sources() {
            required[Tile::source(self.atlas, src) as usize] = true;
        }
        if !Tile::ALL
            .into_iter()
            .any(|tile| self.tiles.needs_paint(tile, &required))
        {
            return Ok(());
        }
        let a = self.atlas;
        let start = std::time::Instant::now();
        self.painter.begin(parent, a.stencil())?;
        let retired = start.elapsed();
        let mut pixels = 0u64;
        for tile in Tile::ALL {
            if !self.tiles.needs_paint(tile, &required) {
                continue;
            }
            let bounds = tile.bounds(a);
            let slot = &mut self.tiles.0[tile as usize];
            if slot.picture.is_none() {
                let (w, h) = (bounds.size.w, bounds.size.h);
                slot.picture = Some(self.painter.picture(parent, w, h)?);
            }
            if tile == Tile::Settings {
                use slint::ComponentHandle;
                let extra = a.overscan();
                let top = (-self.scroll_px()).max(0);
                self.list_inset = if top <= extra { top } else { extra / 2 };
                self.bar
                    .global::<super::Preferences>()
                    .set_list_inset((f64::from(self.list_inset) / a.scale) as f32);
            }
            // Before, as painting may change something once more.
            self.adapter.current.set(Some(tile));
            let picture = self.tiles.0[tile as usize].picture.as_ref();
            self.painter.paint(picture.expect("just made"), bounds)?;
            if tile == Tile::Settings {
                self.painted_scroll = self.scroll_px();
            }
            if tile == Tile::Wallpaper {
                use slint::ComponentHandle;
                let state = self.bar.global::<super::WallpaperUi>();
                state.set_pixels(Default::default());
            }
            let slot = &mut self.tiles.0[tile as usize];
            slot.paints += 1;
            slot.dirty = false;
            pixels += bounds.size.w as u64 * bounds.size.h as u64;
            if self.trace {
                tracing::info!(
                    tile = tile.name(),
                    width = bounds.size.w,
                    height = bounds.size.h,
                    "Slint tile"
                );
            }
        }
        let issued = start.elapsed();
        self.painter.end(parent)?;
        self.revision = self.revision.wrapping_add(1);
        if self.trace {
            tracing::info!(
                pixels,
                retire_us = retired.as_micros() as u64,
                render_us = (issued - retired).as_micros() as u64,
                wait_us = (start.elapsed() - issued).as_micros() as u64,
                "Slint atlas"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panel::{Panel, Rotation},
        state::ShellState,
    };
    #[test]
    fn logical_slices_fit_their_targets_in_both_orientations() {
        for (size, rotation) in [
            ((1440, 3120), Rotation::Upright),
            ((3120, 1440), Rotation::Right),
            ((411, 891), Rotation::Upright),
            ((800, 400), Rotation::Left),
        ] {
            for density in [3., 3.5, 4.] {
                let p = Panel::scaled(size.into(), rotation, true, density);
                let mut a = Atlas::new(&p).with_settings(true);
                a.cards = (a.pw / 2, a.ph);
                let px = |dp: f64| (dp * a.scale).round() as i32;
                for (tile, src) in [
                    (Tile::Status, rect(0, px(64.), px(32.), px(96.) - px(64.))),
                    (Tile::Status, rect(px(90.), 0, px(192.) - px(90.), px(32.))),
                    (Tile::Status, {
                        let [x, y, w, h] = p.marks().0.map(|v| px(f64::from(v)));
                        rect(x, y, w, h)
                    }),
                    (Tile::Sprites, rect(0, px(96.), a.pw, px(208.) - px(96.))),
                    (Tile::Drawer, rect(0, a.top, a.pw, a.ph)),
                    (Tile::Shade, rect(a.shade_x, a.shade_y, a.pw, a.ph)),
                    (
                        Tile::Settings,
                        rect(0, a.settings_y, a.pw, a.settings_height()),
                    ),
                    (Tile::Notices, a.strip()),
                    (Tile::Wallpaper, a.photo_place()),
                ] {
                    assert_eq!(Tile::source(a, src), tile);
                    assert!(tile.bounds(a).contains_rect(src));
                }
            }
        }
    }

    #[test]
    fn visibility_follows_consumers_and_cover_hides_the_desktop() {
        let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let atlas = Atlas::new(&panel);
        let mut shell = ShellState::new(false);
        shell.configure_geometry(&panel, atlas);
        let visible = |s: &ShellState, fullscreen| {
            let f = crate::layout::ShellFrame::new(s, panel, atlas, 0, 0, 0, fullscreen);
            let plan = Plan::desktop::<()>(&f, &[], false);
            Tile::ALL
                .into_iter()
                .filter(|t| plan.sources().any(|src| Tile::source(atlas, src) == *t))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            visible(&shell, false),
            [Tile::Status, Tile::Sprites, Tile::Drawer]
        );
        shell.wm.lift.reconcile(1, 0.);
        assert_eq!(visible(&shell, false), [Tile::Status]);
        assert!(visible(&shell, true).is_empty());
        shell.shade.position = 0.5;
        assert_eq!(
            visible(&shell, false),
            [Tile::Status, Tile::Sprites, Tile::Shade]
        );
        shell.wake_screen = true;
        shell.toggle_screen_power();
        shell.toggle_screen_power();
        assert_eq!(visible(&shell, false), [Tile::Shade]);
    }
}
