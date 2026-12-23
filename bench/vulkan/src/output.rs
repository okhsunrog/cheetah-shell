//! Scanout buffers for the panel: dumb buffers of the display driver, imported
//! into Vulkan with an explicit layout. DECON reads physical memory, so the
//! memory has to come from its own contiguous pool.
use crate::gpu::{COLOR, Gpu, Image, color_range};
use anyhow::{Context, Result, ensure};
use ash::vk;
use drm::{
    ClientCapability, Device as Basic,
    buffer::{Buffer, DrmFourcc, DrmModifier, PlanarBuffer},
    control::{
        AtomicCommitFlags, Device, Event, FbCmd2Flags, Mode, ResourceHandle, atomic::AtomicModeReq,
        connector, crtc, framebuffer, plane, property,
    },
};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd},
};

/// AFBC with 16x16 blocks, sparse. `ytr` adds the colour transform.
pub fn afbc(ytr: bool) -> u64 {
    // DRM_FORMAT_MOD_ARM_AFBC(BLOCK_SIZE_16x16 | YTR | SPARSE)
    (0x08 << 56) | 1 | if ytr { 1 << 4 } else { 0 } | (1 << 6)
}
pub const LINEAR: u64 = 0;

pub struct Card(File);
impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Basic for Card {}
impl Device for Card {}

struct Planar {
    size: (u32, u32),
    modifier: u64,
    pitch: u32,
    handle: drm::buffer::Handle,
}
impl PlanarBuffer for Planar {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> DrmFourcc {
        DrmFourcc::Xbgr8888
    }
    fn modifier(&self) -> Option<DrmModifier> {
        Some(DrmModifier::from(self.modifier))
    }
    fn pitches(&self) -> [u32; 4] {
        [self.pitch, 0, 0, 0]
    }
    fn handles(&self) -> [Option<drm::buffer::Handle>; 4] {
        [Some(self.handle), None, None, None]
    }
    fn offsets(&self) -> [u32; 4] {
        [0; 4]
    }
}

pub struct Scanout {
    pub image: Image,
    pub fb: framebuffer::Handle,
}

pub struct Screen {
    pub card: Card,
    pub mode: Mode,
    connector: connector::Handle,
    crtc: crtc::Handle,
    plane: plane::Handle,
    props: HashMap<(u32, String), property::Handle>,
}

impl Screen {
    pub fn open(path: &str, hz: u32) -> Result<Self> {
        let card = Card(OpenOptions::new().read(true).write(true).open(path)?);
        card.set_client_capability(ClientCapability::UniversalPlanes, true)?;
        card.set_client_capability(ClientCapability::Atomic, true)?;
        let res = card.resource_handles()?;
        let connector = *res.connectors().first().context("no connector")?;
        let crtc = *res.crtcs().first().context("no CRTC")?;
        let plane = *card.plane_handles()?.first().context("no plane")?;
        let mode = *card
            .get_connector(connector, true)?
            .modes()
            .iter()
            .find(|m| m.vrefresh() == hz && m.size() == (1440, 3120))
            .context("no such mode")?;
        let mut screen = Self {
            card,
            mode,
            connector,
            crtc,
            plane,
            props: HashMap::new(),
        };
        screen.properties(connector)?;
        screen.properties(crtc)?;
        screen.properties(plane)?;
        Ok(screen)
    }

    fn properties<H: ResourceHandle>(&mut self, object: H) -> Result<()> {
        for (id, _) in &self.card.get_properties(object)? {
            let name = self
                .card
                .get_property(*id)?
                .name()
                .to_string_lossy()
                .into_owned();
            self.props.insert(
                (
                    {
                        let raw: drm::control::RawResourceHandle = object.into();
                        raw.get()
                    },
                    name,
                ),
                *id,
            );
        }
        Ok(())
    }

    fn set<H: ResourceHandle>(
        &self,
        req: &mut AtomicModeReq,
        object: H,
        name: &str,
        value: u64,
    ) -> Result<()> {
        let id = self
            .props
            .get(&(
                {
                    let raw: drm::control::RawResourceHandle = object.into();
                    raw.get()
                },
                name.to_owned(),
            ))
            .with_context(|| format!("no property {name}"))?;
        req.add_raw_property(object.into(), *id, value);
        Ok(())
    }

    /// Shows a buffer. With `fence`, once that sync_file signals.
    pub fn show(&self, buffer: &Scanout, fence: Option<OwnedFd>, modeset: bool) -> Result<()> {
        let (w, h) = self.mode.size();
        let mut req = AtomicModeReq::new();
        if modeset {
            let property::Value::Blob(blob) = self
                .card
                .create_property_blob(&drm::control::Mode::from(self.mode))?
            else {
                unreachable!()
            };
            self.set(
                &mut req,
                self.connector,
                "CRTC_ID",
                u32::from(self.crtc).into(),
            )?;
            self.set(&mut req, self.crtc, "MODE_ID", blob)?;
            self.set(&mut req, self.crtc, "ACTIVE", 1)?;
        }
        for (name, value) in [
            ("FB_ID", u32::from(buffer.fb).into()),
            ("CRTC_ID", u32::from(self.crtc).into()),
            ("SRC_X", 0),
            ("SRC_Y", 0),
            ("SRC_W", u64::from(w) << 16),
            ("SRC_H", u64::from(h) << 16),
            ("CRTC_X", 0),
            ("CRTC_Y", 0),
            ("CRTC_W", w.into()),
            ("CRTC_H", h.into()),
        ] {
            self.set(&mut req, self.plane, name, value)?;
        }
        if let Some(fence) = &fence {
            self.set(
                &mut req,
                self.plane,
                "IN_FENCE_FD",
                fence.as_raw_fd() as u64,
            )?;
        }
        let mut flags = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK;
        if modeset {
            flags |= AtomicCommitFlags::ALLOW_MODESET;
        }
        self.card.atomic_commit(flags, req)?;
        Ok(())
    }

    /// Waits for the flip and returns its frame number.
    pub fn flipped(&self) -> Result<u32> {
        loop {
            for event in self.card.receive_events()? {
                if let Event::PageFlip(flip) = event {
                    return Ok(flip.frame);
                }
            }
        }
    }

    pub fn buffer(&self, gpu: &Gpu, modifier: u64) -> Result<Scanout> {
        let (w, h) = self.mode.size();
        let extent = vk::Extent2D {
            width: w.into(),
            height: h.into(),
        };
        let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC;
        let create = |next: &mut dyn FnMut(vk::ImageCreateInfo) -> Result<vk::Image>| {
            next(
                vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(COLOR)
                    .extent(extent.into())
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(usage),
            )
        };
        unsafe {
            // A throwaway image tells the driver's layout for this modifier.
            let probe = create(&mut |info| {
                let mut external = vk::ExternalMemoryImageCreateInfo::default()
                    .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let list = [modifier];
                let mut modifiers = vk::ImageDrmFormatModifierListCreateInfoEXT::default()
                    .drm_format_modifiers(&list);
                Ok(gpu.dev.create_image(
                    &info.push_next(&mut external).push_next(&mut modifiers),
                    None,
                )?)
            })?;
            let need = gpu.dev.get_image_memory_requirements(probe);
            let layout = gpu.dev.get_image_subresource_layout(
                probe,
                vk::ImageSubresource {
                    aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                    ..Default::default()
                },
            );
            gpu.dev.destroy_image(probe, None);
            ensure!(
                layout.offset == 0,
                "the first plane is at {}",
                layout.offset
            );

            // Rows of a linear buffer until the size fits: dumb buffers know
            // nothing of headers and payloads.
            let rows = need.size.div_ceil(u64::from(w) * 4) as u32;
            let dumb = self
                .card
                .create_dumb_buffer((w.into(), rows), DrmFourcc::Xbgr8888, 32)?;
            ensure!(dumb.pitch() == u32::from(w) * 4, "padded rows");
            let fd = self
                .card
                .buffer_to_prime_fd(dumb.handle(), (libc::O_CLOEXEC | libc::O_RDWR) as u32)?;

            let image = create(&mut |info| {
                let mut external = vk::ExternalMemoryImageCreateInfo::default()
                    .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let planes = [vk::SubresourceLayout {
                    offset: 0,
                    row_pitch: layout.row_pitch,
                    ..Default::default()
                }];
                let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                    .drm_format_modifier(modifier)
                    .plane_layouts(&planes);
                Ok(gpu.dev.create_image(
                    &info.push_next(&mut external).push_next(&mut explicit),
                    None,
                )?)
            })?;
            let memory = gpu.import(image, fd.into_raw_fd())?;
            gpu.dev.bind_image_memory(image, memory, 0)?;
            let view = gpu.dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(COLOR)
                    .subresource_range(color_range()),
                None,
            )?;
            let fb = self.card.add_planar_framebuffer(
                &Planar {
                    size: (w.into(), h.into()),
                    modifier,
                    pitch: layout.row_pitch as u32,
                    handle: dumb.handle(),
                },
                FbCmd2Flags::MODIFIERS,
            )?;
            println!(
                "# scanout {modifier:#x}: {} bytes, pitch {}",
                need.size, layout.row_pitch
            );
            Ok(Scanout {
                image: Image {
                    image,
                    view,
                    extent,
                    compression: String::new(),
                    twin: None,
                },
                fb,
            })
        }
    }
}
