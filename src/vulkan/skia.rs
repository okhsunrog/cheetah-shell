//! Slint's Skia renderer on the compositor's own device. Skia records and submits
//! its Vulkan work itself and takes only the handles from wgpu. Its pictures are
//! images of this device, on the same queue, so composing them needs neither a
//! copy nor a fence.
use super::{device::Device, image::Texture};
use anyhow::{Context, Result, anyhow};
use ash::vk;
use i_slint_renderer_skia::{SkiaWGPU31RenderTarget, SkiaWGPU31Renderer, SkiaWGPU31RendererExt};
use std::{
    cell::{Cell, RefCell},
    ffi::CStr,
    sync::Arc,
};
use wgpu::{TextureUsages, TextureUses, hal, hal::api::Vulkan};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// wgpu's view of our instance. It never destroys it.
fn instance(
    entry: &ash::Entry,
    instance: &ash::Instance,
    extensions: Vec<&'static CStr>,
    dropped: impl FnOnce() + Send + Sync + 'static,
) -> Result<hal::vulkan::Instance> {
    // SAFETY: the instance was made from this entry, for this version and with
    // these extensions. It lives until `dropped` is called.
    Ok(unsafe {
        hal::vulkan::Instance::from_raw(
            entry.clone(),
            instance.clone(),
            vk::API_VERSION_1_3,
            0,
            None,
            extensions,
            wgpu::InstanceFlags::empty(),
            Default::default(),
            false,
            wgpu::VulkanSwapchainKind::Native,
            None,
            Some(Box::new(dropped)),
        )
    }?)
}

pub(super) fn instance_extensions(entry: &ash::Entry) -> Result<Vec<&'static CStr>> {
    let flags = wgpu::InstanceFlags::empty();
    Ok(hal::vulkan::Instance::desired_extensions(
        entry,
        vk::API_VERSION_1_3,
        flags,
    )?)
}

/// Adds what wgpu needs to the extensions of a device, and gives the features
/// for them.
pub(super) fn requirements(
    entry: &ash::Entry,
    raw: &ash::Instance,
    known: &[&'static CStr],
    physical: vk::PhysicalDevice,
    extensions: &mut Vec<&'static CStr>,
) -> Result<hal::vulkan::PhysicalDeviceFeatures> {
    let adapter = instance(entry, raw, known.to_vec(), || {})?
        .expose_adapter(physical)
        .context("wgpu does not support the GPU")?
        .adapter;
    let none = wgpu::Features::empty();
    for name in adapter.required_device_extensions(none) {
        if !extensions.contains(&name) {
            extensions.push(name);
        }
    }
    Ok(adapter.physical_device_features(extensions, none))
}

pub struct Skia {
    renderer: SkiaWGPU31Renderer,
    /// Number of paints so far, of all pictures.
    paints: Cell<u64>,
    /// Painted since the last [`Self::finish`].
    painted: RefCell<Vec<(wgpu::Texture, Texture)>>,
    queue: wgpu::Queue,
    device: wgpu::Device,
    dev: Arc<Device>,
}

/// A picture that Skia paints and the compositor samples. Fields drop in order:
/// Skia's surface wraps the image.
pub struct Canvas {
    target: SkiaWGPU31RenderTarget,
    handle: wgpu::Texture,
    pub texture: Texture,
    /// Which of all paints was the last one of this picture, 0 for none.
    painted: Cell<u64>,
}

impl Skia {
    pub fn new(dev: Arc<Device>) -> Result<Self> {
        let keep = [dev.clone(), dev.clone()];
        let [first, second] = keep;
        let hal = instance(
            &dev.entry,
            &dev.instance,
            dev.instance_extensions.clone(),
            move || drop(first),
        )?;
        let exposed = hal
            .expose_adapter(dev.physical)
            .context("wgpu does not support the GPU")?;
        let limits = exposed.capabilities.limits.clone();
        let hints = wgpu::MemoryHints::MemoryUsage;
        // SAFETY: the device was created with the extensions and features that
        // `requirements` named, and outlives the callback.
        let (instance, adapter, device, queue) = unsafe {
            let open = exposed.adapter.device_from_raw(
                dev.handle.clone(),
                Some(Box::new(move || drop(second))),
                &dev.extensions,
                wgpu::Features::empty(),
                &limits,
                &hints,
                dev.family,
                0,
            )?;
            let instance = wgpu::Instance::from_hal::<Vulkan>(hal);
            let adapter = instance.create_adapter_from_hal(exposed);
            let (device, queue) = adapter.create_device_from_hal(
                open,
                &wgpu::DeviceDescriptor {
                    label: Some("Slint"),
                    required_limits: limits,
                    memory_hints: hints,
                    ..Default::default()
                },
            )?;
            (instance, adapter, device, queue)
        };
        let mut renderer =
            SkiaWGPU31Renderer::new(instance, adapter, device.clone(), queue.clone())
                .map_err(|e| anyhow!("{e}"))?;
        renderer.enable_partial_rendering();
        Ok(Self {
            renderer,
            paints: Cell::new(0),
            painted: RefCell::default(),
            queue,
            device,
            dev,
        })
    }

    pub fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }

    pub fn canvas(&self, width: i32, height: i32) -> Result<Canvas> {
        let texture = Texture::canvas(&self.dev, (width, height).into())?;
        let size = wgpu::Extent3d {
            width: width as u32,
            height: height as u32,
            depth_or_array_layers: 1,
        };
        // SAFETY: the image has this size, format and these usages. `Canvas`
        // keeps it, `finish` does until Skia's work is done, and the frames
        // that sample it do.
        let handle = unsafe {
            let device = self
                .device
                .as_hal::<Vulkan>()
                .context("wgpu does not run on Vulkan")?;
            let image = device.texture_from_raw(
                texture.image(),
                &hal::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: TextureUses::COLOR_TARGET
                        | TextureUses::RESOURCE
                        | TextureUses::COPY_SRC
                        | TextureUses::COPY_DST,
                    memory_flags: hal::MemoryFlags::empty(),
                    view_formats: Vec::new(),
                    texture_binding_view_dimension: None,
                },
                Some(Box::new(|| {})),
                hal::vulkan::TextureMemory::External,
            );
            drop(device);
            self.device.create_texture_from_hal::<Vulkan>(
                image,
                &wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: TextureUsages::RENDER_ATTACHMENT
                        | TextureUsages::TEXTURE_BINDING
                        | TextureUsages::COPY_SRC
                        | TextureUsages::COPY_DST,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                },
                TextureUses::UNINITIALIZED,
                false,
            )
        };
        let target = self
            .renderer
            .render_target(&handle)
            .map_err(|e| anyhow!("{e}"))?;
        Ok(Canvas {
            target,
            handle,
            texture,
            painted: Cell::new(0),
        })
    }

    /// Paints the part of the window whose top left corner is at `left`, `top`.
    /// Slint repaints what has changed in the window since this picture's turn,
    /// as with buffers of a swapchain. All pictures count, because each paint
    /// uses up the changes, also those outside of its own part.
    pub fn paint(&self, canvas: &Canvas, left: i32, top: i32) -> Result<()> {
        let origin = (-left as f32, -top as f32);
        let paint = self.paints.get() + 1;
        self.paints.set(paint);
        let age = match canvas.painted.replace(0) {
            0 => 0,
            last => u8::try_from(paint - last).unwrap_or(0),
        };
        self.renderer
            .render_to_target_transformed(&canvas.target, age, 0., origin)
            .map_err(|e| anyhow!("{e}"))?;
        canvas.painted.set(paint);
        // SAFETY: the first frame, of age 0, has cleared the whole picture.
        unsafe { canvas.handle.mark_externally_initialized() };
        let keep = (canvas.handle.clone(), canvas.texture.clone());
        self.painted.borrow_mut().push(keep);
        Ok(())
    }

    /// Makes the painted pictures ready for sampling.
    pub fn finish(&self) {
        let painted = self.painted.take();
        if painted.is_empty() {
            return;
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.transition_resources(
            std::iter::empty(),
            painted.iter().map(|(texture, _)| wgpu::TextureTransition {
                texture,
                selector: None,
                state: TextureUses::RESOURCE,
            }),
        );
        self.queue.submit([encoder.finish()]);
        // Nobody may have composed a picture yet when it goes.
        self.queue.on_submitted_work_done(move || drop(painted));
    }

    /// Waits for the GPU and frees pictures that are gone.
    pub fn settle(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}
