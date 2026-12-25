//! Shader and texture resources private to one GLES context.
use super::Textures;
use crate::{layout::Launch, panel::Rect, scene::Paint};
use anyhow::{Context as _, Result};
use smithay::{
    backend::renderer::{
        Bind, Frame, Offscreen, Renderer, Texture,
        gles::{
            GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
            UniformType, ffi,
        },
    },
    utils::{Rectangle, Transform},
};

pub(super) struct Effects {
    program: GlesTexProgram,
    opening_program: GlesTexProgram,
    blur_program: GlesTexProgram,
    card_program: GlesTexProgram,
    backdrop: Option<((i32, i32, u32), GlesTexture)>,
    samples: GlesTexture,
}

impl Effects {
    pub fn new(renderer: &mut GlesRenderer) -> Result<Self> {
        let program = renderer.compile_custom_texture_shader(
            include_str!("../handle.frag"),
            &[
                UniformName::new("dimensions", UniformType::_2f),
                UniformName::new("adaptive", UniformType::_1f),
            ],
        )?;
        let blur_program = renderer.compile_custom_texture_shader(
            include_str!("../blur.frag"),
            &["origin", "extent", "sigma"].map(|name| UniformName::new(name, UniformType::_2f)),
        )?;
        let card_program = renderer.compile_custom_texture_shader(
            include_str!("../card.frag"),
            &[
                UniformName::new("screen", UniformType::_2f),
                UniformName::new("center", UniformType::_2f),
                UniformName::new("half_size", UniformType::_2f),
                UniformName::new("radius", UniformType::_1f),
            ],
        )?;
        let opening_program = renderer.compile_custom_texture_shader(
            include_str!("../opening.frag"),
            &[
                UniformName::new("dimensions", UniformType::_2f),
                UniformName::new("corner", UniformType::_1f),
                UniformName::new("badge", UniformType::_1f),
            ],
        )?;
        let samples =
            renderer.create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, (1, 1).into())?;
        Ok(Self {
            program,
            opening_program,
            blur_program,
            card_program,
            backdrop: None,
            samples,
        })
    }
    // Blur only the static wallpaper. Cache by orientation and physical size,
    // independent of atlas refreshes (clock, task headers, settings, ...).
    fn prepare_backdrop(
        &mut self,
        renderer: &mut GlesRenderer,
        ui: &dyn Textures,
        plan: &crate::scene::Plan,
        src: Rect,
    ) -> Result<()> {
        let area = plan.panel.app;
        let key = (area.size.w, area.size.h, plan.wallpaper);
        if self.backdrop.as_ref().is_some_and(|(k, _)| *k == key) {
            return Ok(());
        }
        let size = ((area.size.w / 12).max(32), (area.size.h / 12).max(32));
        let mut texture: GlesTexture =
            renderer.create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, size.into())?;
        // It is drawn twelve times larger. With GL's default of repeating, the
        // rim of the screen would take colour from the opposite side.
        renderer.with_context(|gl| unsafe {
            gl.BindTexture(ffi::TEXTURE_2D, texture.tex_id());
            for wrap in [ffi::TEXTURE_WRAP_S, ffi::TEXTURE_WRAP_T] {
                gl.TexParameteri(ffi::TEXTURE_2D, wrap, ffi::CLAMP_TO_EDGE as i32);
            }
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        })?;
        let mut target = renderer.bind(&mut texture)?;
        let mut frame = renderer.render(&mut target, size.into(), Transform::Normal)?;
        let (source, src) = ui.sample(src).context(super::FOREIGN)?;
        let y = src.loc.y;
        let dest = Rectangle::from_size(size.into());
        let norm = |x: i32, y: i32| {
            (
                x as f32 / source.width() as f32,
                y as f32 / source.height() as f32,
            )
        };
        let extent = norm(src.size.w, src.size.h);
        let sigma = (area.size.w.min(area.size.h) as f32) * 0.075;
        frame.render_texture_from_to(
            source,
            Rectangle::new((src.loc.x, y).into(), (src.size.w, src.size.h).into()).to_f64(),
            dest,
            &[dest],
            &[],
            Transform::Flipped180,
            1.,
            Some(&self.blur_program),
            &[
                Uniform::new("origin", norm(src.loc.x, y)),
                Uniform::new("extent", extent),
                Uniform::new(
                    "sigma",
                    (
                        sigma * extent.0 / area.size.w as f32,
                        sigma * extent.1 / area.size.h as f32,
                    ),
                ),
            ],
        )?;
        let _ = frame.finish()?;
        drop(target);
        self.backdrop = Some((key, texture));
        Ok(())
    }

    pub fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        textures: &dyn Textures,
        plan: &crate::scene::Plan,
        transform: Transform,
    ) -> Result<Option<Rect>> {
        if let Some(src) = plan.backdrop {
            self.prepare_backdrop(renderer, textures, plan, src)?;
        }
        let sample = plan
            .steps
            .iter()
            .find_map(|step| match step {
                Paint::Handle { sample, .. } => *sample,
                _ => None,
            })
            .map(|row| {
                transform
                    .invert()
                    .transform_rect_in(row, &plan.panel.output_size)
            });
        if let Some(sample) = sample {
            let sample_size = (sample.size.w, sample.size.h).into();
            if self.samples.size() != sample_size {
                self.samples = renderer
                    .create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, sample_size)?;
            }
        }
        Ok(sample)
    }

    pub fn backdrop(&self, frame: &mut GlesFrame<'_, '_>, area: Rect, alpha: f32) -> Result<()> {
        let (_, tex) = self.backdrop.as_ref().expect("prepared backdrop");
        frame.render_texture_from_to(
            tex,
            Rectangle::from_size(tex.size()).to_f64(),
            area,
            &[Rectangle::from_size(area.size)],
            &[],
            Transform::Normal,
            alpha,
            None,
            &[],
        )?;
        Ok(())
    }

    pub fn mask(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        area: Rect,
        bounds: Rect,
        radius: i32,
        strips: &[Rect],
        alpha: f32,
    ) -> Result<()> {
        let (_, tex) = self.backdrop.as_ref().expect("prepared backdrop");
        let (w, h) = (bounds.size.w, bounds.size.h);
        let (x, y) = (bounds.loc.x, bounds.loc.y);
        let screen = (area.size.w as f32, area.size.h as f32);
        let half = (w as f32 * 0.5, h as f32 * 0.5);
        frame.render_texture_from_to(
            tex,
            Rectangle::from_size(tex.size()).to_f64(),
            area,
            strips,
            &[],
            Transform::Normal,
            alpha,
            Some(&self.card_program),
            &[
                Uniform::new("screen", screen),
                Uniform::new(
                    "center",
                    (
                        (x as f32 + half.0) / screen.0,
                        (y as f32 + half.1) / screen.1,
                    ),
                ),
                Uniform::new("half_size", half),
                Uniform::new("radius", radius as f32),
            ],
        )?;

        Ok(())
    }

    pub fn opening(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        Launch {
            card,
            alpha,
            corner,
            badge,
        }: Launch,
    ) -> Result<()> {
        let (w, h) = (card.size.w, card.size.h);
        frame.render_texture_from_to(
            &self.samples,
            Rectangle::from_size(self.samples.size()).to_f64(),
            card,
            &[Rectangle::from_size(card.size)],
            &[],
            Transform::Normal,
            alpha,
            Some(&self.opening_program),
            &[
                Uniform::new("dimensions", (w as f32, h as f32)),
                Uniform::new("corner", corner),
                Uniform::new("badge", badge),
            ],
        )?;

        Ok(())
    }

    pub fn handle(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        handle: Rect,
        sample: Option<Rect>,
    ) -> Result<()> {
        let width = handle.size.w;
        let adaptive = if let Some(sample) = sample {
            frame.with_context(|gl| unsafe {
                let mut read_buffer = 0;
                let mut framebuffer = 0;
                gl.GetIntegerv(ffi::READ_BUFFER, &mut read_buffer);
                gl.GetIntegerv(ffi::READ_FRAMEBUFFER_BINDING, &mut framebuffer);
                gl.ReadBuffer(if framebuffer == 0 {
                    ffi::BACK
                } else {
                    ffi::COLOR_ATTACHMENT0
                });
                let mut previous = 0;
                gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut previous);
                gl.BindTexture(ffi::TEXTURE_2D, self.samples.tex_id());
                gl.CopyTexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    0,
                    0,
                    sample.loc.x,
                    sample.loc.y,
                    sample.size.w,
                    sample.size.h,
                );
                gl.BindTexture(ffi::TEXTURE_2D, previous as u32);
                gl.ReadBuffer(read_buffer as u32);
            })?;
            if sample.size.w == 1 { 2. } else { 1. }
        } else {
            0.
        };
        frame.render_texture_from_to(
            &self.samples,
            Rectangle::from_size(self.samples.size()).to_f64(),
            handle,
            &[Rectangle::from_size(handle.size)],
            &[],
            Transform::Normal,
            1.,
            Some(&self.program),
            &[
                Uniform::new("dimensions", (width as f32, handle.size.h as f32)),
                Uniform::new("adaptive", adaptive),
            ],
        )?;
        Ok(())
    }
}
