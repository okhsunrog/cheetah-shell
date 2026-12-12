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

use crate::presentation::{DisplayedScene, FrameId};

type Feedback = (FrameId, OutputPresentationFeedback, Option<u64>);
type Scanout = GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, Feedback>;
type ClientFrame = (
    smithay::backend::drm::gbm::GbmFramebuffer,
    smithay::backend::renderer::utils::Buffer,
);
#[derive(Default)]
struct Direct {
    displayed: Option<ClientFrame>,
    pending: Option<(ClientFrame, Feedback)>,
}

pub struct Phone {
    pub renderer: GlesRenderer,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    refresh: Rc<Cell<Refresh>>,
    pipeline: crate::dqe::Pipeline,
    resumed: Rc<Cell<bool>>,
    light: std::sync::mpsc::Sender<crate::shell_ui::ScreenPrefs>,
    light_key: Option<(i32, i32, i32)>,
    requested_hz: Option<i32>,
    pub depth: i32,
    pub mode: Mode,
    scanout: Rc<RefCell<Scanout>>,
    presentation: DisplayedScene,
    session: LibSeatSession,
    gbm: GbmDevice<DrmDeviceFd>,
    direct: Rc<RefCell<Direct>>,
    powered: bool,
    next: Option<Dmabuf>,
}

impl Phone {
    pub fn open(handle: &LoopHandle<'_, Input>, presentation: DisplayedScene) -> Result<Self> {
        let (mut session, notifier) = LibSeatSession::new().context("open libseat session")?;
        let path = std::env::var_os("CHEETAH_DRM_DEVICE")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/dev/dri/by-path/platform-1c240000.display-controller-card".into());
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
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let preferred = if crate::display::load().depth == 10 {
            &[
                Fourcc::Argb2101010,
                Fourcc::Xrgb2101010,
                Fourcc::Argb8888,
                Fourcc::Xrgb8888,
            ][..]
        } else {
            &[Fourcc::Argb8888, Fourcc::Abgr8888, Fourcc::Xrgb8888][..]
        };
        let scanout = Rc::new(RefCell::new(Scanout::new(
            surface, allocator, preferred, formats,
        )?));
        let refresh = Rc::new(Cell::new(Refresh::fixed(Duration::from_secs_f64(
            1000. / f64::from(Mode::from(mode).refresh),
        ))));
        let current_refresh = refresh.clone();
        let trace_frames = std::env::var_os("CHEETAH_TRACE_FRAMES").is_some();
        let clock = Clock::<Monotonic>::new();
        let direct = Rc::new(RefCell::new(Direct::default()));
        let client_frames = direct.clone();
        let frames = scanout.clone();
        let display = presentation.clone();
        handle
            .insert_source(flips, move |event, metadata, input| match event {
                DrmEvent::VBlank(id) if id == crtc => {
                    let mut clients = client_frames.borrow_mut();
                    let pending = clients.pending.take();
                    let zero_copy = pending.is_some();
                    let retired = if let Some((frame, feedback)) = pending {
                        if clients.displayed.is_none() {
                            tracing::info!("direct scanout active");
                        }
                        clients.displayed = Some(frame);
                        Ok(Some(feedback))
                    } else {
                        let frame = frames.borrow_mut().frame_submitted();
                        if matches!(frame, Ok(Some(_))) {
                            clients.displayed = None;
                        }
                        frame
                    };
                    match retired {
                        Ok(Some((id, mut feedback, touch_us))) => {
                            if !display.borrow_mut().complete(id) {
                                return;
                            }
                            let mut flags = Kind::Vsync | Kind::HwCompletion;
                            if zero_copy {
                                flags |= Kind::ZeroCopy;
                            }
                            let timestamp = match metadata.map(|m| m.time) {
                                Some(DrmEventTime::Monotonic(t)) => {
                                    flags |= Kind::HwClock;
                                    Time::<Monotonic>::from(t)
                                }
                                _ => clock.now(),
                            };
                            input.presented =
                                Some(crate::input::event_instant(timestamp.as_micros()));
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
                            feedback.presented(
                                timestamp,
                                refresh.get(),
                                u64::from(sequence),
                                flags,
                            );
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!(%e, "retire KMS frame"),
                    }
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
        let resumed = Rc::new(Cell::new(false));
        let activate = resumed.clone();
        let buffers = scanout.clone();
        let display = presentation.clone();
        handle
            .insert_source(notifier, move |event, _, input| match event {
                Event::PauseSession => {
                    display.borrow_mut().invalidate();
                    input.cancel(std::time::Instant::now());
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
                    activate.set(true);
                    buffers.borrow_mut().reset_buffers();
                    display.borrow_mut().invalidate();
                    input.requests.request(crate::scheduler::Reason::Output);
                }
            })
            .map_err(|e| anyhow!("register libseat: {e}"))?;
        let depth = match scanout.borrow().format() {
            Fourcc::Argb2101010 | Fourcc::Xrgb2101010 => 10,
            _ => 8,
        };
        let mode = Mode::from(mode);
        tracing::info!(?path, ?mode, depth, "acquired phone display and input");
        Ok(Self {
            renderer,
            mode,
            session,
            powered: true,
            modes: connector.modes().to_vec(),
            refresh: current_refresh,
            resumed,
            depth,
            pipeline: Default::default(),
            light: crate::sensor::backlight(),
            light_key: None,
            requested_hz: None,
            scanout,
            gbm,
            direct,
            presentation,
            next: None,
        })
    }

    pub fn configure(&mut self, p: &crate::shell_ui::ScreenPrefs, hz: i32, hour: u32) -> bool {
        if !self.ready() {
            return false;
        }
        if self.resumed.replace(false) {
            self.pipeline.invalidate();
            self.light_key = None;
            self.requested_hz = None;
        }
        let key = (p.brightness, p.auto, p.outdoor);
        if self.light_key != Some(key) {
            let _ = self.light.send(p.clone());
            self.light_key = Some(key);
        }
        let mut buffers = self.scanout.borrow_mut();
        let surface = buffers.surface();
        self.pipeline
            .update(surface.device_fd(), surface.crtc(), p, hour);
        // Avoid repeating a failed TEST_ONLY on every unrelated wake.
        if self.requested_hz.replace(hz) == Some(hz) || (self.mode.refresh + 500) / 1000 == hz {
            return false;
        }
        let Some(mode) = self
            .modes
            .iter()
            .copied()
            .find(|m| m.vrefresh() as i32 == hz && Mode::from(*m).size == self.mode.size)
        else {
            return false;
        };
        if let Err(e) = buffers.use_mode(mode) {
            tracing::warn!(%e,"refresh switch");
            return false;
        }
        self.mode = Mode::from(mode);
        self.refresh.set(Refresh::fixed(Duration::from_secs_f64(
            1000. / self.mode.refresh as f64,
        )));
        true
    }
    pub fn calibrated(&self) -> bool {
        self.pipeline.calibrated
    }
    pub fn toggle_power(&mut self) -> Result<()> {
        if self.powered {
            self.scanout.borrow().surface().clear()?;
        } else {
            self.scanout.borrow_mut().reset_buffers();
            self.resumed.set(true);
        }
        self.powered = !self.powered;
        tracing::info!(on = self.powered, "panel power");
        Ok(())
    }
    pub fn ready(&self) -> bool {
        self.powered && self.session.is_active() && self.presentation.borrow().ready()
    }
    pub fn scanout_formats(&self) -> Result<(u64, smithay::backend::allocator::format::FormatSet)> {
        let buffers = self.scanout.borrow();
        let surface = buffers.surface();
        Ok((
            surface.device_fd().dev_id()?,
            surface.plane_info().formats.clone(),
        ))
    }
    pub fn try_scanout(
        &mut self,
        id: FrameId,
        root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        output: &smithay::output::Output,
        touch_us: Option<u64>,
    ) -> bool {
        use smithay::backend::{
            drm::{PlaneConfig, PlaneState, gbm::framebuffer_from_wayland_buffer},
            renderer::{buffer_has_alpha, utils::with_renderer_surface_state},
        };
        use smithay::utils::{Rectangle, Transform};
        let geometry = crate::server::window_geometry(root);
        let dst = Rectangle::from_size(self.mode.size);
        let candidate = with_renderer_surface_state(root, |state| {
            let buffer = state.buffer()?;
            let view = state.view()?;
            let logical = Rectangle::from_size(view.dst);
            let scale = (f64::from(dst.size.w) / f64::from(view.dst.w))
                .min(f64::from(dst.size.h) / f64::from(view.dst.h));
            let size: smithay::utils::Size<i32, smithay::utils::Physical> =
                view.dst.to_physical_precise_round(scale);
            // A fractional-scale configure rounds to whole logical pixels.
            // Accept the panel-native source in that case as well.
            let physical = state
                .buffer_size()?
                .to_buffer(state.buffer_scale(), state.buffer_transform());
            let native_source = physical.w == dst.size.w
                && physical.h == dst.size.h
                && view.src == Rectangle::from_size(state.buffer_size()?).to_f64()
                && (size.w - dst.size.w).abs().max((size.h - dst.size.h).abs())
                    <= scale.ceil() as i32;
            if geometry != logical
                || (!native_source && size != dst.size)
                || state.buffer_transform() != Transform::Normal
                || !(buffer_has_alpha(buffer) == Some(false)
                    || state
                        .opaque_regions()?
                        .iter()
                        .any(|r| r.contains_rect(logical)))
            {
                return None;
            }
            let src = view.src.to_buffer(
                f64::from(state.buffer_scale()),
                Transform::Normal,
                &state.buffer_size()?.to_f64(),
            );
            Some((buffer.clone(), src))
        })
        .flatten();
        let Some((buffer, src)) = candidate else {
            return false;
        };
        let compositor = self.scanout.borrow();
        let surface = compositor.surface();
        if surface.commit_pending() {
            return false;
        }
        let Ok(Some(fb)) =
            framebuffer_from_wayland_buffer(surface.device_fd(), &self.gbm, &buffer, true)
        else {
            return false;
        };
        let plane = PlaneState {
            handle: surface.plane(),
            config: Some(PlaneConfig {
                src,
                dst,
                transform: Transform::Normal,
                alpha: 1.,
                damage_clips: None,
                fb: *fb.as_ref(),
                fence: None,
            }),
        };
        if surface.test_state([plane.clone()], false).is_err()
            || surface.page_flip([plane], true).is_err()
        {
            return false;
        }
        let mut feedback = OutputPresentationFeedback::new(output);
        smithay::desktop::utils::take_presentation_feedback_surface_tree(
            root,
            &mut feedback,
            |_, _| Some(output.clone()),
            |_, _| Kind::ZeroCopy,
        );
        self.direct.borrow_mut().pending = Some(((fb, buffer), (id, feedback, touch_us)));
        true
    }
    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>, usize)> {
        let (buffer, age) = self.scanout.borrow_mut().next_buffer()?;
        let target = self.renderer.bind(self.next.insert(buffer))?;
        Ok((&mut self.renderer, target, usize::from(age)))
    }
    pub fn submit(
        &mut self,
        id: FrameId,
        damage: &[Rect],
        sync: SyncPoint,
        feedback: OutputPresentationFeedback,
        touch_us: Option<u64>,
    ) -> Result<()> {
        self.scanout.borrow_mut().queue_buffer(
            Some(sync),
            Some(damage.to_vec()),
            (id, feedback, touch_us),
        )?;
        self.next = None;
        Ok(())
    }
}
