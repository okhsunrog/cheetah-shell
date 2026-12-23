//! Textures and targets: images of our own and imported DMA-BUFs.
use super::device::{Device, format, planes};
use anyhow::{Context, Result, ensure};
use ash::vk;
use smithay::{
    backend::{
        allocator::{
            Buffer as _, Fourcc,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::has_alpha,
        },
        renderer::Texture as _,
    },
    utils::{Buffer, Rectangle, Size},
};
use std::{
    fmt,
    os::fd::IntoRawFd,
    sync::{Arc, Mutex},
};

/// Cheap to clone. Frames in flight keep what they read alive.
#[derive(Clone)]
pub struct Texture(pub(super) Arc<Inner>);

pub(super) struct Inner {
    dev: Arc<Device>,
    pub image: vk::Image,
    /// For sampling: formats without alpha read as opaque.
    pub view: vk::ImageView,
    /// For rendering, only on images that can be a target.
    pub target: Option<vk::ImageView>,
    memory: vk::DeviceMemory,
    pub code: Fourcc,
    pub format: vk::Format,
    pub size: Size<i32, Buffer>,
    /// The layout after everything recorded so far.
    pub layout: Mutex<vk::ImageLayout>,
    pub dmabuf: Option<WeakDmabuf>,
    /// Where the CPU writes the pixels, for textures that it fills.
    host: Option<Host>,
    /// The second plane of a video, whose first one is `image`.
    pub video: Option<Video>,
    pub y_inverted: bool,
}

/// The colour plane of a video and the way to RGB.
pub(super) struct Video {
    dev: Arc<Device>,
    pub image: vk::Image,
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
    /// Arguments of `shaders/video.frag`.
    pub a: [f32; 4],
    pub b: [f32; 4],
}

impl Drop for Video {
    fn drop(&mut self) {
        // SAFETY: as for `Inner`, which owns this.
        unsafe {
            self.dev.handle.destroy_image_view(self.view, None);
            self.dev.handle.destroy_image(self.image, None);
            self.dev.handle.free_memory(self.memory, None);
        }
    }
}

/// From limited range YCbCr to RGB. Clients do not say which matrix they mean,
/// so guess like the players do: BT.709 from 720p on, BT.601 below.
fn conversion(code: Fourcc, size: Size<i32, Buffer>) -> ([f32; 4], [f32; 4]) {
    let (red, blue) = if size.w >= 1280 || size.h > 576 {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let green: f32 = 1. - red - blue;
    // The largest value of a sample, in steps of the 8-bit scale.
    let steps = if code == Fourcc::P010 {
        65535. / 64. / 4.
    } else {
        255.
    };
    let color = steps / 224.;
    (
        [
            steps / 219.,
            -16. / 219.,
            -128. / steps,
            0.5 / size.w as f32,
        ],
        [
            2. * (1. - red) * color,
            -2. * blue * (1. - blue) / green * color,
            -2. * red * (1. - red) / green * color,
            2. * (1. - blue) * color,
        ],
    )
}

/// Rows of a mapped linear image.
#[derive(Clone, Copy)]
struct Host {
    data: *mut u8,
    pitch: usize,
}
// SAFETY: the mapping lives as long as the image, and only `Texture::write`
// uses it, whose caller makes sure that nothing else touches the pixels.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Texture")
            .field("size", &self.0.size)
            .field("code", &self.0.code)
            .field("imported", &self.0.dmabuf.is_some())
            .finish()
    }
}

impl smithay::backend::renderer::Texture for Texture {
    fn width(&self) -> u32 {
        self.0.size.w as u32
    }
    fn height(&self) -> u32 {
        self.0.size.h as u32
    }
    fn format(&self) -> Option<Fourcc> {
        Some(self.0.code)
    }
}

pub(super) const COLOR: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

impl Texture {
    pub fn opaque(&self) -> bool {
        !has_alpha(self.0.code)
    }

    fn info(size: Size<i32, Buffer>, format: vk::Format) -> vk::ImageCreateInfo<'static> {
        vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: size.w as u32,
                height: size.h as u32,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        dev: &Arc<Device>,
        image: vk::Image,
        memory: vk::DeviceMemory,
        code: Fourcc,
        format: vk::Format,
        size: Size<i32, Buffer>,
        target: bool,
        dmabuf: Option<&Dmabuf>,
        host: Option<Host>,
        video: Option<Video>,
    ) -> Result<Self> {
        let view = |alpha| -> Result<vk::ImageView> {
            // SAFETY: a live image with its memory bound.
            Ok(unsafe {
                dev.handle.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .components(vk::ComponentMapping {
                            a: alpha,
                            ..Default::default()
                        })
                        .subresource_range(COLOR),
                    None,
                )?
            })
        };
        let alpha = if has_alpha(code) {
            vk::ComponentSwizzle::IDENTITY
        } else {
            vk::ComponentSwizzle::ONE
        };
        Ok(Self(Arc::new(Inner {
            view: view(alpha)?,
            target: target
                .then(|| view(vk::ComponentSwizzle::IDENTITY))
                .transpose()?,
            dev: dev.clone(),
            image,
            memory,
            code,
            format,
            size,
            layout: Mutex::new(vk::ImageLayout::UNDEFINED),
            y_inverted: dmabuf.is_some_and(|d| d.y_inverted()),
            dmabuf: dmabuf.map(|d| d.weak()),
            host,
            video,
        })))
    }

    /// A target for the GPU, in the layout it likes best.
    pub fn target(dev: &Arc<Device>, code: Fourcc, size: Size<i32, Buffer>) -> Result<Self> {
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT;
        Self::allocate(dev, code, size, usage, true)
    }

    /// A target for Skia, which leaves it ready for sampling.
    #[cfg(feature = "skia")]
    pub fn canvas(dev: &Arc<Device>, size: Size<i32, Buffer>) -> Result<Self> {
        let usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        let texture = Self::allocate(dev, Fourcc::Abgr8888, size, usage, true)?;
        *texture.0.layout.lock().unwrap() = texture.sampled();
        Ok(texture)
    }

    #[cfg(feature = "skia")]
    pub fn image(&self) -> vk::Image {
        self.0.image
    }

    /// A picture that the CPU fills. It is linear and stays mapped: the driver
    /// would map a tiled image anew for every copy, and pictures that change
    /// all the time gain nothing from tiles.
    pub fn picture(dev: &Arc<Device>, code: Fourcc, size: Size<i32, Buffer>) -> Result<Self> {
        Self::allocate(dev, code, size, vk::ImageUsageFlags::SAMPLED, false)
    }

    fn allocate(
        dev: &Arc<Device>,
        code: Fourcc,
        size: Size<i32, Buffer>,
        usage: vk::ImageUsageFlags,
        target: bool,
    ) -> Result<Self> {
        ensure!(size.w > 0 && size.h > 0, "empty texture");
        let format = format(code).context("unknown format")?;
        let (tiling, start, flags) = if target {
            (
                vk::ImageTiling::OPTIMAL,
                vk::ImageLayout::UNDEFINED,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
        } else {
            (
                vk::ImageTiling::LINEAR,
                vk::ImageLayout::PREINITIALIZED,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
        };
        // SAFETY: valid create infos; `finish` takes over both objects.
        unsafe {
            let image = dev.handle.create_image(
                &Self::info(size, format)
                    .usage(usage)
                    .tiling(tiling)
                    .initial_layout(start),
                None,
            )?;
            let need = dev.handle.get_image_memory_requirements(image);
            let kind = dev.memory_type(need.memory_type_bits, flags)?;
            let memory = dev.handle.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(kind),
                None,
            )?;
            dev.handle.bind_image_memory(image, memory, 0)?;
            let host = if target {
                None
            } else {
                let layout = dev.handle.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        ..Default::default()
                    },
                );
                let map = vk::MemoryMapFlags::empty();
                let data = dev.handle.map_memory(memory, 0, vk::WHOLE_SIZE, map)?;
                Some(Host {
                    data: data.cast::<u8>().add(layout.offset as usize),
                    pitch: layout.row_pitch as usize,
                })
            };
            let texture = Self::finish(
                dev, image, memory, code, format, size, target, None, host, None,
            )?;
            *texture.0.layout.lock().unwrap() = start;
            Ok(texture)
        }
    }

    /// The layout in which shaders read it. The CPU may only write to an image
    /// in the general one.
    pub(super) fn sampled(&self) -> vk::ImageLayout {
        match self.0.host {
            Some(_) => vk::ImageLayout::GENERAL,
            None => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }

    /// Copies parts of a picture, rows `stride` bytes apart, `bytes` a pixel.
    ///
    /// SAFETY: `data` holds the rows of the whole picture, and no submission
    /// that is not finished reads this texture.
    pub(super) unsafe fn write(
        &self,
        data: *const u8,
        stride: usize,
        bytes: usize,
        areas: &[Rectangle<i32, Buffer>],
    ) -> Result<()> {
        let host = self.0.host.context("not a picture")?;
        let bounds = Rectangle::from_size(self.0.size);
        for area in areas.iter().filter_map(|a| a.intersection(bounds)) {
            let left = area.loc.x as usize * bytes;
            let row = area.size.w as usize * bytes;
            for y in area.loc.y as usize..(area.loc.y + area.size.h) as usize {
                // SAFETY: the area lies in both pictures.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data.add(y * stride + left),
                        host.data.add(y * host.pitch + left),
                        row,
                    );
                }
            }
        }
        Ok(())
    }

    /// The pixels of a DMA-BUF, without a copy.
    pub fn import(dev: &Arc<Device>, dmabuf: &Dmabuf, target: bool) -> Result<Self> {
        let code = dmabuf.format().code;
        let video = planes(code);
        let format = video
            .map(|planes| planes[0])
            .or_else(|| format(code))
            .with_context(|| format!("format {code:?}"))?;
        ensure!(
            dmabuf.num_planes() == 1 + usize::from(video.is_some()),
            "{} planes",
            dmabuf.num_planes()
        );
        let known = if target { &dev.rendered } else { &dev.sampled };
        ensure!(
            known.contains(&dmabuf.format()),
            "{:?} is not supported",
            dmabuf.format()
        );
        let mut usage = vk::ImageUsageFlags::SAMPLED;
        if target {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
        }
        let size = dmabuf.size();
        let video = match video {
            Some([_, format]) => {
                let half = Size::from(((size.w + 1) / 2, (size.h + 1) / 2));
                let (image, memory) = Self::plane(dev, dmabuf, 1, format, half, usage)?;
                let (a, b) = conversion(code, size);
                let mut video = Video {
                    dev: dev.clone(),
                    image,
                    view: vk::ImageView::null(),
                    memory,
                    a,
                    b,
                };
                let info = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(COLOR);
                // SAFETY: a live image with its memory bound.
                video.view = unsafe { dev.handle.create_image_view(&info, None)? };
                Some(video)
            }
            None => None,
        };
        let (image, memory) = Self::plane(dev, dmabuf, 0, format, size, usage)?;
        let texture = Self::finish(
            dev,
            image,
            memory,
            code,
            format,
            size,
            target,
            Some(dmabuf),
            None,
            video,
        )?;
        // Somebody else has written it, or will before it is shown.
        *texture.0.layout.lock().unwrap() = vk::ImageLayout::GENERAL;
        Ok(texture)
    }

    /// One plane of a DMA-BUF as an image.
    fn plane(
        dev: &Arc<Device>,
        dmabuf: &Dmabuf,
        index: usize,
        format: vk::Format,
        size: Size<i32, Buffer>,
        usage: vk::ImageUsageFlags,
    ) -> Result<(vk::Image, vk::DeviceMemory)> {
        let planes = [vk::SubresourceLayout {
            offset: dmabuf.offsets().nth(index).unwrap_or(0).into(),
            row_pitch: dmabuf.strides().nth(index).unwrap_or(0).into(),
            ..Default::default()
        }];
        let fd = dmabuf.handles().nth(index).context("no plane")?;
        // SAFETY: valid create infos. Vulkan owns the duplicate of the
        // descriptor once the allocation succeeds.
        unsafe {
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut layout = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(dmabuf.format().modifier.into())
                .plane_layouts(&planes);
            let image = dev.handle.create_image(
                &Self::info(size, format)
                    .usage(usage)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .push_next(&mut external)
                    .push_next(&mut layout),
                None,
            )?;
            let bind = || -> Result<vk::DeviceMemory> {
                let need = dev.handle.get_image_memory_requirements(image);
                let kind = dev.memory_type(
                    need.memory_type_bits & dev.dmabuf_types(fd)?,
                    vk::MemoryPropertyFlags::empty(),
                )?;
                let raw = fd.try_clone_to_owned()?.into_raw_fd();
                let mut import = vk::ImportMemoryFdInfoKHR::default()
                    .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
                    .fd(raw);
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
                let memory = dev.handle.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(need.size)
                        .memory_type_index(kind)
                        .push_next(&mut import)
                        .push_next(&mut dedicated),
                    None,
                )?;
                dev.handle.bind_image_memory(image, memory, 0)?;
                Ok(memory)
            };
            let memory = bind().inspect_err(|_| dev.handle.destroy_image(image, None))?;
            Ok((image, memory))
        }
    }

    pub fn dimensions(&self) -> (f64, f64) {
        let size = self.size();
        (size.w.into(), size.h.into())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // SAFETY: frames hold textures until their fences signal, so the GPU
        // no longer reads this one.
        unsafe {
            self.dev.handle.destroy_image_view(self.view, None);
            if let Some(view) = self.target {
                self.dev.handle.destroy_image_view(view, None);
            }
            self.dev.handle.destroy_image(self.image, None);
            self.dev.handle.free_memory(self.memory, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `shaders/video.frag`.
    fn rgb(code: Fourcc, size: (i32, i32), sample: [f32; 3]) -> [i32; 3] {
        let (a, b) = conversion(code, size.into());
        let y = sample[0] * a[0] + a[1];
        let (cb, cr) = (sample[1] + a[2], sample[2] + a[2]);
        [y + b[0] * cr, y + b[1] * cb + b[2] * cr, y + b[3] * cb].map(|v| (v * 255.).round() as i32)
    }

    #[test]
    fn video_colours_are_the_standards() {
        let near = |a: [i32; 3], b: [i32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1);
        let nv12 = |size, s: [u8; 3]| rgb(Fourcc::Nv12, size, s.map(|v| f32::from(v) / 255.));
        let p010 =
            |size, s: [u16; 3]| rgb(Fourcc::P010, size, s.map(|v| f32::from(v << 6) / 65535.));
        let (sd, hd) = ((640, 480), (1920, 1080));
        for size in [sd, hd] {
            assert_eq!(nv12(size, [16, 128, 128]), [0; 3]);
            assert_eq!(nv12(size, [235, 128, 128]), [255; 3]);
            assert_eq!(p010(size, [64, 512, 512]), [0; 3]);
            assert_eq!(p010(size, [940, 512, 512]), [255; 3]);
        }
        // Pure red and blue: BT.601 below 720p, BT.709 from there on.
        assert!(near(nv12(sd, [81, 90, 240]), [255, 0, 0]));
        assert!(near(nv12(hd, [63, 102, 240]), [255, 0, 0]));
        assert!(near(nv12(hd, [32, 240, 118]), [0, 0, 255]));
        assert!(near(p010(hd, [250, 409, 960]), [255, 0, 0]));
    }
}
