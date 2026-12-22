//! Textures and targets: images of our own and imported DMA-BUFs.
use super::device::{Device, format};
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
    utils::{Buffer, Size},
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
    pub y_inverted: bool,
}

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

    fn finish(
        dev: &Arc<Device>,
        image: vk::Image,
        memory: vk::DeviceMemory,
        code: Fourcc,
        size: Size<i32, Buffer>,
        target: bool,
        dmabuf: Option<&Dmabuf>,
    ) -> Result<Self> {
        let format = format(code).context("unknown format")?;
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
        })))
    }

    /// Memory of the GPU's own, in the layout it likes best.
    pub fn new(
        dev: &Arc<Device>,
        code: Fourcc,
        size: Size<i32, Buffer>,
        target: bool,
    ) -> Result<Self> {
        ensure!(size.w > 0 && size.h > 0, "empty texture");
        let mut usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        if target {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
        }
        // SAFETY: valid create infos; `finish` takes over both objects.
        unsafe {
            let image = dev.handle.create_image(
                &Self::info(size, format(code).context("unknown format")?).usage(usage),
                None,
            )?;
            let need = dev.handle.get_image_memory_requirements(image);
            let kind =
                dev.memory_type(need.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            let memory = dev.handle.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(kind),
                None,
            )?;
            dev.handle.bind_image_memory(image, memory, 0)?;
            Self::finish(dev, image, memory, code, size, target, None)
        }
    }

    /// The pixels of a DMA-BUF, without a copy.
    pub fn import(dev: &Arc<Device>, dmabuf: &Dmabuf, target: bool) -> Result<Self> {
        let code = dmabuf.format().code;
        let format = format(code).with_context(|| format!("format {code:?}"))?;
        ensure!(dmabuf.num_planes() == 1, "{} planes", dmabuf.num_planes());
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
        let planes = [vk::SubresourceLayout {
            offset: dmabuf.offsets().next().unwrap_or(0).into(),
            row_pitch: dmabuf.strides().next().unwrap_or(0).into(),
            ..Default::default()
        }];
        let fd = dmabuf.handles().next().context("no plane")?;
        // SAFETY: valid create infos. Vulkan owns the duplicate of the
        // descriptor once the allocation succeeds.
        unsafe {
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut layout = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(dmabuf.format().modifier.into())
                .plane_layouts(&planes);
            let image = dev.handle.create_image(
                &Self::info(dmabuf.size(), format)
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
            let texture = Self::finish(
                dev,
                image,
                memory,
                code,
                dmabuf.size(),
                target,
                Some(dmabuf),
            )?;
            // Somebody else has written it, or will before it is shown.
            *texture.0.layout.lock().unwrap() = vk::ImageLayout::GENERAL;
            Ok(texture)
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

/// Host memory for uploads, reused once its frame is done.
pub(super) struct Staging {
    dev: Arc<Device>,
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pub data: *mut u8,
    pub size: usize,
}

impl Staging {
    pub fn new(dev: &Arc<Device>, size: usize) -> Result<Self> {
        // SAFETY: valid create infos; the mapping lasts as long as the memory.
        unsafe {
            let buffer = dev.handle.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )?;
            let need = dev.handle.get_buffer_memory_requirements(buffer);
            let kind = dev.memory_type(
                need.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;
            let memory = dev.handle.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(kind),
                None,
            )?;
            dev.handle.bind_buffer_memory(buffer, memory, 0)?;
            let data =
                dev.handle
                    .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;
            Ok(Self {
                dev: dev.clone(),
                buffer,
                memory,
                data: data.cast(),
                size,
            })
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // SAFETY: only dropped after the frame that read it is done.
        unsafe {
            self.dev.handle.destroy_buffer(self.buffer, None);
            self.dev.handle.free_memory(self.memory, None);
        }
    }
}
