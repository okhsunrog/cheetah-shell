//! Execute a frozen paint plan. No window policy, animation or UI callbacks.
mod clients;
mod damage;
mod effects;

use crate::{
    panel::Rect,
    scene::{Overlay, Paint, Plan, Sprite},
    snapshot::SceneSnapshot,
};
use anyhow::Result;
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
    fn sample(&self, source: Rect) -> (&GlesTexture, Rect);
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
    pub overlay: Option<Overlay>,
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
            overlay,
            timing,
        } = request;
        let mut omitted = Vec::new();
        // Keep the protected path independent of UI resources and old pixels.
        let Some(layout) = &snapshot.shell else {
            self.invalidate();
            let sync = clients::protected(
                snapshot,
                renderer,
                target,
                mode,
                transform,
                scale,
                &mut omitted,
            )?;
            return Ok(Painted {
                sync,
                damage: vec![Rectangle::from_size(mode)],
                logical_damage: None,
                omitted,
            });
        };
        let plan = plan.expect("desktop has a paint plan");
        let p = plan.panel;
        let full = Rectangle::from_size(p.output_size);
        let clients = clients::Clients::import(renderer, snapshot, &mut omitted);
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
            // Smithay has bound the output and set a full-target scissor.
            frame.with_context(|gl| unsafe {
                gl.ClearColor(clear.r(), clear.g(), clear.b(), clear.a());
                gl.Clear(ffi::COLOR_BUFFER_BIT);
                gl.ClearColor(0., 0., 0., 0.);
            })?;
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
                            &regions,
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

fn local_damage(damage: &[Rect], dst: Rect) -> Vec<Rect> {
    damage
        .iter()
        .filter_map(|r| {
            let mut clip = r.intersection(dst)?;
            clip.loc -= dst.loc;
            Some(clip)
        })
        .collect()
}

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
    let (texture, src) = textures.sample(sprite.source);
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
