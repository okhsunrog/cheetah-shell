//! DMA-BUF advertisement, per-surface feedback and renderer imports.
use super::Server;
use smithay::{
    backend::{
        allocator::{Buffer as _, dmabuf::Dmabuf, format::FormatSet},
        egl::EGLDevice,
        renderer::{ImportDma, gles::GlesRenderer},
    },
    reexports::wayland_server::{
        DisplayHandle,
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::with_states,
        dmabuf::{
            DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
            ImportNotifier,
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::os::unix::fs::MetadataExt;

/// The client buffers that the renderer takes, and the GPU they should be on.
pub struct Offer {
    pub device: Option<u64>,
    pub formats: FormatSet,
}

impl Offer {
    pub fn gles(renderer: &GlesRenderer) -> Self {
        let device = EGLDevice::device_for_display(renderer.egl_context().display())
            .and_then(|gpu| gpu.render_device_path().or_else(|_| gpu.drm_device_path()))
            .ok()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|device| device.rdev());
        Self {
            device,
            formats: renderer.dmabuf_formats(),
        }
    }
}

pub(super) struct Buffers {
    dmabuf: DmabufState,
    feedback: Option<(DmabufFeedback, DmabufFeedback)>,
    imports: Vec<(Dmabuf, ImportNotifier)>,
}
impl Buffers {
    pub fn new(
        dh: &DisplayHandle,
        offer: Option<Offer>,
        scanout: Option<(u64, FormatSet)>,
    ) -> anyhow::Result<Self> {
        let mut dmabuf = DmabufState::new();
        let mut surface_feedback = None;
        if let Some(Offer { device, formats }) = offer
            && formats.iter().next().is_some()
        {
            if let Some(device) = device {
                let feedback = DmabufFeedbackBuilder::new(device, formats.clone()).build()?;
                if let Some((kms, plane)) = scanout {
                    use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
                    let compatible = formats
                        .intersection(&plane)
                        .copied()
                        .filter(|f| f.modifier != smithay::backend::allocator::Modifier::Invalid);
                    let direct = DmabufFeedbackBuilder::new(device, formats.clone())
                        .add_preference_tranche(kms, Some(TrancheFlags::Scanout), compatible)
                        .build()?;
                    surface_feedback = Some((feedback.clone(), direct));
                }
                dmabuf.create_global_with_default_feedback::<Server>(dh, &feedback);
            } else {
                dmabuf.create_global::<Server>(dh, formats);
            }
        }
        Ok(Self {
            dmabuf,
            feedback: surface_feedback,
            imports: Vec::new(),
        })
    }

    pub fn update_feedback(&self, surface: &WlSurface, enabled: bool) {
        if let Some((normal, scanout)) = &self.feedback {
            with_states(surface, |state| {
                if let Some(fb) =
                    smithay::wayland::dmabuf::SurfaceDmabufFeedbackState::from_states(state)
                {
                    fb.set_feedback(if enabled { scanout } else { normal });
                }
            });
        }
    }
}

impl Server {
    /// Answers the clients whose buffers `import` has seen.
    pub fn import_buffers(&mut self, mut import: impl FnMut(&Dmabuf) -> anyhow::Result<()>) {
        for (buffer, notifier) in self.buffers.imports.drain(..) {
            match import(&buffer) {
                Ok(()) => {
                    let _ = notifier.successful::<Self>();
                }
                Err(e) => {
                    let format = buffer.format();
                    tracing::warn!(?format, e = %format_args!("{e:#}"), "reject client DMA-BUF");
                    notifier.failed();
                }
            }
        }
    }
}
impl BufferHandler for Server {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}
impl ShmHandler for Server {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl DmabufHandler for Server {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.buffers.dmabuf
    }
    fn new_surface_feedback(
        &mut self,
        surface: &WlSurface,
        _: &DmabufGlobal,
    ) -> Option<smithay::wayland::dmabuf::DmabufFeedback> {
        self.buffers.feedback.as_ref().map(|(normal, direct)| {
            if self.layout.requested(surface) {
                direct.clone()
            } else {
                normal.clone()
            }
        })
    }
    fn dmabuf_imported(&mut self, _: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        self.buffers.imports.push((buffer, notifier));
    }
}
smithay::delegate_dmabuf!(Server);
smithay::delegate_viewporter!(Server);

smithay::delegate_shm!(Server);
