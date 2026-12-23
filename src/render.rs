//! Execute a frozen paint plan. No window policy, animation or UI callbacks.
mod clients;
pub(crate) mod damage;
mod effects;

pub(crate) use clients::{Clients, protected};

use crate::{
    panel::Rect,
    scene::{Overlay, Paint, Plan, Sprite},
    snapshot::SceneSnapshot,
};
use anyhow::{Context as _, Result};
use smithay::{
    backend::renderer::{
        Color32F, Frame, Renderer,
        gles::{GlesFrame, GlesRenderer, GlesTarget, GlesTexture, ffi},
        sync::SyncPoint,
        utils::draw_render_elements,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Physical, Rectangle, Size, Transform},
};

pub trait Textures {
    /// None if GLES has not painted it.
    fn sample(&self, source: Rect) -> Option<(&GlesTexture, Rect)>;
    /// What Skia has painted, top row first.
    #[cfg(feature = "phone")]
    fn canvas(&self, _: Rect) -> Option<(&crate::vulkan::Texture, Rect)> {
        None
    }
}

/// The renderer that executes the paint plans.
pub enum Composer {
    Gles(Box<Composition>),
    #[cfg(feature = "phone")]
    Vulkan(
        Box<crate::vulkan::Composition>,
        Option<crate::vulkan::Shots>,
    ),
}

impl Composer {
    pub fn invalidate(&mut self) {
        match self {
            Self::Gles(c) => c.invalidate(),
            #[cfg(feature = "phone")]
            Self::Vulkan(c, _) => c.invalidate(),
        }
    }
}

pub struct Composition {
    history: damage::History,
    effects: effects::Effects,
    overlaid: bool,
}

pub struct Request<'a> {
    pub snapshot: &'a SceneSnapshot,
    pub plan: Option<&'a Plan>,
    pub textures: &'a dyn Textures,
    pub transform: Transform,
    pub mode: Size<i32, Physical>,
    pub scale: f64,
    pub age: usize,
    pub timing: Option<(
        &'a mut crate::timeline::Timeline,
        crate::presentation::FrameId,
    )>,
}

pub struct Painted {
    pub sync: SyncPoint,
    pub damage: Vec<Rect>,
    pub logical_damage: Option<Vec<Rect>>,
    pub omitted: Vec<WlSurface>,
}

impl Composition {
    pub fn new(renderer: &mut GlesRenderer) -> Result<Self> {
        Ok(Self {
            history: Default::default(),
            effects: effects::Effects::new(renderer)?,
            overlaid: false,
        })
    }

    pub fn invalidate(&mut self) {
        self.history = Default::default();
    }

    pub fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        request: Request<'_>,
    ) -> Result<Painted> {
        let Request {
            snapshot,
            plan,
            textures,
            transform,
            mode,
            scale,
            age,
            timing,
        } = request;
        let mut omitted = Vec::new();
        // Keep the protected path independent of UI resources and old pixels.
        let Some(layout) = &snapshot.shell else {
            self.invalidate();
            let elements = protected(snapshot, renderer, &mut omitted);
            let full = Rectangle::from_size(transform.transform_size(mode));
            let mut frame = renderer.render(target, mode, transform)?;
            clear_target(&mut frame, Color32F::BLACK)?;
            draw_render_elements(&mut frame, scale, &elements, &[full])?;
            let sync = frame.finish()?;
            return Ok(Painted {
                sync,
                damage: vec![Rectangle::from_size(mode)],
                logical_damage: None,
                omitted,
            });
        };
        let overlay = &snapshot.overlay;
        let plan = plan.expect("desktop has a paint plan");
        let p = plan.panel;
        let full = Rectangle::from_size(p.output_size);
        let clients = Clients::import(renderer, snapshot, &mut omitted);
        // Estimate changes relative to the preceding scene while drawing
        // diagnostics. The inspection colours themselves must never persist.
        let age = if overlay.is_some() {
            1
        } else if self.overlaid {
            0
        } else {
            age
        };
        self.overlaid = overlay.is_some();
        let mut damage =
            self.history
                .repair(plan, &clients.windows, layout.revision, transform, age)?;
        let logical_damage = overlay.as_ref().map(|_| {
            let logical = std::mem::take(&mut damage.output);
            damage = damage::Damage::full(full, p.app);
            logical
        });
        let sample = self.effects.prepare(renderer, textures, plan, transform)?;
        let mut frame = renderer.render(
            target,
            transform.invert().transform_size(p.output_size),
            transform,
        )?;
        let query = if let Some((measure, id)) = timing {
            frame
                .with_context(|gl| measure.begin(gl))?
                .map(|q| (measure, id, q))
        } else {
            None
        };
        let clear = Color32F::from(plan.clear);
        if damage.clear() == [full] {
            clear_target(&mut frame, clear)?;
        } else {
            frame.clear(clear, damage.clear())?;
        }
        for step in &plan.steps {
            match step {
                Paint::Sprite(s) => sprite(&mut frame, textures, s, damage.for_clip(s.clip))?,
                Paint::Solid(dst, rgba) => {
                    let local = local_damage(&damage.output, *dst);
                    if !local.is_empty() {
                        frame.draw_solid(*dst, &local, Color32F::from(*rgba))?;
                    }
                }
                Paint::Backdrop(alpha) => self.effects.backdrop(&mut frame, p.app, *alpha)?,
                Paint::Mask {
                    bounds,
                    radius,
                    strips,
                    alpha,
                } => self
                    .effects
                    .mask(&mut frame, p.app, *bounds, *radius, strips, *alpha)?,
                Paint::LowerLayers => {
                    draw_render_elements(&mut frame, scale, &clients.below, &damage.output)?;
                }
                Paint::Windows => {
                    draw_render_elements(&mut frame, 1., &clients.windows, &damage.work)?;
                }
                Paint::UpperLayers => {
                    draw_render_elements(&mut frame, scale, &clients.above, &damage.output)?;
                }
                Paint::Frost(glass) => {
                    for row in glass.rows() {
                        let local = local_damage(&damage.output, row);
                        if !local.is_empty() {
                            frame.draw_solid(row, &local, Color32F::from(glass.tint))?;
                        }
                    }
                }
                Paint::Opening(launch) => self.effects.opening(&mut frame, *launch)?,
                Paint::Handle { bounds, .. } => {
                    if damage.output.iter().any(|r| r.overlaps(*bounds)) {
                        self.effects.handle(&mut frame, *bounds, sample)?;
                    }
                }
            }
        }
        if let Some(overlay) = overlay {
            match overlay {
                Overlay::Regions(colors) => {
                    for (color, regions) in colors {
                        frame.draw_solid(
                            full,
                            regions,
                            Color32F::from(color.map(|c| f32::from(c) / 255.)),
                        )?;
                    }
                }
                Overlay::Damage => frame.draw_solid(
                    full,
                    logical_damage.as_deref().unwrap_or_default(),
                    Color32F::new(0.38, 0.055, 0.11, 0.43),
                )?,
            }
        }
        if let Some((measure, id, q)) = query {
            frame.with_context(|gl| measure.end(gl, id, q))?;
        }
        Ok(Painted {
            sync: frame.finish()?,
            logical_damage,
            damage: damage.output,
            omitted,
        })
    }
}

pub(crate) fn local_damage(damage: &[Rect], dst: Rect) -> Vec<Rect> {
    damage
        .iter()
        .filter_map(|r| {
            let mut clip = r.intersection(dst)?;
            clip.loc -= dst.loc;
            Some(clip)
        })
        .collect()
}

/// Only one Slint renderer runs, and GLES cannot sample what Skia paints.
pub(crate) const FOREIGN: &str = "the interface is not painted with GLES";

fn sprite(
    frame: &mut GlesFrame<'_, '_>,
    textures: &dyn Textures,
    sprite: &Sprite,
    damage: &[Rect],
) -> Result<()> {
    let local = local_damage(damage, sprite.dest);
    if local.is_empty() {
        return Ok(());
    }
    let (texture, src) = textures.sample(sprite.source).context(FOREIGN)?;
    let src = Rectangle::new(
        (src.loc.x, src.loc.y).into(),
        (src.size.w, src.size.h).into(),
    )
    .to_f64();
    Frame::render_texture_from_to(
        frame,
        texture,
        src,
        sprite.dest,
        &local,
        sprite.opaque.as_slice(),
        Transform::Flipped180,
        sprite.alpha,
    )?;
    Ok(())
}

/// Both the protected pass and full desktop redraws bypass geometry. Clear
/// every writable pixel of the bound target, independently of prior clips.
fn clear_target(frame: &mut GlesFrame<'_, '_>, color: Color32F) -> Result<()> {
    // SAFETY: the GLES frame owns the current context and full-output
    // framebuffer. Smithay starts each frame with the full output scissor.
    frame.with_context(|gl| unsafe {
        gl.ClearColor(color.r(), color.g(), color.b(), color.a());
        gl.Clear(ffi::COLOR_BUFFER_BIT);
        gl.ClearColor(0., 0., 0., 0.);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::Backend,
        panel::{Panel, Rotation},
    };

    struct NoTextures;
    impl Textures for NoTextures {
        fn sample(&self, _: Rect) -> Option<(&GlesTexture, Rect)> {
            panic!("protected pass sampled a shell texture")
        }
    }

    #[test]
    #[ignore = "requires a local surfaceless EGL renderer"]
    fn protected_output_clears_the_entire_previous_image() -> Result<()> {
        let mut backend = Backend::headless(false)?;
        let mut composition = Composition::new(backend.renderer().context("no renderer")?)?;
        let size = backend.size();
        let full = Rectangle::from_size(size);
        for transform in [
            Transform::Normal,
            Transform::_90,
            Transform::_180,
            Transform::_270,
        ] {
            let panel = Panel::new(transform.transform_size(size), Rotation::Upright, false);
            let mut scene = SceneSnapshot::lock(None, &panel);
            scene.overlay = Some(Overlay::Damage);
            let (renderer, mut target, _) = backend.bind()?;
            let mut first = renderer.render(&mut target, size, Transform::Normal)?;
            clear_target(&mut first, Color32F::new(1., 0., 1., 1.))?;
            first.finish()?.wait()?;
            let read = |renderer: &mut GlesRenderer, target: &GlesTarget<'_>| -> Result<Vec<u8>> {
                use smithay::backend::{allocator::Fourcc, renderer::ExportMem};
                let mapping = renderer.copy_framebuffer(
                    target,
                    Rectangle::from_size((size.w, size.h).into()),
                    Fourcc::Abgr8888,
                )?;
                crate::capture::read_pixels(renderer, &mapping, size.w)
            };
            let pixels = read(renderer, &target)?;
            assert_eq!(pixels.len(), size.w as usize * size.h as usize * 4);
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| *px == [255, 0, 255, 255])
            );
            drop(target);
            let (renderer, mut target, _) = backend.bind()?;
            let painted = composition.draw(
                renderer,
                &mut target,
                Request {
                    snapshot: &scene,
                    plan: None,
                    textures: &NoTextures,
                    transform,
                    mode: size,
                    scale: panel.pixels_per_logical,
                    age: 1,
                    timing: None,
                },
            )?;
            painted.sync.wait()?;
            assert_eq!(painted.damage, [full]);
            assert!(painted.logical_damage.is_none());
            let black = read(renderer, &target)?;
            assert_eq!(black.len(), pixels.len());
            assert!(
                black
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| *px == [0, 0, 0, 255]),
                "stale pixels at {transform:?}"
            );
        }
        Ok(())
    }
}
