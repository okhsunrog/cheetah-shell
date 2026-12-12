use crate::{input::Input, panel::Rect};
use anyhow::{Result, anyhow};
use smithay::{
    backend::{
        egl::context::GlAttributes,
        renderer::{
            gles::{GlesRenderer, GlesTarget},
            sync::SyncPoint,
        },
        winit::{self, WinitGraphicsBackend},
    },
    reexports::{calloop::LoopHandle, winit::window::WindowAttributes},
    utils::{Physical, Size, Transform},
};

pub enum Backend {
    Nested(Box<WinitGraphicsBackend<GlesRenderer>>),
    #[cfg(feature = "phone")]
    Phone(Box<crate::phone::Phone>),
}
impl Backend {
    pub fn nested(attributes: WindowAttributes, handle: &LoopHandle<'_, Input>) -> Result<Self> {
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
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Self::Nested(b) => b.renderer(),
            #[cfg(feature = "phone")]
            Self::Phone(b) => &mut b.renderer,
        }
    }
    pub fn size(&self) -> Size<i32, Physical> {
        match self {
            Self::Nested(b) => b.window_size(),
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.mode.size,
        }
    }
    pub fn refresh(&self) -> i32 {
        match self {
            Self::Nested(b) => b
                .window()
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz())
                .unwrap_or(60_000) as i32,
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.mode.refresh,
        }
    }
    pub fn transform(&self) -> Transform {
        match self {
            Self::Nested(_) => Transform::Flipped180,
            #[cfg(feature = "phone")]
            Self::Phone(_) => Transform::Normal,
        }
    }
    pub fn toggle_power(&mut self) -> Result<()> {
        #[cfg(feature = "phone")]
        if let Self::Phone(b) = self {
            b.toggle_power()?;
        }
        Ok(())
    }
    pub fn ready(&self) -> bool {
        match self {
            Self::Nested(_) => true,
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.ready(),
        }
    }
    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>, usize)> {
        match self {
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
        damage: &[Rect],
        sync: SyncPoint,
        feedback: smithay::desktop::utils::OutputPresentationFeedback,
        touch_us: Option<u64>,
        lock: Option<smithay::wayland::session_lock::SessionLocker>,
    ) -> Result<()> {
        match self {
            Self::Nested(b) => {
                drop((sync, feedback, touch_us, lock));
                Ok(b.submit(Some(damage))?)
            }
            #[cfg(feature = "phone")]
            Self::Phone(b) => b.submit(damage, sync, feedback, touch_us, lock),
        }
    }
}
