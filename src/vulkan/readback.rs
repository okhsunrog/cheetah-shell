//! The pixels of a composed frame for a screenshot, read without holding up the
//! frames after it.
use super::{device::Device, image::Texture, renderer::VulkanRenderer};
use anyhow::{Result, ensure};
use ash::vk;
use smithay::backend::{
    allocator::{Fourcc, dmabuf::Dmabuf},
    renderer::{Bind, Texture as _},
};
use std::sync::Arc;

/// A copy of a composed frame on its way from the GPU. Any thread may wait
/// for it.
pub struct Readback {
    dev: Arc<Device>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pool: vk::CommandPool,
    fence: vk::Fence,
    size: u64,
    code: Fourcc,
    /// The picture must not go before the copy is over.
    _screen: Texture,
}

impl Drop for Readback {
    fn drop(&mut self) {
        let dev = &self.dev.handle;
        // SAFETY: only this owns the objects. Null ones were never made, and
        // the copy is over, if it was ever sent.
        unsafe {
            if self.fence != vk::Fence::null() {
                let _ = dev.wait_for_fences(&[self.fence], true, u64::MAX);
            }
            dev.destroy_fence(self.fence, None);
            dev.destroy_command_pool(self.pool, None);
            dev.destroy_buffer(self.buffer, None);
            dev.free_memory(self.memory, None);
        }
    }
}

impl Readback {
    /// Copies the frame that `renderer` has just drawn to `screen`. The queue
    /// does it after the drawing, and nobody waits here.
    pub fn start(renderer: &mut VulkanRenderer, screen: &mut Dmabuf) -> Result<Self> {
        let texture = renderer.bind(screen)?.0;
        let code = texture.0.code;
        ensure!(channels(code).is_some(), "no pictures of {code:?}");
        let (width, height) = (texture.width(), texture.height());
        let mut this = Self {
            dev: renderer.dev.clone(),
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            pool: vk::CommandPool::null(),
            fence: vk::Fence::null(),
            size: u64::from(width) * u64::from(height) * 4,
            code,
            _screen: texture.clone(),
        };
        let dev = this.dev.clone();
        let vk_dev = &dev.handle;
        // SAFETY: every object belongs to `this`, which lets them live until the
        // copy is over. The frame was submitted to the same queue before, and the
        // barriers wait for it.
        unsafe {
            this.buffer = vk_dev.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(this.size)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST),
                None,
            )?;
            let need = vk_dev.get_buffer_memory_requirements(this.buffer);
            use vk::MemoryPropertyFlags as Memory;
            let visible = Memory::HOST_VISIBLE | Memory::HOST_COHERENT;
            // The CPU reads all of it, which takes long without its cache.
            let kind = dev
                .memory_type(need.memory_type_bits, visible | Memory::HOST_CACHED)
                .or_else(|_| dev.memory_type(need.memory_type_bits, visible))?;
            this.memory = vk_dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(kind),
                None,
            )?;
            vk_dev.bind_buffer_memory(this.buffer, this.memory, 0)?;
            this.pool = vk_dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(dev.family),
                None,
            )?;
            let cmd = vk_dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(this.pool)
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
            vk_dev.cmd_copy_image_to_buffer(cmd, texture.0.image, copy, this.buffer, &[region]);
            turn(copy, rest, dev.family, vk::QUEUE_FAMILY_FOREIGN_EXT);
            vk_dev.end_command_buffer(cmd)?;
            let fence = vk_dev.create_fence(&vk::FenceCreateInfo::default(), None)?;
            let cmds = [cmd];
            let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
            if let Err(e) = vk_dev.queue_submit(dev.queue, &submit, fence) {
                vk_dev.destroy_fence(fence, None);
                return Err(e.into());
            }
            this.fence = fence;
        }
        Ok(this)
    }

    /// The pixels as RGBA. Waits for the GPU.
    pub fn finish(self) -> Result<Vec<u8>> {
        let dev = &self.dev.handle;
        // SAFETY: the memory is mapped once, after the copy, and all of it was
        // written.
        let mut pixels = unsafe {
            dev.wait_for_fences(&[self.fence], true, 5_000_000_000)?;
            let data = dev.map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty())?;
            let pixels = std::slice::from_raw_parts(data.cast::<u8>(), self.size as usize).to_vec();
            dev.unmap_memory(self.memory);
            pixels
        };
        to_rgba(&mut pixels, self.code);
        Ok(pixels)
    }
}

/// Where red, green and blue begin in the four bytes of a pixel, and how many
/// bits of each are too many.
fn channels(code: Fourcc) -> Option<([u32; 3], u32)> {
    Some(match code {
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => ([0, 8, 16], 0),
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => ([16, 8, 0], 0),
        Fourcc::Abgr2101010 | Fourcc::Xbgr2101010 => ([0, 10, 20], 2),
        Fourcc::Argb2101010 | Fourcc::Xrgb2101010 => ([20, 10, 0], 2),
        _ => return None,
    })
}

fn to_rgba(pixels: &mut [u8], code: Fourcc) {
    let Some((starts, spare)) = channels(code) else {
        return;
    };
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let all = u32::from_le_bytes(*pixel);
        let [red, green, blue] = starts.map(|start| (all >> (start + spare)) as u8);
        *pixel = [red, green, blue, 255];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_of_the_screen_becomes_eight_bits_of_each_colour() {
        let expected = [0x12, 0x80, 0xff, 255];
        let wide = |a: u32, b: u32| (a << 22) | (0x80 << 12) | (b << 2) | 0x3;
        for (code, value) in [
            (Fourcc::Xbgr8888, 0x00ff_8012_u32),
            (Fourcc::Argb8888, 0xff12_80ff),
            (Fourcc::Xrgb2101010, wide(0x12, 0xff)),
            (Fourcc::Abgr2101010, wide(0xff, 0x12)),
        ] {
            let mut pixel = value.to_le_bytes();
            to_rgba(&mut pixel, code);
            assert_eq!(pixel, expected, "{code:?}");
        }
        assert!(channels(Fourcc::Nv12).is_none());
    }

    #[test]
    #[ignore = "requires the phone's GPU"]
    fn a_drawn_frame_comes_back_pixel_by_pixel() -> Result<()> {
        use smithay::{
            backend::{
                allocator::{
                    Allocator, Modifier,
                    dmabuf::AsDmabuf,
                    gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
                },
                renderer::{Color32F, Frame, Renderer},
            },
            reexports::rustix::fs::minor,
            utils::{Rectangle, Transform},
        };
        let mut renderer = VulkanRenderer::new(Device::new()?)?;
        let node = minor(renderer.dev.node.expect("a render node"));
        let node = std::fs::File::options()
            .read(true)
            .write(true)
            .open(format!("/dev/dri/renderD{node}"))?;
        let gbm = GbmDevice::new(node)?;
        let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
        let (w, h) = (1440, 3120);
        for code in [Fourcc::Xrgb8888, Fourcc::Abgr8888, Fourcc::Xrgb2101010] {
            // The display never gets ten bits compressed (kms::candidates).
            let compressed = code != Fourcc::Xrgb2101010;
            let formats = renderer
                .dev
                .rendered
                .iter()
                .filter(|f| f.code == code && (compressed || f.modifier == Modifier::Linear));
            let modifiers: Vec<_> = formats.map(|f| f.modifier).collect();
            let buffer = allocator.create_buffer(w, h, code, &modifiers)?;
            let mut screen = buffer.export()?;
            let size = (w as i32, h as i32).into();
            let part = Rectangle::new((100, 200).into(), (30, 40).into());
            let mut target = renderer.bind(&mut screen)?;
            let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
            let red = Color32F::new(1., 0., 0., 1.);
            frame.clear(red, &[Rectangle::from_size(size)])?;
            frame.clear(Color32F::new(0., 1., 1., 1.), &[part])?;
            let _ = frame.finish()?;
            drop(target);
            let start = std::time::Instant::now();
            let readback = Readback::start(&mut renderer, &mut screen)?;
            let started = start.elapsed();
            let reader = std::thread::spawn(move || readback.finish());
            let pixels = reader.join().expect("no panic")?;
            println!(
                "{code:?}: sent after {started:?}, read after {:?}",
                start.elapsed()
            );
            assert_eq!(pixels.len(), (w * h * 4) as usize);
            for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let at = (i as i32 % w as i32, i as i32 / w as i32);
                let inside = part.contains(at);
                let expected = if inside {
                    [0, 255, 255, 255]
                } else {
                    [255, 0, 0, 255]
                };
                assert_eq!(*pixel, expected, "{code:?} {at:?}");
            }
        }
        Ok(())
    }
}
