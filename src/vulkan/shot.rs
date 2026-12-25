//! `CHEETAH_SHOT=FILE`: keeps a picture of the screen in FILE, renewed every
//! `CHEETAH_SHOT_EVERY` frames (30). For looking at the shell on the phone.
use super::{image::Texture, renderer::VulkanRenderer};
use anyhow::{Result, bail};
use ash::vk;
use smithay::backend::{
    allocator::{Fourcc, dmabuf::Dmabuf},
    renderer::{Bind, Texture as _, sync::SyncPoint},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
};

/// The newest picture that nobody has compressed yet.
type Desk = Arc<(Mutex<Option<Picture>>, Condvar)>;

struct Picture {
    size: [u32; 2],
    pixels: Vec<u8>,
}

pub struct Shots {
    desk: Desk,
    every: u64,
    frame: u64,
}

impl Shots {
    pub fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("CHEETAH_SHOT")?);
        let every = std::env::var("CHEETAH_SHOT_EVERY");
        let desk = Desk::default();
        let theirs = desk.clone();
        let writer = std::thread::Builder::new().name("shots".into());
        let started = writer.spawn(move || {
            loop {
                let picture = {
                    let waiting = theirs.0.lock().expect("no panics with it");
                    let mut waiting = theirs.1.wait_while(waiting, |p| p.is_none()).expect("same");
                    waiting.take().expect("waited for it")
                };
                if let Err(e) = write(&path, &picture) {
                    tracing::warn!(%e, ?path, "picture of the screen");
                }
            }
        });
        started.ok()?;
        Some(Self {
            desk,
            every: every.ok().and_then(|n| n.parse().ok()).unwrap_or(30).max(1),
            frame: 0,
        })
    }

    pub fn take(
        &mut self,
        renderer: &mut VulkanRenderer,
        screen: &mut Dmabuf,
        done: &SyncPoint,
    ) -> Result<()> {
        self.frame += 1;
        if !self.frame.is_multiple_of(self.every) {
            return Ok(());
        }
        done.wait()?;
        let texture = renderer.bind(screen)?.0;
        let picture = Picture {
            pixels: read(renderer, &texture)?,
            size: [texture.width(), texture.height()],
        };
        *self.desk.0.lock().expect("no panics with it") = Some(picture);
        self.desk.1.notify_one();
        Ok(())
    }
}

/// Compressing takes longer than a frame has.
fn write(path: &Path, picture: &Picture) -> Result<()> {
    // A reader never sees half a picture.
    let part = path.with_extension("part");
    let file = std::fs::File::create(&part)?;
    let mut png = png::Encoder::new(file, picture.size[0], picture.size[1]);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.set_compression(png::Compression::Fast);
    png.write_header()?.write_image_data(&picture.pixels)?;
    Ok(std::fs::rename(part, path)?)
}

/// The pixels of a finished frame as RGBA. Waits for the GPU.
fn read(renderer: &VulkanRenderer, texture: &Texture) -> Result<Vec<u8>> {
    let swap = match texture.0.code {
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => false,
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => true,
        code => bail!("no pictures of {code:?}"),
    };
    let dev = &renderer.dev;
    let vk_dev = &dev.handle;
    let (width, height) = (texture.width(), texture.height());
    let size = u64::from(width) * u64::from(height) * 4;
    // SAFETY: every object is made here and destroyed after the queue is idle.
    // The caller has waited for the frame, so the image is at rest.
    unsafe {
        let buffer = vk_dev.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk::BufferUsageFlags::TRANSFER_DST),
            None,
        )?;
        let need = vk_dev.get_buffer_memory_requirements(buffer);
        // Reading past the CPU's cache takes longer than the frame.
        let shared = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let cached = shared | vk::MemoryPropertyFlags::HOST_CACHED;
        let kind = dev
            .memory_type(need.memory_type_bits, cached)
            .or_else(|_| dev.memory_type(need.memory_type_bits, shared))?;
        let memory = vk_dev.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(need.size)
                .memory_type_index(kind),
            None,
        )?;
        vk_dev.bind_buffer_memory(buffer, memory, 0)?;
        let pool = vk_dev.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(dev.family),
            None,
        )?;
        let cmd = vk_dev.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .command_buffer_count(1),
        )?[0];
        vk_dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())?;
        let (rest, copy) = (
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        );
        let all = vk::PipelineStageFlags2::ALL_COMMANDS;
        let access = vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE;
        let turn = |from, to, owner, next| {
            let barrier = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(all)
                .src_access_mask(access)
                .dst_stage_mask(all)
                .dst_access_mask(access)
                .old_layout(from)
                .new_layout(to)
                .src_queue_family_index(owner)
                .dst_queue_family_index(next)
                .image(texture.0.image)
                .subresource_range(super::image::COLOR)];
            let info = vk::DependencyInfo::default().image_memory_barriers(&barrier);
            vk_dev.cmd_pipeline_barrier2(cmd, &info);
        };
        turn(rest, copy, vk::QUEUE_FAMILY_FOREIGN_EXT, dev.family);
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                layer_count: 1,
                ..Default::default()
            })
            .image_extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            });
        vk_dev.cmd_copy_image_to_buffer(cmd, texture.0.image, copy, buffer, &[region]);
        turn(copy, rest, dev.family, vk::QUEUE_FAMILY_FOREIGN_EXT);
        vk_dev.end_command_buffer(cmd)?;
        let cmds = [cmd];
        let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
        vk_dev.queue_submit(dev.queue, &submit, vk::Fence::null())?;
        vk_dev.queue_wait_idle(dev.queue)?;
        let data = vk_dev.map_memory(memory, 0, size, vk::MemoryMapFlags::empty())?;
        let mut pixels = std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec();
        vk_dev.destroy_command_pool(pool, None);
        vk_dev.destroy_buffer(buffer, None);
        vk_dev.free_memory(memory, None);
        if swap {
            pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.swap(0, 2));
        }
        Ok(pixels)
    }
}
