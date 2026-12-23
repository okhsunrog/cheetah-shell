//! One Vulkan device on the GPU that composes the screen, and what every other
//! part of the renderer asks of it.
use super::pipeline::Pipelines;
use anyhow::{Context, Result, ensure};
use ash::{ext, khr, vk};
use smithay::{
    backend::allocator::{Format, Fourcc, Modifier, format::FormatSet},
    reexports::rustix,
};
use std::{
    ffi::CStr,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
    sync::Arc,
};

pub struct Device {
    pub handle: ash::Device,
    pub push: khr::push_descriptor::Device,
    memory_fd: khr::external_memory_fd::Device,
    semaphore_fd: khr::external_semaphore_fd::Device,
    pub queue: vk::Queue,
    pub family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    /// Nanoseconds in a timestamp tick.
    pub period: f64,
    pub name: String,
    pub sampled: FormatSet,
    pub rendered: FormatSet,
    /// Number of the GPU's render node.
    pub node: Option<u64>,
    pub pipelines: Pipelines,
    pub physical: vk::PhysicalDevice,
    pub extensions: Vec<&'static CStr>,
    pub instance_extensions: Vec<&'static CStr>,
    pub(super) instance: ash::Instance,
    pub(super) entry: ash::Entry,
}

/// Formats of client buffers. DRM names the bytes from the last to the first.
pub fn format(code: Fourcc) -> Option<vk::Format> {
    Some(match code {
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => vk::Format::B8G8R8A8_UNORM,
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => vk::Format::R8G8B8A8_UNORM,
        Fourcc::Argb2101010 | Fourcc::Xrgb2101010 => vk::Format::A2R10G10B10_UNORM_PACK32,
        Fourcc::Abgr2101010 | Fourcc::Xbgr2101010 => vk::Format::A2B10G10R10_UNORM_PACK32,
        Fourcc::Abgr16161616f | Fourcc::Xbgr16161616f => vk::Format::R16G16B16A16_SFLOAT,
        Fourcc::Rgb565 => vk::Format::R5G6B5_UNORM_PACK16,
        _ => return None,
    })
}

/// Brightness and colour planes of video buffers. The GPU could sample them as
/// one picture, but only through a sampler that is baked into the pipeline.
pub fn planes(code: Fourcc) -> Option<[vk::Format; 2]> {
    Some(match code {
        Fourcc::Nv12 => [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM],
        // Ten bits at the top of sixteen.
        Fourcc::P010 => [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM],
        _ => return None,
    })
}

const CODES: [Fourcc; 11] = [
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb2101010,
    Fourcc::Xrgb2101010,
    Fourcc::Abgr2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Abgr16161616f,
    Fourcc::Xbgr16161616f,
    Fourcc::Rgb565,
];

impl Device {
    pub fn new() -> Result<Arc<Self>> {
        const EXTENSIONS: [&CStr; 7] = [
            khr::push_descriptor::NAME,
            khr::external_memory_fd::NAME,
            khr::external_semaphore_fd::NAME,
            ext::external_memory_dma_buf::NAME,
            ext::image_drm_format_modifier::NAME,
            ext::queue_family_foreign::NAME,
            ext::shader_tile_image::NAME,
        ];
        // SAFETY: the loader stays mapped for the life of `entry`, which the
        // device keeps. Every create info lives through its call.
        unsafe {
            let entry = ash::Entry::load().context("no Vulkan loader")?;
            let app = vk::ApplicationInfo::default()
                .application_name(c"cheetah-shell")
                .api_version(vk::API_VERSION_1_3);
            let instance_extensions = super::skia::instance_extensions(&entry)?;
            let names: Vec<_> = instance_extensions.iter().map(|n| n.as_ptr()).collect();
            let instance = entry.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_extension_names(&names),
                None,
            )?;
            let physical = instance
                .enumerate_physical_devices()?
                .into_iter()
                .find(|p| {
                    let props = instance.get_physical_device_properties(*p);
                    props.device_type != vk::PhysicalDeviceType::CPU
                        && props.api_version >= vk::API_VERSION_1_3
                })
                .context("no Vulkan 1.3 GPU")?;
            let props = instance.get_physical_device_properties(physical);
            let name = CStr::from_ptr(props.device_name.as_ptr())
                .to_string_lossy()
                .into_owned();
            let known = instance.enumerate_device_extension_properties(physical)?;
            for wanted in EXTENSIONS {
                ensure!(
                    known
                        .iter()
                        .any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == wanted),
                    "{name} lacks {}",
                    wanted.to_string_lossy()
                );
            }
            let family = instance
                .get_physical_device_queue_family_properties(physical)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .context("no graphics queue")? as u32;
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[1.])];
            let mut dynamic =
                vk::PhysicalDeviceDynamicRenderingFeatures::default().dynamic_rendering(true);
            let mut sync =
                vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
            let mut tile = vk::PhysicalDeviceShaderTileImageFeaturesEXT::default()
                .shader_tile_image_color_read_access(true);
            let mut extensions = EXTENSIONS.to_vec();
            let mut features = super::skia::requirements(
                &entry,
                &instance,
                &instance_extensions,
                physical,
                &mut extensions,
            )?;
            let names: Vec<_> = extensions.iter().map(|n| n.as_ptr()).collect();
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names);
            let info = features.add_to_device_create(info);
            let info = info
                .push_next(&mut dynamic)
                .push_next(&mut sync)
                .push_next(&mut tile);
            let handle = instance.create_device(physical, &info, None)?;
            let (sampled, rendered) = formats(&instance, physical);
            Ok(Arc::new(Self {
                push: khr::push_descriptor::Device::new(&instance, &handle),
                memory_fd: khr::external_memory_fd::Device::new(&instance, &handle),
                semaphore_fd: khr::external_semaphore_fd::Device::new(&instance, &handle),
                queue: handle.get_device_queue(family, 0),
                family,
                memory: instance.get_physical_device_memory_properties(physical),
                period: f64::from(props.limits.timestamp_period),
                name,
                sampled,
                rendered,
                node: node(&instance, physical),
                pipelines: Pipelines::new(&handle)?,
                handle,
                physical,
                extensions,
                instance_extensions,
                instance,
                entry,
            }))
        }
    }

    pub fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Result<u32> {
        (0..self.memory.memory_type_count)
            .find(|i| {
                bits & (1 << i) != 0
                    && self.memory.memory_types[*i as usize]
                        .property_flags
                        .contains(flags)
            })
            .context("no memory type fits")
    }

    /// Memory types an imported DMA-BUF can use.
    pub fn dmabuf_types(&self, fd: BorrowedFd<'_>) -> Result<u32> {
        let mut props = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: the descriptor is a DMA-BUF and stays with the caller.
        unsafe {
            self.memory_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                fd.as_raw_fd(),
                &mut props,
            )?;
        }
        Ok(props.memory_type_bits)
    }

    /// A semaphore whose signal leaves as a sync_file.
    pub fn signal_semaphore(&self) -> Result<vk::Semaphore> {
        let mut export = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: plain creation; the owner destroys it.
        Ok(unsafe {
            self.handle.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                None,
            )?
        })
    }

    pub fn export_semaphore(&self, semaphore: vk::Semaphore) -> Result<OwnedFd> {
        let info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: the semaphore has a signal pending; exporting takes it.
        Ok(unsafe { OwnedFd::from_raw_fd(self.semaphore_fd.get_semaphore_fd(&info)?) })
    }

    /// Makes the next wait on `semaphore` wait for the sync_file.
    pub fn import_semaphore(&self, semaphore: vk::Semaphore, fd: OwnedFd) -> Result<()> {
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(semaphore)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .fd(fd.as_raw_fd());
        // SAFETY: on success Vulkan owns the descriptor.
        unsafe { self.semaphore_fd.import_semaphore_fd(&info)? };
        let _ = fd.into_raw_fd();
        Ok(())
    }
}

/// Clients allocate their buffers on this device.
fn node(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<u64> {
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    // SAFETY: a driver without the extension leaves the zeros in place.
    unsafe { instance.get_physical_device_properties2(physical, &mut props) };
    (drm.has_render != 0)
        .then(|| rustix::fs::makedev(drm.render_major as u32, drm.render_minor as u32))
}

const SAMPLED: vk::FormatFeatureFlags = vk::FormatFeatureFlags::from_raw(
    vk::FormatFeatureFlags::SAMPLED_IMAGE.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR.as_raw(),
);

/// What the GPU samples and what it renders to.
fn formats(instance: &ash::Instance, physical: vk::PhysicalDevice) -> (FormatSet, FormatSet) {
    let (mut sampled, mut rendered) = (Vec::new(), Vec::new());
    let modifiers = |format| {
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: two calls, the first for the length of the array.
        unsafe { instance.get_physical_device_format_properties2(physical, format, &mut props) };
        let mut all = vec![
            vk::DrmFormatModifierPropertiesEXT::default();
            list.drm_format_modifier_count as usize
        ];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut all);
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the array has the length the driver asked for.
        unsafe { instance.get_physical_device_format_properties2(physical, format, &mut props) };
        all.retain(|one| one.drm_format_modifier_plane_count == 1);
        all
    };
    for code in CODES {
        for one in modifiers(format(code).expect("listed")) {
            let entry = Format {
                code,
                modifier: Modifier::from(one.drm_format_modifier),
            };
            let features = one.drm_format_modifier_tiling_features;
            if features.contains(SAMPLED) {
                sampled.push(entry);
            }
            if features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND) {
                rendered.push(entry);
            }
        }
    }
    // A compressed video is one block of data for both planes.
    let modifier = Modifier::Linear;
    for code in [Fourcc::Nv12, Fourcc::P010] {
        let readable = |format| {
            modifiers(format).iter().any(|one| {
                one.drm_format_modifier == u64::from(modifier)
                    && one.drm_format_modifier_tiling_features.contains(SAMPLED)
            })
        };
        if planes(code).expect("listed").into_iter().all(readable) {
            sampled.push(Format { code, modifier });
        }
    }
    (
        sampled.into_iter().collect(),
        rendered.into_iter().collect(),
    )
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: images, frames and pipelines hold or are held by this device,
        // so nothing else uses it any more.
        unsafe {
            let _ = self.handle.device_wait_idle();
            self.pipelines.destroy(&self.handle);
            self.handle.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}
