use crate::{input::Input, panel::Rect};
use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            dmabuf::Dmabuf,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime, GbmBufferedSurface},
        egl::{EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            Bind,
            gles::{GlesRenderer, GlesTarget},
            sync::SyncPoint,
        },
        session::{Event, Session, libseat::LibSeatSession},
    },
    output::Mode,
    reexports::{
        calloop::LoopHandle,
        drm::control::{Device, connector},
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::DeviceFd,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use smithay::{
    desktop::utils::OutputPresentationFeedback,
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    utils::{Clock, Monotonic, Time},
    wayland::presentation::Refresh,
};
use std::time::Duration;

type Scanout =
    GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, (OutputPresentationFeedback, Option<u64>)>;

pub struct Phone {
    pub renderer: GlesRenderer,
    pub mode: Mode,
    scanout: Rc<RefCell<Scanout>>,
    pending: Rc<Cell<bool>>,
    session: LibSeatSession,
    next: Option<Dmabuf>,
}

impl Phone {
    pub fn open(handle: &LoopHandle<'_, Input>) -> Result<Self> {
        let (mut session, notifier) = LibSeatSession::new().context("open libseat session")?;
        let path = std::env::var_os("CHEETAH_DRM_DEVICE")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/dev/dri/card2".into());
        let fd = DrmDeviceFd::new(DeviceFd::from(
            session
                .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK)
                .context("open KMS device through libseat")?,
        ));
        let (mut drm, flips) = DrmDevice::new(fd.clone(), true)?;
        let resources = drm.resource_handles()?;
        let connector = resources
            .connectors()
            .iter()
            .filter_map(|&id| drm.get_connector(id, true).ok())
            .find(|c| {
                c.state() == connector::State::Connected
                    && c.interface() == connector::Interface::DSI
            })
            .context("no connected DSI panel")?;
        let mode = *connector
            .modes()
            .iter()
            .max_by_key(|m| (u32::from(m.size().0) * u32::from(m.size().1), m.vrefresh()))
            .context("panel has no modes")?;
        let surface = connector
            .encoders()
            .iter()
            .filter_map(|&id| drm.get_encoder(id).ok())
            .flat_map(|e| resources.filter_crtcs(e.possible_crtcs()))
            .collect::<Vec<_>>()
            .into_iter()
            .find_map(|crtc| drm.create_surface(crtc, mode, &[connector.handle()]).ok())
            .context("no usable CRTC for panel")?;
        let crtc = surface.crtc();
        let gbm = GbmDevice::new(fd)?;
        let display = unsafe { EGLDisplay::new(gbm.clone()) }?;
        let renderer = unsafe { GlesRenderer::new(EGLContext::new(&display)?) }?;
        let formats = Bind::<Dmabuf>::supported_formats(&renderer)
            .context("no renderable DMA-BUF formats")?;
        let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
        let scanout = Rc::new(RefCell::new(Scanout::new(
            surface,
            allocator,
            &[Fourcc::Argb8888, Fourcc::Abgr8888, Fourcc::Xrgb8888],
            formats,
        )?));
        let pending = Rc::new(Cell::new(false));
        let refresh = Refresh::fixed(Duration::from_secs_f64(
            1000. / f64::from(Mode::from(mode).refresh),
        ));
        let trace_frames = std::env::var_os("CHEETAH_TRACE_FRAMES").is_some();
        let clock = Clock::<Monotonic>::new();
        let frames = scanout.clone();
        let busy = pending.clone();
        handle
            .insert_source(flips, move |event, metadata, _| match event {
                DrmEvent::VBlank(id) if id == crtc => {
                    match frames.borrow_mut().frame_submitted() {
                        Ok(Some((mut feedback, touch_us))) => {
                            let mut flags = Kind::Vsync | Kind::HwCompletion;
                            let timestamp = match metadata.map(|m| m.time) {
                                Some(DrmEventTime::Monotonic(t)) => {
                                    flags |= Kind::HwClock;
                                    Time::<Monotonic>::from(t)
                                }
                                _ => clock.now(),
                            };
                            let sequence = metadata.map_or(0, |m| m.sequence);
                            if trace_frames {
                                let present_us = timestamp.as_micros();
                                tracing::info!(
                                    sequence,
                                    present_us,
                                    touch_us,
                                    latency_us = touch_us.and_then(|t| present_us.checked_sub(t)),
                                    "page flip"
                                );
                            }
                            feedback.presented(timestamp, refresh, u64::from(sequence), flags);
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!(%e, "retire KMS frame"),
                    }
                    busy.set(false);
                }
                DrmEvent::Error(e) => tracing::warn!(%e, "KMS event"),
                _ => {}
            })
            .map_err(|e| anyhow!("register KMS event source: {e}"))?;
        let mut devices =
            Libinput::new_with_udev::<LibinputSessionInterface<_>>(session.clone().into());
        devices
            .udev_assign_seat(&session.seat())
            .map_err(|_| anyhow!("assign libinput seat"))?;
        handle
            .insert_source(
                LibinputInputBackend::new(devices.clone()),
                |event, _, input| input.hardware(event),
            )
            .map_err(|e| anyhow!("register libinput: {e}"))?;
        let buffers = scanout.clone();
        let busy = pending.clone();
        handle
            .insert_source(notifier, move |event, _, input| match event {
                Event::PauseSession => {
                    devices.suspend();
                    drm.pause();
                }
                Event::ActivateSession => {
                    if let Err(e) = drm.activate(false) {
                        tracing::error!(%e,"resume KMS");
                    }
                    if devices.resume().is_err() {
                        tracing::error!("resume libinput");
                    }
                    buffers.borrow_mut().reset_buffers();
                    busy.set(false);
                    input.redraw = true;
                }
            })
            .map_err(|e| anyhow!("register libseat: {e}"))?;
        let mode = Mode::from(mode);
        tracing::info!(?path, ?mode, "acquired phone display and input");
        Ok(Self {
            renderer,
            mode,
            session,
            scanout,
            pending,
            next: None,
        })
    }

    pub fn ready(&self) -> bool {
        self.session.is_active() && !self.pending.get()
    }
    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>)> {
        let (buffer, _) = self.scanout.borrow_mut().next_buffer()?;
        let target = self.renderer.bind(self.next.insert(buffer))?;
        Ok((&mut self.renderer, target))
    }
    pub fn submit(
        &mut self,
        damage: Rect,
        sync: SyncPoint,
        feedback: OutputPresentationFeedback,
        touch_us: Option<u64>,
    ) -> Result<()> {
        self.scanout.borrow_mut().queue_buffer(
            Some(sync),
            Some(vec![damage]),
            (feedback, touch_us),
        )?;
        self.next = None;
        self.pending.set(true);
        Ok(())
    }
}
