use anyhow::{Result, anyhow, ensure};
use glow::HasContext;
use slint::{
    ComponentHandle, PhysicalSize,
    platform::{
        Platform, WindowAdapter, WindowEvent,
        femtovg_renderer::{FemtoVGRenderer, OpenGLInterface},
    },
};
use smithay::backend::{
    egl::{EGLContext, get_proc_address},
    renderer::gles::{GlesRenderer, GlesTexture},
};
use std::{
    cell::Cell,
    ffi::{CStr, c_void},
    num::NonZeroU32,
    rc::{Rc, Weak},
};

const WIDTH: i32 = (240. * crate::panel::DEVICE_SCALE) as i32;
pub const HEIGHT: i32 = (96. * crate::panel::DEVICE_SCALE) as i32;

slint::include_modules!();

type GlResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Target {
    context: EGLContext,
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

struct Adapter {
    window: slint::Window,
    renderer: FemtoVGRenderer,
}
impl WindowAdapter for Adapter {
    fn window(&self) -> &slint::Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        PhysicalSize::new(WIDTH as u32, HEIGHT as u32)
    }
    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }
}
struct ShellPlatform(Rc<Adapter>);
impl Platform for ShellPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Rasterize shell chrome into a shared texture subsequently sampled by
/// Smithay. The two GL contexts isolate FemtoVG's state from the compositor.
pub fn render_bar(renderer: &GlesRenderer) -> Result<ShellUi> {
    let parent = renderer.egl_context();
    let context = EGLContext::new_shared(parent.display(), parent)?;
    unsafe {
        context.make_current()?;
    }
    let gl = unsafe { glow::Context::from_loader_function(|s| get_proc_address(s)) };
    // All GL names below belong to this current context. FemtoVG takes the
    // framebuffer; Smithay takes the color texture. GL retains the attached stencil.
    unsafe {
        tracing::info!(gpu = %gl.get_parameter_string(glow::RENDERER), "rendering Slint layer");
        let texture = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            WIDTH,
            HEIGHT,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for parameter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::LINEAR as i32);
        }
        let framebuffer = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let stencil = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(stencil));
        gl.renderbuffer_storage(glow::RENDERBUFFER, glow::STENCIL_INDEX8, WIDTH, HEIGHT);
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::STENCIL_ATTACHMENT,
            glow::RENDERBUFFER,
            Some(stencil),
        );
        ensure!(
            gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE,
            "incomplete Slint framebuffer"
        );
        // FemtoVG rebinds its screen target as needed during rendering.
        let target = Target {
            context,
            framebuffer: Cell::new(Some(framebuffer.0)),
        };
        let femto = FemtoVGRenderer::new(target)?;
        let adapter = Rc::new_cyclic(|weak: &Weak<Adapter>| Adapter {
            window: slint::Window::new(weak.clone()),
            renderer: femto,
        });
        slint::platform::set_platform(Box::new(ShellPlatform(adapter.clone())))?;
        let bar = GestureBar::new()?;
        bar.show()?;
        adapter
            .window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: crate::panel::DEVICE_SCALE as f32,
            });
        adapter.window.dispatch_event(WindowEvent::Resized {
            size: adapter.size().to_logical(crate::panel::DEVICE_SCALE as f32),
        });
        let status = crate::status::Status::read();
        apply_status(&bar, &status);
        adapter.renderer.render()?;
        // One-time publication across shared contexts. No per-frame CPU wait.
        gl.finish();
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_renderbuffer(stencil);
        let texture = GlesTexture::from_raw(
            renderer,
            Some(glow::RGBA8),
            false,
            texture.0.get(),
            (WIDTH, HEIGHT).into(),
        );
        Ok(ShellUi {
            adapter,
            bar,
            texture,
            gl,
            status,
        })
    }
}

pub struct ShellUi {
    adapter: Rc<Adapter>,
    bar: GestureBar,
    pub texture: GlesTexture,
    gl: glow::Context,
    status: crate::status::Status,
}
fn apply_status(bar: &GestureBar, status: &crate::status::Status) {
    bar.set_clock(status.clock.as_str().into());
    bar.set_capacity(status.battery);
    bar.set_charging(status.charging);
    bar.set_wifi(status.wifi);
}
impl ShellUi {
    pub fn refresh(&mut self, renderer: &GlesRenderer) -> Result<bool> {
        let status = crate::status::Status::read();
        if self.status == status {
            return Ok(false);
        }
        // Retire Smithay's reads before writing the shared atlas, then publish
        // the new contents before the compositor binds its context again.
        unsafe {
            renderer.egl_context().make_current()?;
            self.gl.finish();
        }
        apply_status(&self.bar, &status);
        self.adapter.renderer.render()?;
        unsafe {
            self.gl.finish();
        }
        self.status = status;
        Ok(true)
    }
}
