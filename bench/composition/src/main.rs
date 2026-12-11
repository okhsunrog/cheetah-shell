use anyhow::{Result, bail, ensure};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::DrmNode,
        egl::{EGLContext, EGLDisplay},
        renderer::{
            Bind, Color32F, ExportMem, Frame, ImportMem, Offscreen, Renderer, Texture,
            gles::{GlesRenderer, GlesTexture},
        },
    },
    reexports::gbm::Device,
    utils::{Physical, Rectangle, Size, Transform},
};
use smithay_renderer_vulkan::{NativeRenderer, VulkanRenderer, VulkanTexture};
use std::{fs::OpenOptions, time::Instant};

const NODE: &str = "/dev/dri/renderD128";

fn run<R, T>(mut renderer: R) -> Result<()>
where
    R: ImportMem + Offscreen<T> + ExportMem,
    R::Error: Send + Sync + 'static,
{
    let size: Size<i32, Physical> = (1440, 3120).into();
    let bounds = Rectangle::from_size(size);
    let mut target = renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())?;
    // Two resident opaque app buffers. Moving them exercises scaling and blending
    // without measuring client uploads, shader compilation, KMS or the Slint UI.
    let mut textures = Vec::new();
    for shade in [0x40, 0x90] {
        let pixels: Vec<u8> = (0..720 * 1560)
            .flat_map(|i| [shade, (i / 720 % 220) as u8, (i % 190) as u8, 255])
            .collect();
        textures.push(renderer.import_memory(
            &pixels,
            Fourcc::Abgr8888,
            (720, 1560).into(),
            false,
        )?);
    }
    let mut samples = Vec::new();
    let mut fb = renderer.bind(&mut target)?;
    for index in 0..300 {
        let p = (index as f64 * std::f64::consts::TAU / 60.).cos();
        let width = (950. + 200. * p) as i32;
        let height = width * size.h / size.w;
        let start = Instant::now();
        let mut frame = renderer.render(&mut fb, size, Transform::Normal)?;
        frame.clear(Color32F::new(0.06, 0.1, 0.13, 1.), &[bounds])?;
        for (i, tex) in textures.iter().enumerate() {
            let x = (size.w - width) / 2 + i as i32 * (width + 20) - (100. * p) as i32;
            let dst = Rectangle::new((x, (size.h - height) / 2).into(), (width, height).into());
            frame.render_texture_from_to(
                tex,
                Rectangle::from_size(tex.size()).to_f64(),
                dst,
                &[Rectangle::from_size(dst.size)],
                &[],
                Transform::Normal,
                1.,
            )?;
        }
        // One frame in flight on both paths. This metric includes CPU recording,
        // driver submission and GPU completion, and excludes display presentation.
        frame.finish()?.wait()?;
        if index >= 60 {
            samples.push(start.elapsed().as_micros());
        }
    }
    let at = Rectangle::new((size.w / 2, size.h / 2).into(), (1, 1).into());
    let mapping = renderer.copy_framebuffer(&fb, at, Fourcc::Abgr8888)?;
    let color = renderer.map_texture(&mapping)?;
    ensure!(
        color.len() >= 4 && (60..=68).contains(&color[0]),
        "invalid center pixel {color:?}"
    );
    println!(
        "size={}x{} center={:?} samples_us={samples:?}",
        size.w,
        size.h,
        &color[..4]
    );
    samples.sort_unstable();
    println!(
        "p50_us={} p95_us={} p99_us={} over_8333us={}/{}",
        samples[119],
        samples[227],
        samples[237],
        samples.iter().filter(|v| **v > 8333).count(),
        samples.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("gles") => {
            let file = OpenOptions::new().read(true).write(true).open(NODE)?;
            let display = unsafe { EGLDisplay::new(Device::new(file)?)? };
            let context = EGLContext::new(&display)?;
            run::<_, GlesTexture>(unsafe { GlesRenderer::new(context)? })
        }
        Some("vulkan") => {
            let mut vk = VulkanRenderer::new();
            vk.init_from_drm_node(Some(&DrmNode::from_path(NODE)?))?;
            println!("device={}", vk.info.device_name);
            let mut renderer = NativeRenderer::new(vk)?;
            renderer.prepare_output_format(Fourcc::Abgr8888)?;
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            loop {
                renderer.poll_preparation()?;
                match Offscreen::<VulkanTexture>::create_buffer(
                    &mut renderer,
                    Fourcc::Abgr8888,
                    (16, 16).into(),
                ) {
                    Ok(mut target) => match renderer.bind(&mut target) {
                        Ok(mut fb) => {
                            match renderer.render(&mut fb, (16, 16).into(), Transform::Normal) {
                                Ok(frame) => {
                                    frame.finish()?.wait()?;
                                    break;
                                }
                                Err(e) if e.is_busy() => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                        Err(e) if e.is_busy() => {}
                        Err(e) => return Err(e.into()),
                    },
                    Err(e) if e.is_busy() => {}
                    Err(e) => return Err(e.into()),
                }
                ensure!(
                    Instant::now() < deadline,
                    "output format preparation timed out"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let result = run::<_, VulkanTexture>(renderer);
            smithay_renderer_vulkan::lifecycle::shutdown_workers(std::time::Duration::from_secs(3))
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            result
        }
        _ => bail!("expected gles or vulkan"),
    }
}
