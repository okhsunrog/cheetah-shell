mod fence;
use crate::{
    dqe::{Color, ProfileId, Profiles},
    kms::{Buffers, Kms, Plane},
    state::ShellState,
    transaction::{ModeChange, Output, OutputTransaction, Retry},
};
use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::{
            Fourcc, Slot,
            dmabuf::Dmabuf,
            gbm::{GbmBuffer, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime},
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
use std::os::fd::{AsFd, OwnedFd};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use smithay::reexports::drm::control::Mode as DrmMode;
use smithay::{
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    utils::{Clock, Monotonic, Time},
    wayland::presentation::Refresh,
};
use std::time::{Duration, Instant};

use crate::presentation::{DisplayedScene, FrameId};

pub struct Flip {
    pub id: FrameId,
    pub presented: Instant,
    pub ready: Option<Instant>,
    pub latency_us: Option<u64>,
    pub sequence: u32,
    pub hw_clock: bool,
}

struct Feedback {
    id: FrameId,
    feedback: crate::presentation::Batch,
    touch_us: Option<u64>,
    fence: Option<OwnedFd>,
}
enum Scanout {
    Composed {
        _slot: Slot<GbmBuffer>,
    },
    Direct {
        _fb: smithay::backend::drm::gbm::GbmFramebuffer,
        _client: smithay::backend::renderer::utils::Buffer,
    },
}
type Display = Output<DrmMode, Scanout, Feedback, Option<OwnedFd>>;

pub struct Phone {
    pub renderer: GlesRenderer,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    reported: DrmMode,
    kms: Kms,
    reloading: Option<std::sync::mpsc::Receiver<Option<Profiles>>>,
    buffers: Buffers,
    output: Rc<RefCell<Display>>,
    resumed: Rc<Cell<bool>>,
    light: tokio::sync::mpsc::UnboundedSender<crate::shell_ui::ScreenPrefs>,
    light_key: Option<(i32, i32, i32)>,
    pub depth: i32,
    presentation: DisplayedScene,
    session: LibSeatSession,
    gbm: GbmDevice<DrmDeviceFd>,
    next: Option<(Slot<GbmBuffer>, Dmabuf, Plane)>,
}

impl Phone {
    pub fn open(
        handle: &LoopHandle<'_, ShellState>,
        presentation: DisplayedScene,
        services: &crate::services::Services,
    ) -> Result<Self> {
        let (mut session, notifier) = LibSeatSession::new().context("open libseat session")?;
        let path = std::env::var_os("CHEETAH_DRM_DEVICE")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/dev/dri/by-path/platform-1c240000.display-controller-card".into());
        let fd = DrmDeviceFd::new(DeviceFd::from(
            session
                .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK)
                .context("open KMS device through libseat")?,
        ));
        let (mut drm, flips) = DrmDevice::new(fd.clone(), false)?;
        anyhow::ensure!(drm.is_atomic(), "gs-decon requires atomic KMS");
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
        let (crtc, plane) = connector
            .encoders()
            .iter()
            .filter_map(|&id| drm.get_encoder(id).ok())
            .flat_map(|e| resources.filter_crtcs(e.possible_crtcs()))
            .collect::<Vec<_>>()
            .into_iter()
            .find_map(|crtc| Some((crtc, drm.planes(&crtc).ok()?.primary.into_iter().next()?)))
            .context("no primary plane for DSI")?;
        let mut kms = Kms::new(fd.clone(), connector.handle(), crtc, plane, mode)?;
        if kms.color_supported() {
            kms.profiles = Profiles::load();
        } else {
            tracing::warn!("incomplete gs-decon DQE properties, disabling calibration");
        }
        let gbm = GbmDevice::new(fd)?;
        let display = unsafe { EGLDisplay::new(gbm.clone()) }?;
        let renderer = unsafe { GlesRenderer::new(EGLContext::new(&display)?) }?;
        let formats = Bind::<Dmabuf>::supported_formats(&renderer)
            .context("no renderable DMA-BUF formats")?;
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
        let buffers = Buffers::new(&kms, &gbm, mode, preferred, &formats)?;
        let depth = buffers.depth();
        let output = Rc::new(RefCell::new(Display::new(mode)));
        let submitted = output.clone();
        let trace_frames = std::env::var_os("CHEETAH_TRACE_FRAMES").is_some();
        let clock = Clock::<Monotonic>::new();
        let display = presentation.clone();
        handle
            .insert_source(flips, move |event, metadata, input| match event {
                DrmEvent::VBlank(id) if id == crtc => {
                    let mut output = submitted.borrow_mut();
                    let Some(Feedback {
                        id,
                        feedback,
                        touch_us,
                        fence,
                    }) = output.complete()
                    else {
                        // State-only and stale events have no client presentation.
                        if trace_frames {
                            tracing::info!(
                                sequence = metadata.map(|m| m.sequence),
                                "KMS event without client presentation"
                            );
                        }
                        return;
                    };
                    if !display.borrow_mut().complete(id) {
                        return;
                    }
                    let zero_copy = matches!(output.displayed, Some(Scanout::Direct { .. }));
                    let refresh =
                        Mode::from(output.mode.expect("a frame needs an active mode")).refresh;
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
                    // Read the sync_file only after the matching completion. Anchor both
                    // timestamps to the same monotonic clock conversion.
                    let present_us = timestamp.as_micros();
                    let presented = crate::input::event_instant(present_us);
                    let ready_us = fence
                        .as_ref()
                        .and_then(|fd| fence::completion_us(fd.as_fd()));
                    let ready = ready_us
                        .and_then(|us| present_us.checked_sub(us))
                        .and_then(|age| presented.checked_sub(Duration::from_micros(age)));
                    let sequence = metadata.map_or(0, |m| m.sequence);
                    input.presented = Some(Flip {
                        id,
                        presented,
                        ready,
                        latency_us: touch_us.and_then(|t| present_us.checked_sub(t)),
                        sequence,
                        hw_clock: flags.contains(Kind::HwClock),
                    });
                    if trace_frames {
                        tracing::info!(
                            sequence,
                            present_us,
                            ready_us,
                            zero_copy,
                            touch_us,
                            latency_us = touch_us.and_then(|t| present_us.checked_sub(t)),
                            "page flip"
                        );
                    }
                    crate::presentation::presented(
                        feedback,
                        timestamp,
                        Refresh::fixed(Duration::from_secs_f64(1000. / f64::from(refresh))),
                        u64::from(sequence),
                        flags,
                    );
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
        let seat_output = output.clone();
        let display = presentation.clone();
        handle
            .insert_source(notifier, move |event, _, input| match event {
                Event::PauseSession => {
                    seat_output.borrow_mut().reset();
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
                    seat_output.borrow_mut().reset();
                    display.borrow_mut().invalidate();
                    input.requests.request(crate::scheduler::Reason::Output);
                }
            })
            .map_err(|e| anyhow!("register libseat: {e}"))?;
        tracing::info!(?path, ?mode, depth, "acquired phone display and input");
        Ok(Self {
            renderer,
            reported: mode,
            kms,
            reloading: None,
            buffers,
            output,
            session,
            modes: connector.modes().to_vec(),
            resumed,
            depth,
            light: crate::sensor::backlight(services),
            light_key: None,
            gbm,
            presentation,
            next: None,
        })
    }

    pub fn mode(&self) -> Mode {
        self.reported.into()
    }

    pub fn configure(
        &mut self,
        p: &crate::shell_ui::ScreenPrefs,
        hz: i32,
        hour: u32,
        services: &crate::services::Services,
    ) {
        if self.resumed.replace(false) {
            self.light_key = None;
            self.buffers.reset();
            if self.kms.color_supported() {
                self.reloading =
                    Some(services.request(|_| async {
                        tokio::task::spawn_blocking(Profiles::load).await.ok()
                    }));
            }
        }
        if let Some(rx) = &self.reloading {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(Some(profiles)) => {
                    self.kms.profiles = profiles;
                    self.reloading = None;
                }
                Ok(None) | Err(TryRecvError::Disconnected) => self.reloading = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut output = self.output.borrow_mut();
        if let Some(mode) = output.mode {
            self.reported = mode;
        }
        if !self.session.is_active() || !output.powered {
            return;
        }
        let key = (p.brightness, p.auto, p.outdoor);
        if self.light_key != Some(key) {
            let _ = self.light.send(p.clone());
            self.light_key = Some(key);
        }
        let target = self
            .modes
            .iter()
            .copied()
            .find(|m| m.vrefresh() as i32 == hz && m.size() == self.reported.size())
            .unwrap_or(self.reported);
        let color = self
            .kms
            .color_supported()
            .then(|| self.kms.profiles.resolve(Color::new(p, hour)));
        output.configure(target, color);
    }

    pub fn calibrated(&self) -> bool {
        self.output
            .borrow()
            .color
            .is_some_and(|c| c.profile != ProfileId::Native)
    }

    pub fn toggle_power(&mut self) {
        let mut output = self.output.borrow_mut();
        output.powered = !output.powered;
        output.frame_retry = Retry::default();
        self.buffers.reset();
        self.light_key = None;
    }

    pub fn ready(&self) -> bool {
        let output = self.output.borrow();
        self.session.is_active()
            && output.powered
            && !output.busy()
            && output.frame_retry.ready(Instant::now())
            && self.presentation.borrow().ready()
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        if !self.session.is_active() {
            return None;
        }
        self.output.borrow().timeout(now)
    }

    /// Never rescue a transaction on time alone. The fence and page flip
    /// are part of the same kernel event. Between dispatches this thread
    /// is the only reader of the single-CRTC DRM event stream.
    pub fn recover_stall(&mut self, now: Instant) -> bool {
        if !self.session.is_active() {
            return false;
        }
        if !self.output.borrow_mut().recover(now, |proof| {
            let Some(fd) = proof else {
                return Ok(false);
            };
            if fence::completion_us(fd.as_fd()).is_none() {
                return Ok(false);
            }
            fence::drain_events(self.kms.fd.as_fd())?;
            Ok(true)
        }) {
            return false;
        }
        self.presentation.borrow_mut().invalidate();
        self.buffers.reset();
        self.light_key = None;
        true
    }

    pub fn scanout_formats(&self) -> Result<(u64, smithay::backend::allocator::format::FormatSet)> {
        Ok((self.kms.fd.dev_id()?, self.kms.formats.clone()))
    }

    /// Called between dispatch batches. A real frame from the last batch
    /// already took any applicable changes. Otherwise reuse the current FB.
    pub fn flush_state(&self) -> Result<()> {
        if !self.session.is_active() {
            return Ok(());
        }
        let mut output = self.output.borrow_mut();
        let now = Instant::now();
        let Some(changes) = output.plan(now, false) else {
            return Ok(());
        };
        // DRM rejects PAGE_FLIP_EVENT when both old and new CRTC are off.
        if matches!(changes.mode, ModeChange::Disable)
            && output.mode.is_none()
            && !self.kms.active()?
        {
            output.disabled();
            return Ok(());
        }
        if let Some((changes, proof)) = output.attempt(now, changes, false, |delta, previous| {
            self.kms.commit(delta, previous, None, false)
        })? {
            output.accepted(
                Instant::now(),
                proof,
                OutputTransaction {
                    changes,
                    frame: None,
                },
            );
        }
        Ok(())
    }

    pub fn try_scanout(
        &mut self,
        id: FrameId,
        root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        feedback: impl FnOnce() -> crate::presentation::Batch,
        touch_us: Option<u64>,
    ) -> bool {
        use smithay::backend::{
            drm::gbm::framebuffer_from_wayland_buffer,
            renderer::{buffer_has_alpha, utils::with_renderer_surface_state},
        };
        use smithay::utils::{Rectangle, Transform};
        let geometry = crate::server::window_geometry(root);
        let dst = Rectangle::from_size(self.mode().size);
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
        let mut state = self.output.borrow_mut();
        let Some(changes) = state.plan(Instant::now(), true) else {
            return false;
        };
        let Ok(Some(fb)) = framebuffer_from_wayland_buffer(&self.kms.fd, &self.gbm, &buffer, true)
        else {
            return false;
        };
        let plane = Plane {
            fb: *fb.as_ref(),
            src,
            fence: None,
        };
        // Test the actual imported FB and configuration, including its DMA
        // mapping. Neither a test nor a rejected flip consumes the snapshot.
        if self
            .kms
            .commit(changes, state.color, Some(&plane), true)
            .is_err()
        {
            return false;
        }
        let Ok(proof) = self.kms.commit(changes, state.color, Some(&plane), false) else {
            return false;
        };
        state.accepted(
            Instant::now(),
            proof,
            OutputTransaction {
                changes,
                frame: Some((
                    Scanout::Direct {
                        _fb: fb,
                        _client: buffer,
                    },
                    Feedback {
                        id,
                        feedback: feedback(),
                        touch_us,
                        fence: None,
                    },
                )),
            },
        );
        self.buffers.reset();
        true
    }

    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>, usize)> {
        let (slot, dmabuf, _) = self.next.insert(self.buffers.acquire(&self.kms)?);
        let target = self.renderer.bind(dmabuf)?;
        Ok((&mut self.renderer, target, usize::from(slot.age())))
    }

    pub fn submit(
        &mut self,
        id: FrameId,
        sync: SyncPoint,
        feedback: impl FnOnce() -> crate::presentation::Batch,
        touch_us: Option<u64>,
    ) -> Result<bool> {
        let (slot, _dmabuf, mut plane) = self.next.take().context("missing bound buffer")?;
        plane.fence = self.kms.fence(sync)?;
        let mut state = self.output.borrow_mut();
        let changes = state
            .plan(Instant::now(), true)
            .context("output unavailable during draw")?;
        let Some((changes, proof)) =
            state.attempt(Instant::now(), changes, true, |delta, previous| {
                self.kms.commit(delta, previous, Some(&plane), false)
            })?
        else {
            self.buffers.reset();
            self.presentation.borrow_mut().reject(id);
            return Ok(false);
        };
        self.buffers.submitted(&slot);
        state.accepted(
            Instant::now(),
            proof,
            OutputTransaction {
                changes,
                frame: Some((
                    Scanout::Composed { _slot: slot },
                    Feedback {
                        id,
                        feedback: feedback(),
                        touch_us,
                        fence: plane.fence,
                    },
                )),
            },
        );
        Ok(true)
    }
}
