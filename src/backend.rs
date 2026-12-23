use crate::{panel::Rect, server::Offer, state::ShellState};
use anyhow::{Result, anyhow};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        egl::{EGLContext, EGLDisplay, context::GlAttributes, native::EGLSurfacelessDisplay},
        renderer::{
            Bind, ImportDma, Offscreen, Renderer, Texture,
            gles::{GlesRenderer, GlesTarget, GlesTexture},
            sync::SyncPoint,
        },
        winit::{self, WinitGraphicsBackend},
    },
    reexports::{calloop::LoopHandle, winit::window::WindowAttributes},
    utils::{Physical, Size, Transform},
};

pub struct Headless {
    renderer: GlesRenderer,
    texture: GlesTexture,
    next_frame: std::time::Instant,
    painted: bool,
}

impl Headless {
    fn new(size: Size<i32, Physical>) -> Result<Self> {
        // The EGL platform owns the display. No window system or DRM seat is opened.
        let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }?;
        let mut renderer = unsafe { GlesRenderer::new(EGLContext::new(&display)?) }?;
        let texture = renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())?;
        Ok(Self {
            renderer,
            texture,
            next_frame: std::time::Instant::now(),
            painted: false,
        })
    }
}

pub enum Backend {
    Headless(Box<Headless>),
    Nested(Box<WinitGraphicsBackend<GlesRenderer>>),
    #[cfg(feature = "phone")]
    Phone(Box<crate::phone::Phone>),
}
impl Backend {
    pub fn headless(landscape: bool) -> Result<Self> {
        let size = if landscape {
            (3120, 1440)
        } else {
            (1440, 3120)
        };
        Ok(Self::Headless(Box::new(Headless::new(size.into())?)))
    }
    /// The headless texture persists between submissions. Reading that
    /// texture neither paints nor requests a frame from the clients.
    pub fn test_pixels(&mut self) -> Result<(Size<i32, Physical>, Vec<u8>)> {
        use smithay::{backend::renderer::ExportMem, utils::Rectangle};
        let Self::Headless(b) = self else {
            anyhow::bail!("requires --test-mode")
        };
        anyhow::ensure!(b.painted, "output has no submitted image");
        let size = b.texture.size();
        let target = b.renderer.bind(&mut b.texture)?;
        let mapping =
            b.renderer
                .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Abgr8888)?;
        drop(target);
        let pixels = crate::capture::read_pixels(&mut b.renderer, &mapping, size.w)?;
        Ok(((size.w, size.h).into(), pixels))
    }
    pub fn resize_test_output(&mut self, landscape: bool) -> Result<()> {
        let Self::Headless(b) = self else {
            anyhow::bail!("requires --test-mode")
        };
        let size = b.texture.size();
        if (size.w > size.h) != landscape {
            b.painted = false;
            b.texture = b
                .renderer
                .create_buffer(Fourcc::Abgr8888, (size.h, size.w).into())?;
        }
        Ok(())
    }
    /// Draw for another mode of the virtual panel, in the current orientation.
    /// The shell lays out for it as for a resolution switch on the phone.
    pub fn set_test_mode(&mut self, (width, height): (i32, i32)) -> Result<()> {
        let Self::Headless(b) = self else {
            anyhow::bail!("requires --test-mode")
        };
        let old = b.texture.size();
        let size = if old.w > old.h {
            (height, width)
        } else {
            (width, height)
        };
        if (old.w, old.h) != size {
            b.painted = false;
            b.texture = b.renderer.create_buffer(Fourcc::Abgr8888, size.into())?;
        }
        Ok(())
    }
    // A client driven by wl_surface.frame would otherwise spin at GPU speed.
    pub fn frame_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        match self {
            Self::Headless(b) if b.next_frame > now => Some(b.next_frame - now),
            _ => None,
        }
    }

    pub fn nested(
        attributes: WindowAttributes,
        handle: &LoopHandle<'_, ShellState>,
    ) -> Result<Self> {
        let (backend, events) = winit::init_from_attributes_with_gl_attr(
            attributes,
            GlAttributes {
                version: (3, 0),
                profile: None,
                debug: false,
                vsync: true,
            },
        )
        .map_err(|e| anyhow!("initialize nested backend: {e:?}"))?;
        handle
            .insert_source(events, |event, _, input| input.handle(event))
            .map_err(|e| anyhow!("register nested input: {e}"))?;
        Ok(Self::Nested(Box::new(backend)))
    }
    /// The GLES renderer. The phone has none while it composes with Vulkan.
    pub fn renderer(&mut self) -> Option<&mut GlesRenderer> {
        match self {
            Self::Headless(b) => Some(&mut b.renderer),
            Self::Nested(b) => Some(b.renderer()),
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.gles(),
        }
    }
    /// What clients may hand over.
    pub fn offer(&mut self) -> Option<Offer> {
        #[cfg(feature = "phone")]
        if let Self::Phone(b) = self
            && let Some(offer) = b.offer()
        {
            return Some(offer);
        }
        self.renderer().map(|gles| Offer::gles(gles))
    }
    /// Whether a client's buffer can be drawn.
    pub fn import(&mut self, buffer: &Dmabuf) -> Result<()> {
        match self {
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.import(buffer),
            Self::Headless(b) => Ok(b.renderer.import_dmabuf(buffer, None).map(drop)?),
            Self::Nested(b) => Ok(b.renderer().import_dmabuf(buffer, None).map(drop)?),
        }
    }
    /// Frees what the renderer keeps of textures and buffers that are gone.
    pub fn cleanup(&mut self) -> Result<()> {
        match self {
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.cleanup(),
            Self::Headless(b) => Ok(b.renderer.cleanup_texture_cache()?),
            Self::Nested(b) => Ok(b.renderer().cleanup_texture_cache()?),
        }
    }
    pub fn size(&self) -> Size<i32, Physical> {
        match self {
            Self::Headless(b) => {
                let size = b.texture.size();
                (size.w, size.h).into()
            }
            Self::Nested(b) => b.window_size(),
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.mode().size,
        }
    }
    pub fn refresh(&self) -> i32 {
        match self {
            Self::Headless(_) => 120_000,
            Self::Nested(b) => crate::scheduler::effective_refresh(
                b.window()
                    .current_monitor()
                    .and_then(|m| m.refresh_rate_millihertz())
                    .and_then(|hz| i32::try_from(hz).ok())
                    .unwrap_or_default(),
            ),
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.mode().refresh,
        }
    }
    pub fn transform(&self) -> Transform {
        match self {
            Self::Headless(_) | Self::Nested(_) => Transform::Flipped180,
            #[cfg(feature = "phone")]
            Self::Phone(_) => Transform::Normal,
        }
    }
    /// Whether the output runs the resolution these preferences ask for.
    /// Only the panel has modes to choose from.
    pub fn shows(&self, prefs: &crate::shell_ui::ScreenPrefs) -> bool {
        match self {
            Self::Headless(_) | Self::Nested(_) => {
                let _ = prefs;
                true
            }
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.shows(prefs),
        }
    }
    pub fn toggle_power(&mut self) {
        #[cfg(feature = "phone")]
        if let Self::Phone(b) = self {
            b.toggle_power();
        }
    }
    pub fn ready(&self) -> bool {
        match self {
            Self::Headless(b) => std::time::Instant::now() >= b.next_frame,
            Self::Nested(_) => true,
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.ready(),
        }
    }
    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>, usize)> {
        match self {
            Self::Headless(b) => {
                let t = b.renderer.bind(&mut b.texture)?;
                Ok((&mut b.renderer, t, usize::from(b.painted)))
            }
            Self::Nested(b) => {
                // Slint also binds an offscreen EGL target between nested frames.
                // The host window has no defined buffer age until it is current.
                let (r, t) = b.bind()?;
                Ok((r, t, 0))
            }
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.bind(),
        }
    }
    pub fn submit(
        &mut self,
        id: crate::presentation::FrameId,
        damage: &[Rect],
        sync: SyncPoint,
        feedback: impl FnOnce() -> crate::presentation::Batch,
        touch_us: Option<u64>,
    ) -> Result<bool> {
        match self {
            Self::Headless(b) => {
                sync.wait()?;
                b.painted = true;
                b.next_frame =
                    std::time::Instant::now() + std::time::Duration::from_nanos(8_333_333);
                Ok(true)
            }
            Self::Nested(b) => {
                drop((id, sync, feedback, touch_us));
                b.submit(Some(damage))?;
                Ok(true)
            }
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.submit(id, sync, feedback, touch_us),
        }
    }
}
