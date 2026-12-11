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
        edge_to_edge: bool,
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
        let background = [13, 23, 31];
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 2);
        let over_client = self.index == 0 && edge_to_edge;
        let ink = if over_client { [99; 3] } else { [237; 3] };
        ensure!(
            near(pill, ink),
            "{name}: wrong handle ink: {pill:?}, expected {ink:?}"
        );
        let edge = sample(panel.handle.loc.x - 3, handle_y);
        let expected = if over_client { [238; 3] } else { background };
        ensure!(
            near(edge, expected),
            "{name}: unexpected handle surround: {edge:?}, expected {expected:?}"
        );
        if self.index > 0 {
            let x = size.w / 4;
            let margin = (panel.app.size.h as f64 * 0.11).round() as i32;
            let top = panel.app.loc.y + margin;
            let bottom = top + (f64::from(panel.client_height(edge_to_edge)) * 0.78).round() as i32;
            ensure!(
                near(sample(x, top - 2), background)
                    && !near(sample(x, top + 2), background)
                    && !near(sample(x, bottom - 2), background)
                    && near(sample(x, bottom + 2), background),
                "{name}: card edges did not hold their expected positions"
            );
        }
        let active = sample(
            panel.app.loc.x + panel.app.size.w / 2,
            panel.app.loc.y + panel.app.size.h / 3,
        );
        ensure!(active[2] > 140, "missing client content: {active:?}");
        // A configure acknowledgement can commit the same buffer again. Wait for
        // the next animated frame; the overall capture deadline catches a frozen client.
        if self.index == 2 && active == self.held_color {
            return Ok(());
        }
        self.held_color = active;
        self.index += 1;
        Ok(())
    }
}
