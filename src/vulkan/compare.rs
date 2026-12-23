//! `CHEETAH_COMPARE=N`: every Nth frame, GLES draws the whole scene that Vulkan
//! has just composed, and both pictures are compared. Vulkan may have repaired
//! only a part of its buffer, so this checks the damage as well as the shaders.
use crate::{
    capture::read_pixels,
    panel::Rect,
    render::{Composition, Request},
};
use anyhow::Result;
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, ExportMem, Offscreen,
            gles::{GlesRenderer, GlesTexture},
            sync::SyncPoint,
        },
    },
    utils::Rectangle,
};
use std::path::Path;

pub struct Comparison {
    gles: Composition,
    every: u64,
    frame: u64,
    worst: usize,
}

impl Comparison {
    pub fn from_env(renderer: &mut GlesRenderer) -> Option<Self> {
        let every = std::env::var("CHEETAH_COMPARE").ok()?.parse().ok()?;
        Some(Self {
            gles: Composition::new(renderer).ok()?,
            every,
            frame: 0,
            worst: 0,
        })
    }

    pub fn due(&mut self) -> bool {
        self.frame += 1;
        self.frame.is_multiple_of(self.every)
    }

    /// `handle` is left out: the renderers shade it differently on purpose.
    pub fn run(
        &mut self,
        renderer: &mut GlesRenderer,
        screen: &mut Dmabuf,
        done: &SyncPoint,
        request: Request<'_>,
        handle: Rect,
    ) -> Result<()> {
        let size = request.mode;
        let all = Rectangle::from_size((size.w, size.h).into());
        // GLES cannot draw what Skia painted. Then this only takes pictures.
        let painted_elsewhere = request.plan.is_some_and(|plan| {
            plan.sources()
                .any(|source| request.textures.sample(source).is_none())
        });
        done.wait()?;
        let shown = {
            let target = renderer.bind(screen)?;
            let mapping = renderer.copy_framebuffer(&target, all, Fourcc::Abgr8888)?;
            read_pixels(renderer, &mapping, size.w)?
        };
        if painted_elsewhere {
            let path = Path::new("/var/tmp/shelldev/vulkan.png");
            return save(path, &shown, size.w as u32, size.h as u32);
        }
        let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, all.size)?;
        let mut target = renderer.bind(&mut texture)?;
        self.gles.invalidate();
        let painted = self.gles.draw(renderer, &mut target, request)?;
        painted.sync.wait()?;
        let mapping = renderer.copy_framebuffer(&target, all, Fourcc::Abgr8888)?;
        drop(target);
        let wanted = read_pixels(renderer, &mapping, size.w)?;

        let width = size.w as usize;
        let (mut most, mut bad) = (0, 0);
        let (mut low, mut high) = ((i32::MAX, i32::MAX), (0, 0));
        for (i, (a, b)) in shown
            .as_chunks::<4>()
            .0
            .iter()
            .zip(wanted.as_chunks::<4>().0)
            .enumerate()
        {
            let far = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
            if far <= 2 {
                continue;
            }
            let at = ((i % width) as i32, (i / width) as i32);
            if handle.contains(at) {
                continue;
            }
            most = most.max(far);
            bad += 1;
            low = (low.0.min(at.0), low.1.min(at.1));
            high = (high.0.max(at.0), high.1.max(at.1));
        }
        tracing::info!(
            frame = self.frame,
            different = bad,
            most,
            ?low,
            ?high,
            "Vulkan against GLES"
        );
        if bad > self.worst {
            self.worst = bad;
            for (name, pixels) in [("vulkan", &shown), ("gles", &wanted)] {
                save(
                    &Path::new("/var/tmp/shelldev").join(format!("{name}.png")),
                    pixels,
                    size.w as u32,
                    size.h as u32,
                )?;
            }
        }
        Ok(())
    }
}

fn save(path: &Path, pixels: &[u8], width: u32, height: u32) -> Result<()> {
    let mut png = png::Encoder::new(std::fs::File::create(path)?, width, height);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.set_compression(png::Compression::Fast);
    png.write_header()?.write_image_data(pixels)?;
    Ok(())
}
