//! Execute a frozen paint plan with Vulkan. The order of the layers and the
//! damage come from the same code as for GLES.
use super::{
    image::Texture,
    pipeline::{Program, Push},
    renderer::{VulkanFrame, VulkanRenderer},
};
use crate::{
    panel::Rect,
    render::{Clients, Painted, Request, Textures, damage, local_damage, protected},
    scene::{Overlay, Paint, Plan, Sprite},
};
use anyhow::{Context, Result};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{Bind, Color32F, Frame, Renderer, utils::draw_render_elements},
    },
    utils::{Rectangle, Transform},
};

pub struct Composition {
    history: damage::History,
    /// The blurred wallpaper for one size of the work area, and which it is.
    backdrop: Option<((i32, i32, u32), Texture)>,
    overlaid: bool,
}

impl Composition {
    pub fn new() -> Self {
        Self {
            history: Default::default(),
            backdrop: None,
            overlaid: false,
        }
    }

    pub fn invalidate(&mut self) {
        self.history = Default::default();
    }

    pub fn draw(
        &mut self,
        renderer: &mut VulkanRenderer,
        target: &mut Dmabuf,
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
        let mut target = renderer.bind(target)?;
        let Some(layout) = &snapshot.shell else {
            self.invalidate();
            let elements = protected(snapshot, renderer, &mut omitted);
            let full = Rectangle::from_size(transform.transform_size(mode));
            let mut frame = renderer.render(&mut target, mode, transform)?;
            frame.clear(Color32F::BLACK, &[full])?;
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
        let plan = plan.context("desktop has a paint plan")?;
        let p = plan.panel;
        let full = Rectangle::from_size(p.output_size);
        let clients = Clients::import(renderer, snapshot, &mut omitted);
        // As in `render`: inspection colours must not stay in a buffer.
        let age = if overlay.is_some() {
            1
        } else if self.overlaid {
            0
        } else {
            age
        };
        self.overlaid = overlay.is_some();
        // Glass needs all of what is behind it to be drawn once more, also what
        // the screen still has.
        let content = clients.content(layout.revision);
        let panes: Vec<_> = plan
            .steps
            .iter()
            .filter_map(|step| {
                let Paint::Frost(glass) = step else {
                    return None;
                };
                // The wallpaper does not change with the windows.
                let content = if plan.shows_clients(glass.below) {
                    content
                } else {
                    layout.revision
                };
                let shown = (transform, content, plan.fingerprint(glass.below));
                renderer.stale(glass, shown).then_some((glass.pane, shown))
            })
            .collect();
        let mut damage =
            self.history
                .repair(plan, &clients.windows, layout.revision, transform, age)?;
        if !panes.is_empty() {
            damage = damage::Damage::full(full, p.app);
        }
        let logical_damage = overlay.as_ref().map(|_| {
            let logical = std::mem::take(&mut damage.output);
            damage = damage::Damage::full(full, p.app);
            logical
        });
        if let Some(source) = plan.backdrop {
            self.prepare_backdrop(renderer, textures, plan, source)?;
        }
        let mut timing = timing;
        if let Some((timeline, id)) = &mut timing {
            renderer.measure = Some(id.raw());
            while let Some((tag, ns)) = renderer.measured.pop_front() {
                timeline.gpu(tag, ns);
            }
        }
        let mut frame = renderer.render(
            &mut target,
            transform.invert().transform_size(p.output_size),
            transform,
        )?;
        frame.clear(Color32F::from(plan.clear), damage.clear())?;
        let mut starts = Vec::with_capacity(plan.steps.len());
        for step in &plan.steps {
            starts.push(frame.len());
            match step {
                Paint::Sprite(s) => {
                    let picture = interface(textures, s.source)?;
                    sprite(&mut frame, picture, s, damage.for_clip(s.clip))?;
                }
                Paint::Solid(dst, rgba) => {
                    let local = local_damage(&damage.output, *dst);
                    frame.draw_solid(*dst, &local, Color32F::from(*rgba))?;
                }
                Paint::Backdrop(alpha) => {
                    let texture = self.backdrop()?;
                    // The work area under a sheet is repainted as a whole.
                    frame.render_texture_from_to(
                        texture,
                        Rectangle::from_size(texture.dimensions().into()),
                        p.app,
                        &[Rectangle::from_size(p.app.size)],
                        &[Rectangle::from_size(p.app.size)],
                        Transform::Normal,
                        *alpha,
                    )?;
                }
                Paint::Mask {
                    bounds,
                    radius,
                    strips,
                    alpha,
                } => {
                    let (w, h) = (bounds.size.w as f32, bounds.size.h as f32);
                    let (x, y) = (bounds.loc.x as f32, bounds.loc.y as f32);
                    let area = (p.app.size.w as f32, p.app.size.h as f32);
                    let push = Push {
                        a: [area.0, area.1, (x + w / 2.) / area.0, (y + h / 2.) / area.1],
                        b: [w / 2., h / 2., *radius as f32, *alpha],
                        ..Default::default()
                    };
                    frame.draw(Program::Card, self.backdrop()?, p.app, strips, push);
                }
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
                    let shown = panes.iter().find(|(pane, _)| *pane == glass.pane);
                    let below = starts[glass.below];
                    frame.frost(glass, &damage.output, below, shown.map(|(_, shown)| *shown))?;
                }
                Paint::Opening(launch) => {
                    let size = launch.card.size;
                    let push = Push {
                        a: [size.w as f32, size.h as f32, launch.corner, launch.badge],
                        b: [launch.alpha, 0., 0., 0.],
                        ..Default::default()
                    };
                    frame.over(
                        Program::Opening,
                        launch.card,
                        &[Rectangle::from_size(size)],
                        push,
                    );
                }
                Paint::Handle { bounds, .. } => {
                    if damage.output.iter().any(|r| r.overlaps(*bounds)) {
                        frame.handle(*bounds);
                    }
                }
            }
        }
        match overlay {
            Some(Overlay::Regions(colors)) => {
                for (color, regions) in colors {
                    frame.draw_solid(
                        full,
                        regions,
                        Color32F::from(color.map(|c| f32::from(c) / 255.)),
                    )?;
                }
            }
            Some(Overlay::Damage) => frame.draw_solid(
                full,
                logical_damage.as_deref().unwrap_or_default(),
                Color32F::new(0.38, 0.055, 0.11, 0.43),
            )?,
            None => {}
        }
        Ok(Painted {
            sync: frame.finish()?,
            logical_damage,
            damage: damage.output,
            omitted,
        })
    }

    fn backdrop(&self) -> Result<&Texture> {
        Ok(&self.backdrop.as_ref().context("prepared backdrop")?.1)
    }

    fn prepare_backdrop(
        &mut self,
        renderer: &mut VulkanRenderer,
        textures: &dyn Textures,
        plan: &Plan,
        source: Rect,
    ) -> Result<()> {
        let area = plan.panel.app.size;
        let key = (area.w, area.h, plan.wallpaper);
        if self.backdrop.as_ref().is_some_and(|(k, _)| *k == key) {
            return Ok(());
        }
        let size = ((area.w / 12).max(32), (area.h / 12).max(32));
        let mut texture = Texture::target(&renderer.dev, Fourcc::Abgr8888, size.into())?;
        let (wallpaper, src) = interface(textures, source)?;
        let (w, h) = wallpaper.dimensions();
        let norm = |x: i32, y: i32| [(f64::from(x) / w) as f32, (f64::from(y) / h) as f32];
        let (origin, extent) = (norm(src.loc.x, src.loc.y), norm(src.size.w, src.size.h));
        let sigma = area.w.min(area.h) as f32 * 0.075;
        let push = Push {
            a: [origin[0], origin[1], extent[0], extent[1]],
            b: [
                sigma * extent[0] / area.w as f32,
                sigma * extent[1] / area.h as f32,
                0.,
                0.,
            ],
            ..Default::default()
        };
        let mut target = renderer.bind(&mut texture)?;
        let mut frame = renderer.render(&mut target, size.into(), Transform::Normal)?;
        let whole = Rectangle::from_size(size.into());
        frame.fill(
            Program::Blur,
            wallpaper,
            Rectangle::new(
                (src.loc.x, src.loc.y).into(),
                (src.size.w, src.size.h).into(),
            )
            .to_f64(),
            whole,
            Transform::Normal,
            push,
        );
        let _ = frame.finish()?;
        self.backdrop = Some((key, texture));
        Ok(())
    }
}

/// A part of the interface: its texture and where in it.
fn interface(textures: &dyn Textures, source: Rect) -> Result<(&Texture, Rect)> {
    textures
        .canvas(source)
        .context("the interface is not painted with Vulkan")
}

fn sprite(
    frame: &mut VulkanFrame<'_, '_>,
    (texture, src): (&Texture, Rect),
    sprite: &Sprite,
    damage: &[Rect],
) -> Result<()> {
    let src = Rectangle::new(
        (src.loc.x, src.loc.y).into(),
        (src.size.w, src.size.h).into(),
    )
    .to_f64();
    frame.render_texture_from_to(
        texture,
        src,
        sprite.dest,
        &local_damage(damage, sprite.dest),
        sprite.opaque.as_slice(),
        Transform::Normal,
        sprite.alpha,
    )?;
    Ok(())
}
