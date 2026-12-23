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

pub(super) struct Buffers {
    dmabuf: DmabufState,
    feedback: Option<(DmabufFeedback, DmabufFeedback)>,
    imports: Vec<(Dmabuf, ImportNotifier)>,
}
impl Buffers {
    pub fn new(
        dh: &DisplayHandle,
        renderer: Option<&GlesRenderer>,
        scanout: Option<(u64, FormatSet)>,
        composed: Option<FormatSet>,
    ) -> anyhow::Result<Self> {
        let mut dmabuf = DmabufState::new();
        let mut surface_feedback = None;
        if let Some(renderer) = renderer {
            let mut formats = renderer.dmabuf_formats();
            if let Some(composed) = composed {
                // A client may create a buffer without asking whether it works.
                formats = formats.intersection(&composed).copied().collect();
            }
            if formats.iter().next().is_some() {
                let device = EGLDevice::device_for_display(renderer.egl_context().display())
                    .and_then(|gpu| gpu.render_device_path().or_else(|_| gpu.drm_device_path()))
                    .ok()
                    .and_then(|path| std::fs::metadata(path).ok());
                if let Some(device) = device {
                    let feedback =
                        DmabufFeedbackBuilder::new(device.rdev(), formats.clone()).build()?;
                    if let Some((kms, plane)) = scanout {
                        use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
                        let compatible = formats.intersection(&plane).copied().filter(|f| {
                            f.modifier != smithay::backend::allocator::Modifier::Invalid
                        });
                        let direct = DmabufFeedbackBuilder::new(device.rdev(), formats.clone())
                            .add_preference_tranche(kms, Some(TrancheFlags::Scanout), compatible)
                            .build()?;
                        surface_feedback = Some((feedback.clone(), direct));
                    }
                    dmabuf.create_global_with_default_feedback::<Server>(dh, &feedback);
                } else {
                    dmabuf.create_global::<Server>(dh, formats);
                }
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
    /// `accepts` is the word of a second renderer, if that draws the clients.
    pub fn import_buffers(
        &mut self,
        renderer: &mut GlesRenderer,
        mut accepts: impl FnMut(&Dmabuf) -> bool,
    ) {
        for (buffer, notifier) in self.buffers.imports.drain(..) {
            match renderer.import_dmabuf(&buffer, None) {
                Ok(_) if accepts(&buffer) => {
                    let _ = notifier.successful::<Self>();
                }
                Ok(_) => {
                    tracing::warn!(format = ?buffer.format(), "no Vulkan import of a client DMA-BUF");
                    notifier.failed();
                }
                Err(error) => {
                    tracing::warn!(%error, "reject client DMA-BUF");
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
