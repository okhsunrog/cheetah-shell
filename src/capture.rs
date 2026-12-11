use anyhow::{Result, ensure};
use smithay::backend::renderer::{
    ExportMem, TextureMapping,
    gles::{GlesMapping, GlesRenderer},
};
use smithay::utils::{Physical, Size};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

pub struct Capture {
    directory: PathBuf,
    index: usize,
    held_color: [u8; 3],
}
impl Capture {
    pub fn new(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;
        Ok(Self {
            directory: path.into(),
            index: 0,
            held_color: [0; 3],
        })
    }
    pub fn first(&self) -> bool {
        self.index == 0
    }
    pub fn done(&self) -> bool {
        self.index == 3
    }
    pub fn record(
        &mut self,
        renderer: &mut GlesRenderer,
        mapping: &GlesMapping,
        size: Size<i32, Physical>,
        panel: &crate::panel::Panel,
    ) -> Result<()> {
        ensure!(
            size.w >= 200 && size.h >= 120,
            "frame check needs a window of at least 200x120"
        );
        let flipped = mapping.flipped();
        let data = renderer.map_texture(mapping)?;
        let stride = size.w as usize * 4;
        let mut pixels = Vec::with_capacity(data.len());
        if flipped {
            for row in data.chunks_exact(stride).rev() {
                pixels.extend_from_slice(row);
            }
        } else {
            pixels.extend_from_slice(data);
        }
        let name = ["fullscreen", "held", "held-next"][self.index];
        let mut enc = png::Encoder::new(
            File::create(self.directory.join(format!("{name}.png")))?,
            size.w as u32,
            size.h as u32,
        );
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&pixels)?;
        let sample = |x: i32, y: i32| -> [u8; 3] {
            let i = y as usize * stride + x as usize * 4;
            pixels[i..i + 3].try_into().unwrap()
        };
        let handle_y = panel.handle.loc.y + panel.handle.size.h / 2;
        let pill = sample(size.w / 2, handle_y);
        let cam = panel.camera;
        ensure!(
            sample(cam.loc.x + cam.size.w / 2, cam.loc.y + cam.size.h / 2) == [0; 3],
            "camera mask missing"
        );
        for group in [panel.clock, panel.indicators] {
            ensure!(
                (group.loc.y..group.loc.y + group.size.h)
                    .any(|y| (group.loc.x..group.loc.x + group.size.w)
                        .any(|x| sample(x, y).iter().all(|v| *v > 200))),
                "missing status group"
            );
        }
        ensure!(
            pill.iter().all(|v| *v > 230),
            "{name}: missing Slint pill: {pill:?}"
        );
        let corner = sample(size.w / 2 + 76, handle_y);
        let edge = sample(panel.app.loc.x + panel.app.size.w / 12, handle_y);
        let background = [13, 23, 31];
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 2);
        // Texture corners are fully transparent, including over a live client.
        if self.index == 0 {
            ensure!(
                !near(edge, background) && !near(corner, background),
                "client missing behind transparent layer"
            );
        } else {
            ensure!(
                near(corner, background) && near(edge, background),
                "held card did not expose background: {corner:?} {edge:?}"
            );
        }
        if self.index > 0 {
            let x = size.w / 4;
            let margin = (panel.app.size.h as f64 * 0.11).round() as i32;
            let top = panel.app.loc.y + margin;
            let bottom = panel.app.loc.y + panel.app.size.h - margin;
            ensure!(
                near(sample(x, top - 2), background)
                    && !near(sample(x, top + 2), background)
                    && !near(sample(x, bottom - 2), background)
                    && near(sample(x, bottom + 2), background),
                "{name}: card edges did not hold their expected positions"
            );
            // Dark translucent surround of the white line over the known background.
            let expected = [16., 32., 43.].map(|c| c * 168. / 255.);
            let blended = std::array::from_fn(|i| {
                (expected[i] + f64::from(background[i]) * (1. - 168. / 255.)).round() as u8
            });
            ensure!(
                near(
                    sample(size.w / 2 + panel.handle.size.w * 50 / 180, handle_y),
                    blended
                ),
                "{name}: wrong Slint alpha blend"
            );
        }
        let active = sample(
            panel.app.loc.x + panel.app.size.w / 2,
            panel.app.loc.y + panel.app.size.h / 3,
        );
        ensure!(active[2] > 140, "missing client content: {active:?}");
        if self.index == 2 {
            ensure!(
                active != self.held_color,
                "client stopped updating while held"
            );
        }
        self.held_color = active;
        self.index += 1;
        Ok(())
    }
}
