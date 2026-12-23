//! Independent raster targets in one logical Slint coordinate system.
//! On a miss we paint the whole tile, preserving FemtoVG's normal clear.
use super::{Atlas, GlesTexture};
use crate::{
    panel::{Rect, rect},
    scene::Plan,
};
use smithay::backend::allocator::dmabuf::Dmabuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tile {
    Status,
    Sprites,
    Drawer,
    Shade,
    Settings,
}

impl Tile {
    const ALL: [Self; 5] = [
        Self::Status,
        Self::Sprites,
        Self::Drawer,
        Self::Shade,
        Self::Settings,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Sprites => "sprites",
            Self::Drawer => "drawer",
            Self::Shade => "shade",
            Self::Settings => "settings",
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
        }
    }

    fn source(a: Atlas, src: Rect) -> Self {
        if src.loc.y >= a.height {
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
    texture: Option<GlesTexture>,
    /// The memory of `texture`, when another graphics API draws it.
    shared: Option<Dmabuf>,
    dirty: bool,
    paints: u64,
}

#[derive(Default)]
pub(super) struct Tiles([Slot; 5]);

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
            if slot.texture.as_ref().is_some_and(|t| {
                use smithay::backend::renderer::Texture;
                t.size() != (size.w, size.h).into()
            }) {
                slot.texture = None;
                slot.shared = None;
            }
            slot.dirty = true;
        }
    }
    pub fn release_settings(&mut self) {
        self.0[Tile::Settings as usize].texture = None;
        self.0[Tile::Settings as usize].shared = None;
    }
    fn needs_paint(&self, tile: Tile, required: &[bool; 5]) -> bool {
        let slot = &self.0[tile as usize];
        required[tile as usize] && (slot.texture.is_none() || slot.dirty)
    }
    pub fn report(&self, atlas: Atlas) -> serde_json::Value {
        let mut result = serde_json::Map::new();
        for tile in Tile::ALL {
            let slot = &self.0[tile as usize];
            let size = tile.bounds(atlas).size;
            result.insert(
                tile.name().into(),
                serde_json::json!({
                    "width":size.w,"height":size.h,"resident":slot.texture.is_some(),
                    "dirty":slot.dirty || slot.texture.is_none(),"paints":slot.paints,
                    "bytes":if slot.texture.is_some(){i64::from(size.w)*i64::from(size.h)*4}else{0}
                }),
            );
        }
        result.into()
    }
}

impl crate::render::Textures for super::ShellUi {
    /// Translate a Slint source rectangle to bottom-origin texture pixels.
    fn sample(&self, src: Rect) -> (&GlesTexture, Rect) {
        let (slot, src) = self.locate(src);
        let texture = slot.texture.as_ref();
        (texture.expect("visible tile must be painted"), src)
    }

    fn shared(&self, src: Rect) -> Option<(&Dmabuf, Rect)> {
        let (slot, src) = self.locate(src);
        Some((slot.shared.as_ref()?, src))
    }
}

impl super::ShellUi {
    fn locate(&self, src: Rect) -> (&Slot, Rect) {
        let tile = Tile::source(self.atlas, src);
        let bounds = tile.bounds(self.atlas);
        debug_assert!(bounds.contains_rect(src), "{tile:?} {bounds:?} {src:?}");
        (
            &self.tiles.0[tile as usize],
            rect(
                src.loc.x - bounds.loc.x,
                bounds.loc.y + bounds.size.h - src.loc.y - src.size.h,
                src.size.w,
                src.size.h,
            ),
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
                && let Some(texture) = slot.texture.take()
            {
                use smithay::backend::renderer::Texture;
                slot.shared = None;
                let size = texture.size();
                bytes += size.w as u64 * size.h as u64 * 4;
                slot.dirty = true;
            }
        }
        bytes
    }

    pub fn texture_report(&self) -> serde_json::Value {
        self.tiles.report(self.atlas)
    }

    pub fn paint_tiles(
        &mut self,
        parent: &mut super::GlesRenderer,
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
        unsafe {
            parent.egl_context().make_current()?;
        }
        self.handoff(&self.context)?;
        let retired = start.elapsed();
        if self.stencil_size != (a.width, a.stencil_height()) {
            use glow::HasContext;
            unsafe {
                self.gl
                    .bind_renderbuffer(glow::RENDERBUFFER, Some(self.stencil));
                self.gl.renderbuffer_storage(
                    glow::RENDERBUFFER,
                    glow::STENCIL_INDEX8,
                    a.width,
                    a.stencil_height(),
                );
            }
            self.stencil_size = (a.width, a.stencil_height());
        }
        let mut pixels = 0u64;
        for tile in Tile::ALL {
            if !self.tiles.needs_paint(tile, &required) {
                continue;
            }
            let bounds = tile.bounds(a);
            let slot = &mut self.tiles.0[tile as usize];
            if slot.texture.is_none() {
                let (w, h) = (bounds.size.w, bounds.size.h);
                (slot.texture, slot.shared) = match &mut self.exporter {
                    Some(exporter) => {
                        use smithay::backend::renderer::ImportDma;
                        let dmabuf = exporter.allocate(w, h)?;
                        (Some(parent.import_dmabuf(&dmabuf, None)?), Some(dmabuf))
                    }
                    None => (Some(super::allocate(parent, &self.gl, w, h)?), None),
                };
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
            self.raster(
                self.tiles.0[tile as usize].texture.as_ref().unwrap(),
                bounds.loc.x,
                bounds.loc.y,
            )?;
            if tile == Tile::Settings {
                self.painted_scroll = self.scroll_px();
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
        // Release the last attachment so closing Settings never pins its storage.
        use glow::HasContext;
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
        }
        let issued = start.elapsed();
        self.handoff(parent.egl_context())?;
        self.revision = self.revision.wrapping_add(1);
        if self.trace {
            tracing::info!(
                pixels,
                fences = self.fences,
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
                let a = Atlas::new(&p).with_settings(true);
                let px = |dp: f64| (dp * a.scale).round() as i32;
                for (tile, src) in [
                    (Tile::Status, rect(0, px(64.), px(32.), px(96.) - px(64.))),
                    (Tile::Status, rect(px(90.), 0, px(192.) - px(90.), px(32.))),
                    (Tile::Sprites, rect(0, px(96.), a.pw, px(208.) - px(96.))),
                    (Tile::Drawer, rect(0, a.top, a.pw, a.ph)),
                    (Tile::Shade, rect(a.shade_x, a.shade_y, a.pw, a.ph)),
                    (
                        Tile::Settings,
                        rect(0, a.settings_y, a.pw, a.settings_height()),
                    ),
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
