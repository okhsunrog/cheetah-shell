mod fence;
use crate::{
    display::{Fallback, Link, Size},
    dqe::{Color, ProfileId, Profiles},
    kms::{Buffers, Kms, Plane},
    shell_ui::Exporter,
    state::ShellState,
    transaction::{Attempt, Extent, ModeChange, Output, OutputTransaction, Retry},
    vulkan::{self, VulkanRenderer},
};
use anyhow::{Context, Result, anyhow, ensure};
use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc, Modifier, Slot,
            dmabuf::{AsDmabuf, Dmabuf},
            format::FormatSet,
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime},
        egl::{EGLContext, EGLDevice, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            Bind, ImportDma, Renderer,
            gles::{GlesRenderer, GlesTarget},
            sync::SyncPoint,
        },
        session::{Event, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent},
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

impl Extent for DrmMode {
    fn extent(&self) -> Size {
        self.size()
    }
}

pub struct Phone {
    pub renderer: GlesRenderer,
    /// Composes the frames instead of `renderer`, which then only serves the
    /// interface and screenshots.
    vulkan: Option<VulkanRenderer>,
    modes: Vec<DrmMode>,
    // Size and nominal rate of each mode, in the same order.
    timings: Vec<(Size, i32)>,
    sizes: Vec<Size>,
    // The last mode the panel confirmed. Frames are drawn for the size of
    // the swapchain, which leads it during a resolution switch.
    reported: DrmMode,
    // A size that could not be applied. It is not tried again until the
    // request changes. The shell takes `rejected` to restore the preference.
    refused: Option<Size>,
    rejected: Option<Size>,
    // Set by a hotplug uevent and by a completed switch. The panel can fail
    // a size after the kernel accepted it, which only link-status reports.
    hotplug: Rc<Cell<bool>>,
    fallback: Fallback,
    // The frame that returns to the previous size is in flight or due.
    recovering: bool,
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

/// Whether the panel lowers its own rate while the picture does not change.
/// Kernels without this attribute keep the panel at the rate of the mode.
pub fn panel_idles() -> bool {
    std::fs::read_to_string("/sys/class/backlight/1c2c0000.dsi.0/idle_hz")
        .is_ok_and(|hz| hz.trim() != "0")
}

/// Vulkan composes the frames. With `CHEETAH_RENDERER=gles`, or when the driver
/// lacks something, GLES does.
fn vulkan() -> Option<VulkanRenderer> {
    if std::env::var_os("CHEETAH_RENDERER").is_some_and(|v| v == "gles") {
        return None;
    }
    match vulkan::Device::new().and_then(VulkanRenderer::new) {
        Ok(renderer) => {
            tracing::info!(gpu = renderer.dev.name, "composing with Vulkan");
            Some(renderer)
        }
        Err(e) => {
            tracing::error!(e = %format_args!("{e:#}"), "Vulkan is unusable, composing with GLES");
            None
        }
    }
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
        let modes = connector.modes().to_vec();
        let timings: Vec<_> = modes
            .iter()
            .map(|m| (m.size(), m.vrefresh() as i32))
            .collect();
        let sizes = crate::display::sizes(&timings);
        let prefs = crate::display::load();
        let full = *sizes.first().context("panel has no modes")?;
        let wanted = crate::display::resolution(&prefs, &sizes).unwrap_or(full);
        if (prefs.width, prefs.height) != (0, 0)
            && (prefs.width, prefs.height) != (wanted.0.into(), wanted.1.into())
        {
            tracing::warn!(
                width = prefs.width,
                height = prefs.height,
                ?sizes,
                "the panel does not offer the saved resolution, using full resolution"
            );
        }
        // Start at the fastest mode of a size. The refresh policy chooses
        // among its rates before the first frame.
        let fastest = |size: Size| {
            modes
                .iter()
                .copied()
                .filter(|m| m.size() == size)
                .max_by_key(|m| m.vrefresh())
                .expect("a size comes from the mode list")
        };
        let (crtc, plane) = connector
            .encoders()
            .iter()
            .filter_map(|&id| drm.get_encoder(id).ok())
            .flat_map(|e| resources.filter_crtcs(e.possible_crtcs()))
            .collect::<Vec<_>>()
            .into_iter()
            .find_map(|crtc| Some((crtc, drm.planes(&crtc).ok()?.primary.into_iter().next()?)))
            .context("no primary plane for DSI")?;
        let mut kms = Kms::new(fd.clone(), connector.handle(), crtc, plane)?;
        if kms.color_supported() {
            kms.profiles = Profiles::load();
        } else {
            tracing::warn!("incomplete gs-decon DQE properties, disabling calibration");
        }
        let gbm = GbmDevice::new(fd)?;
        let display = unsafe { EGLDisplay::new(gbm.clone()) }?;
        let renderer = unsafe { GlesRenderer::new(EGLContext::new(&display)?) }?;
        let mut formats = Bind::<Dmabuf>::supported_formats(&renderer)
            .context("no renderable DMA-BUF formats")?;
        let vulkan = vulkan();
        if let Some(vulkan) = &vulkan {
            formats = formats
                .intersection(&vulkan.dev.rendered)
                .copied()
                .collect();
        }
        let preferred = if prefs.depth == 10 {
            &[
                Fourcc::Argb2101010,
                Fourcc::Xrgb2101010,
                Fourcc::Argb8888,
                Fourcc::Xrgb8888,
            ][..]
        } else {
            &[Fourcc::Argb8888, Fourcc::Abgr8888, Fourcc::Xrgb8888][..]
        };
        let mut rejected = None;
        let (mode, buffers) = match Buffers::new(&kms, &gbm, fastest(wanted), preferred, &formats) {
            Ok(buffers) => (fastest(wanted), buffers),
            Err(e) if wanted != full => {
                tracing::error!(
                    e = %format_args!("{e:#}"),
                    size = ?wanted,
                    "the saved resolution cannot be applied, using full resolution"
                );
                rejected = Some(wanted);
                let mode = fastest(full);
                (mode, Buffers::new(&kms, &gbm, mode, preferred, &formats)?)
            }
            Err(e) => return Err(e),
        };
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
        let hotplug = Rc::new(Cell::new(false));
        let device = kms.fd.dev_id()?;
        let changed = hotplug.clone();
        match UdevBackend::new(session.seat()) {
            Ok(monitor) => {
                if !monitor.device_list().any(|(id, _)| id == device) {
                    tracing::warn!("udev lists no display device on this seat for hotplug events");
                }
                handle
                    .insert_source(monitor, move |event, _, _| {
                        if let UdevEvent::Changed { device_id } = event
                            && device_id == device
                        {
                            changed.set(true);
                        }
                    })
                    .map_err(|e| anyhow!("register udev monitor: {e}"))?;
            }
            Err(e) => tracing::warn!(%e, "no udev monitor, a failed panel link goes unnoticed"),
        }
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
        tracing::info!(
            ?path,
            ?mode,
            ?sizes,
            depth,
            "acquired phone display and input"
        );
        Ok(Self {
            renderer,
            vulkan,
            reported: mode,
            refused: rejected,
            rejected,
            hotplug,
            fallback: Fallback::starting(mode.size(), full),
            recovering: false,
            kms,
            reloading: None,
            buffers,
            output,
            session,
            modes,
            timings,
            sizes,
            resumed,
            depth,
            light: crate::sensor::backlight(services),
            light_key: None,
            gbm,
            presentation,
            next: None,
        })
    }

    /// The size the shell draws for and the confirmed refresh rate.
    pub fn mode(&self) -> Mode {
        let (w, h) = self.buffers.size();
        Mode {
            size: (i32::from(w), i32::from(h)).into(),
            refresh: Mode::from(self.reported).refresh,
        }
    }

    /// Sizes the connector offers, largest first.
    pub fn sizes(&self) -> &[Size] {
        &self.sizes
    }

    pub fn resolution(&self) -> Size {
        self.buffers.size()
    }

    /// Whether the panel has confirmed the size these preferences ask for.
    pub fn shows(&self, p: &crate::shell_ui::ScreenPrefs) -> bool {
        let size = self.reported.size();
        self.buffers.size() == size && crate::display::resolution(p, &self.sizes) == Some(size)
    }

    /// A requested size that was not applied. The cause is in the log and
    /// the output continues at [`Self::resolution`].
    pub fn take_rejected(&mut self) -> Option<Size> {
        self.rejected.take()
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
        let confirmed = self.output.borrow().mode;
        if let Some(mode) = confirmed {
            if mode.size() != self.reported.size() {
                // The completed switch dropped the last buffer of the old
                // size. Do not wait for the next frame to free it.
                tracing::info!(size = ?mode.size(), "panel resolution changed");
                self.release();
                // The uevent for a failed switch can precede this session's
                // view of the completion. Look once more. This is also the
                // look after the return from a failed link.
                self.hotplug.set(true);
            }
            self.reported = mode;
        }
        if !self.session.is_active() || !self.output.borrow().powered {
            return;
        }
        let key = (p.brightness, p.auto, p.outdoor);
        if self.light_key != Some(key) {
            let _ = self.light.send(p.clone());
            self.light_key = Some(key);
        }
        self.check_link();
        self.resize(p, hz);
        let target = crate::display::pick(&self.timings, self.buffers.size(), hz)
            .map_or(self.reported, |index| self.modes[index]);
        let color = self
            .kms
            .color_supported()
            .then(|| self.kms.profiles.resolve(Color::new(p, hour)));
        self.output.borrow_mut().configure(target, color);
    }

    /// Follow the resolution preference while nothing is in flight. Only the
    /// swapchain changes here. The next frame is drawn for the new size and
    /// carries the mode, and the buffer on the panel stays until that frame
    /// has replaced it. The scanout pool holds one buffer of each size at
    /// the switch.
    fn resize(&mut self, p: &crate::shell_ui::ScreenPrefs, hz: i32) {
        let Some(wanted) = crate::display::resolution(p, &self.sizes) else {
            return;
        };
        if self.refused != Some(wanted) {
            self.refused = None;
        }
        let current = self.buffers.size();
        if wanted == current || self.refused.is_some() || !self.ready() {
            return;
        }
        let Some(mode) = crate::display::pick(&self.timings, wanted, hz).map(|i| self.modes[i])
        else {
            return;
        };
        let change = if self.output.borrow().mode.is_some() {
            ModeChange::Resize(mode)
        } else {
            ModeChange::Enable(mode)
        };
        self.buffers.resize(wanted);
        self.release();
        if let Err(e) = self.buffers.test(&self.kms, change) {
            tracing::error!(
                e = %format_args!("{e:#}"),
                from = ?current,
                to = ?wanted,
                "resolution switch refused, keeping the current mode"
            );
            self.revert(current);
            return;
        }
        tracing::info!(from = ?current, to = ?wanted, "switching panel resolution");
        // The panel can still fail the size after the kernel accepted it.
        // Only this requested switch records where to return to, never the
        // way back.
        self.fallback.switched(current);
    }

    /// Read link-status after a hotplug uevent, once no switch is under way.
    /// The kernel left the previous size running if the panel failed the
    /// new one. The frame that returns to that size also writes GOOD to
    /// link-status, which only legacy setCrtc resets in the kernel. The
    /// completed return leads here once more to read the result.
    fn check_link(&mut self) {
        let current = self.buffers.size();
        if !self.hotplug.get() || self.output.borrow().busy() || current != self.reported.size() {
            return;
        }
        self.hotplug.set(false);
        let bad = self.kms.link_bad().unwrap_or_else(|e| {
            tracing::warn!(%e, "read connector link-status");
            false
        });
        let recovered = std::mem::take(&mut self.recovering);
        match self.fallback.check(bad, current) {
            Link::Good if recovered => {
                tracing::info!(size = ?current, "panel link is GOOD again")
            }
            Link::Good => {}
            Link::Return(size) => {
                tracing::error!(
                    failed = ?current,
                    back = ?size,
                    "the panel did not take the new resolution, returning to the previous one"
                );
                self.output.borrow_mut().retrain();
                self.recovering = true;
                self.revert(size);
            }
            Link::Lost => tracing::error!(
                size = ?current,
                after_return = recovered,
                "connector link-status is BAD and no other resolution is known to work"
            ),
        }
    }

    /// The panel still shows `size`. Draw for it again and let the shell
    /// restore the preference.
    fn revert(&mut self, size: Size) {
        let refused = self.buffers.size();
        self.buffers.resize(size);
        self.release();
        self.refused = Some(refused);
        self.rejected = Some(refused);
    }

    /// The renderer keeps an EGL image for each buffer it has drawn to.
    /// Destroy those of dropped buffers so the scanout pool gets them back.
    fn release(&mut self) {
        if let Err(e) = self.renderer.cleanup_texture_cache() {
            tracing::warn!(%e, "release scanout buffers");
        }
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
        if let Attempt::Sent(changes, proof) =
            output.attempt(now, changes, false, |delta, previous| {
                self.kms.commit(delta, previous, None, false)
            })?
        {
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
        candidate: crate::scene::DirectScanout<'_>,
        feedback: impl FnOnce() -> crate::presentation::Batch,
        touch_us: Option<u64>,
    ) -> bool {
        use smithay::backend::{
            drm::gbm::framebuffer_from_wayland_buffer,
            renderer::{buffer_has_alpha, utils::with_renderer_surface_state},
        };
        use smithay::utils::{Rectangle, Transform};
        let root = candidate.root();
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
            size: self.buffers.size(),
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

    /// Client formats that Vulkan samples, when it draws the clients.
    pub fn composed_formats(&self) -> Option<FormatSet> {
        Some(self.vulkan.as_ref()?.dmabuf_formats())
    }

    pub fn has_vulkan(&self) -> bool {
        self.vulkan.is_some()
    }

    /// Skia on the device that composes, if `CHEETAH_SLINT=skia` asks for it.
    #[cfg(feature = "skia")]
    pub fn skia(&self) -> Option<crate::vulkan::Skia> {
        std::env::var_os("CHEETAH_SLINT").filter(|v| v == "skia")?;
        crate::vulkan::Skia::new(self.vulkan.as_ref()?.dev.clone())
            .inspect(|_| tracing::info!("painting Slint with Skia on Vulkan"))
            .inspect_err(
                |e| tracing::error!(e = %format_args!("{e:#}"), "no Skia, painting with GLES"),
            )
            .ok()
    }

    /// Memory for textures that GLES paints and Vulkan composes.
    pub fn exporter(&self) -> Result<Exporter> {
        let vulkan = self.vulkan.as_ref().context("no Vulkan renderer")?;
        let display = self.renderer.egl_context().display();
        let node = EGLDevice::device_for_display(display)?.render_device_path()?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)?;
        let mut gbm = GbmAllocator::new(GbmDevice::new(file)?, GbmBufferFlags::RENDERING);
        let code = Fourcc::Abgr8888;
        let modifiers: Vec<_> = display
            .dmabuf_render_formats()
            .intersection(display.dmabuf_texture_formats())
            .filter(|f| f.code == code && f.modifier != Modifier::Invalid)
            .filter(|f| vulkan.dev.sampled.contains(f))
            .map(|f| f.modifier)
            .collect();
        ensure!(!modifiers.is_empty(), "no common texture layout");
        Ok(Exporter::new(move |w, h| {
            let buffer = gbm.create_buffer(w as u32, h as u32, code, &modifiers)?;
            Ok(buffer.export()?)
        }))
    }

    /// The next buffer of the screen for Vulkan.
    pub fn bind_vulkan(&mut self) -> Result<Option<(&mut VulkanRenderer, &mut Dmabuf, usize)>> {
        let Some(vulkan) = &mut self.vulkan else {
            return Ok(None);
        };
        let (slot, dmabuf, _) = self.next.insert(self.buffers.acquire(&self.kms)?);
        Ok(Some((vulkan, dmabuf, usize::from(slot.age()))))
    }

    /// GLES and the buffer that Vulkan has just composed.
    pub fn compared(&mut self) -> Option<(&mut GlesRenderer, &mut Dmabuf)> {
        let (_, dmabuf, _) = self.next.as_mut()?;
        Some((&mut self.renderer, dmabuf))
    }

    /// GLES, and whether Vulkan takes a client buffer too.
    pub fn importers(&mut self) -> (&mut GlesRenderer, impl FnMut(&Dmabuf) -> bool) {
        let vulkan = &mut self.vulkan;
        (&mut self.renderer, move |buffer: &Dmabuf| {
            vulkan
                .as_mut()
                .is_none_or(|v| v.import_dmabuf(buffer, None).is_ok())
        })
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
        let now = Instant::now();
        let changes = state
            .plan(now, true)
            .context("output unavailable during draw")?;
        let outcome = state.attempt(now, changes, true, |delta, previous| {
            self.kms.commit(delta, previous, Some(&plane), false)
        });
        let outcome = match outcome {
            // The native mode remains if the panel will not start at a
            // smaller one.
            Err(e) if state.mode.is_none() && plane.size != self.sizes[0] => {
                tracing::error!(
                    e = %format_args!("{e:#}"),
                    size = ?plane.size,
                    "the panel does not start at this resolution, returning to full resolution"
                );
                state.frame_retry = Retry::default();
                Attempt::Refused
            }
            outcome => outcome?,
        };
        let (changes, proof) = match outcome {
            Attempt::Sent(changes, proof) => (changes, proof),
            unsent => {
                // A refused size left the panel as it was, at its last mode.
                let displayed = state.mode.map_or(self.sizes[0], |mode| mode.size());
                drop(state);
                self.buffers.reset();
                self.presentation.borrow_mut().reject(id);
                if matches!(unsent, Attempt::Refused) {
                    drop(slot);
                    self.revert(displayed);
                }
                return Ok(false);
            }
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
