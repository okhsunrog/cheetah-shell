//! Who paints the Slint window into textures: FemtoVG on GLES, or Skia on the
//! Vulkan device that composes the screen.
use super::Exporter;
use crate::panel::Rect;
use anyhow::{Result, anyhow, ensure};
use glow::HasContext;
use i_slint_renderer_femtovg::FemtoVGRendererExt;
use slint::{
    PhysicalSize,
    platform::femtovg_renderer::{FemtoVGRenderer, OpenGLInterface},
};
use smithay::backend::{
    allocator::dmabuf::Dmabuf,
    egl::{EGLContext, get_proc_address},
    renderer::{
        ImportDma, Texture,
        gles::{GlesRenderer, GlesTexture},
    },
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_void},
    num::NonZeroU32,
    rc::Rc,
};

type GlResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Target {
    context: Rc<EGLContext>,
    framebuffer: Cell<Option<NonZeroU32>>,
}

// The adapter lives on the compositor thread. EGL owns the procedure addresses.
unsafe impl OpenGLInterface for Target {
    fn ensure_current(&self) -> GlResult {
        unsafe {
            self.context.make_current()?;
        }
        Ok(())
    }
    fn swap_buffers(&self) -> GlResult {
        Ok(())
    }
    fn resize(&self, _: NonZeroU32, _: NonZeroU32) -> GlResult {
        Ok(())
    }
    fn get_proc_address(&self, name: &CStr) -> *const c_void {
        name.to_str()
            .map_or(std::ptr::null(), |s| unsafe { get_proc_address(s) })
    }
    fn take_framebuffer(&self) -> Option<NonZeroU32> {
        self.framebuffer.take()
    }
}

/// A painted part of the window.
pub(super) enum Picture {
    /// Bottom row first. The memory is there when Vulkan draws it.
    Gles(GlesTexture, Option<Dmabuf>),
    /// Top row first.
    #[cfg(feature = "skia")]
    Skia(crate::vulkan::Canvas),
}

impl Picture {
    pub fn size(&self) -> (i32, i32) {
        let size = match self {
            Self::Gles(texture, _) => texture.size(),
            #[cfg(feature = "skia")]
            Self::Skia(canvas) => canvas.texture.size(),
        };
        (size.w, size.h)
    }
}

pub enum Painter {
    Gles(Box<Gles>),
    #[cfg(feature = "skia")]
    Skia(Box<crate::vulkan::Skia>),
}

/// FemtoVG in a context of its own, which isolates its state from Smithay's.
pub struct Gles {
    renderer: FemtoVGRenderer,
    context: Rc<EGLContext>,
    gl: glow::Context,
    framebuffer: glow::NativeFramebuffer,
    stencil: glow::NativeRenderbuffer,
    stencil_size: Cell<(i32, i32)>,
    pub fences: bool,
    /// Memory for textures that a second graphics API samples.
    exporter: RefCell<Option<Exporter>>,
}

impl Painter {
    /// `stencil` is the size that every picture fits in.
    pub fn gles(renderer: &GlesRenderer, stencil: (i32, i32)) -> Result<Self> {
        let parent = renderer.egl_context();
        let context = Rc::new(EGLContext::new_shared(parent.display(), parent)?);
        // All GL names below belong to this context. FemtoVG takes the
        // framebuffer; Smithay takes the color texture. GL retains the attached stencil.
        unsafe {
            context.make_current()?;
            let gl = glow::Context::from_loader_function(|s| get_proc_address(s));
            tracing::info!(gpu = %gl.get_parameter_string(glow::RENDERER), "rendering Slint layer");
            let framebuffer = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            let buffer = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
            gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::STENCIL_INDEX8,
                stencil.0,
                stencil.1,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(buffer),
            );
            let v = gl.version();
            let fences = if v.is_embedded {
                v.major >= 3
            } else {
                (v.major, v.minor) >= (3, 2)
            };
            // FemtoVG rebinds its screen target as needed during rendering.
            let target = Target {
                context: context.clone(),
                framebuffer: Cell::new(Some(framebuffer.0)),
            };
            Ok(Self::Gles(Box::new(Gles {
                renderer: FemtoVGRenderer::new(target)?,
                context,
                framebuffer,
                stencil: buffer,
                stencil_size: Cell::new(stencil),
                fences: fences && std::env::var_os("CHEETAH_SYNC_FINISH").is_none(),
                exporter: RefCell::new(None),
                gl,
            })))
        }
    }

    pub fn share_textures(&self, exporter: Exporter) {
        if let Self::Gles(gles) = self {
            gles.exporter.replace(Some(exporter));
        }
    }

    pub fn renderer(&self) -> &dyn slint::platform::Renderer {
        match self {
            Self::Gles(gles) => &gles.renderer,
            #[cfg(feature = "skia")]
            Self::Skia(skia) => skia.renderer(),
        }
    }

    pub(super) fn begin(&self, parent: &GlesRenderer, stencil: (i32, i32)) -> Result<()> {
        match self {
            Self::Gles(gles) => gles.begin(parent, stencil),
            #[cfg(feature = "skia")]
            Self::Skia(_) => Ok(()),
        }
    }

    pub(super) fn picture(
        &self,
        parent: &mut GlesRenderer,
        width: i32,
        height: i32,
    ) -> Result<Picture> {
        match self {
            Self::Gles(gles) => match &mut *gles.exporter.borrow_mut() {
                Some(exporter) => {
                    let dmabuf = exporter.allocate(width, height)?;
                    let texture = parent.import_dmabuf(&dmabuf, None)?;
                    Ok(Picture::Gles(texture, Some(dmabuf)))
                }
                None => Ok(Picture::Gles(gles.allocate(parent, width, height)?, None)),
            },
            #[cfg(feature = "skia")]
            Self::Skia(skia) => Ok(Picture::Skia(skia.canvas(width, height)?)),
        }
    }

    /// `at` is the part of the window.
    pub(super) fn paint(&self, picture: &Picture, at: Rect) -> Result<()> {
        match (self, picture) {
            (Self::Gles(gles), Picture::Gles(texture, _)) => {
                gles.paint(texture, at.loc.x, at.loc.y)
            }
            #[cfg(feature = "skia")]
            (Self::Skia(skia), Picture::Skia(canvas)) => skia.paint(canvas, at.loc.x, at.loc.y),
            #[cfg(feature = "skia")]
            _ => anyhow::bail!("the picture belongs to another painter"),
        }
    }

    /// Waits for the GPU, for `Tiles::measure`.
    pub(super) fn settle(&self) {
        match self {
            // SAFETY: called between `begin` and `end`, in FemtoVG's context.
            Self::Gles(gles) => unsafe { gles.gl.finish() },
            #[cfg(feature = "skia")]
            Self::Skia(skia) => skia.settle(),
        }
    }

    pub(super) fn end(&self, parent: &GlesRenderer) -> Result<()> {
        match self {
            Self::Gles(gles) => gles.end(parent),
            #[cfg(feature = "skia")]
            Self::Skia(skia) => {
                skia.finish();
                Ok(())
            }
        }
    }
}

impl Gles {
    fn begin(&self, parent: &GlesRenderer, stencil: (i32, i32)) -> Result<()> {
        unsafe {
            parent.egl_context().make_current()?;
        }
        self.handoff(&self.context)?;
        if self.stencil_size.replace(stencil) != stencil {
            unsafe {
                self.gl
                    .bind_renderbuffer(glow::RENDERBUFFER, Some(self.stencil));
                self.gl.renderbuffer_storage(
                    glow::RENDERBUFFER,
                    glow::STENCIL_INDEX8,
                    stencil.0,
                    stencil.1,
                );
            }
        }
        Ok(())
    }

    fn end(&self, parent: &GlesRenderer) -> Result<()> {
        // Release the last attachment so closing Settings never pins its storage.
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
        }
        self.handoff(parent.egl_context())
    }

    // Always flush in the producing context. The receiving context waits
    // on the GPU and rebinds the shared texture before accessing it.
    fn handoff(&self, to: &EGLContext) -> Result<()> {
        unsafe {
            let fence = if self.fences {
                let fence = self
                    .gl
                    .fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)
                    .map_err(|e| anyhow!(e))?;
                self.gl.flush();
                Some(fence)
            } else {
                self.gl.finish();
                None
            };
            to.make_current()?;
            if let Some(fence) = fence {
                self.gl.wait_sync(fence, 0, glow::TIMEOUT_IGNORED);
                self.gl.delete_sync(fence);
            }
        }
        Ok(())
    }

    fn allocate(&self, renderer: &GlesRenderer, width: i32, height: i32) -> Result<GlesTexture> {
        let gl = &self.gl;
        unsafe {
            let t = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width,
                height,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            for key in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, key, glow::LINEAR as i32);
            }
            Ok(GlesTexture::from_raw(
                renderer,
                Some(glow::RGBA8),
                false,
                t.0.get(),
                (width, height).into(),
            ))
        }
    }

    fn paint(&self, texture: &GlesTexture, left: i32, top: i32) -> Result<()> {
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(glow::NativeTexture(
                    NonZeroU32::new(texture.tex_id()).unwrap(),
                )),
                0,
            );
            ensure!(
                self.gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE,
                "incomplete Slint target"
            );
        }
        let outcome = self.renderer.render_transformed(
            0.,
            (-left as f32, -top as f32),
            PhysicalSize::new(texture.width(), texture.height()),
        )?;
        ensure!(
            matches!(outcome, i_slint_core::renderer::DrawOutcome::Success),
            "Slint skipped GL target"
        );
        Ok(())
    }
}
