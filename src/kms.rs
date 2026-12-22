//! Atomic DRM for gs-decon's single primary plane. Only this module submits
//! output changes. Property blobs and exported fences live through the ioctl.
//! The swapchain has the size of one mode and is rebuilt for another.
use crate::{
    dqe::{Blobs, Color, Profiles},
    transaction::{Changes, ModeChange},
};
use anyhow::{Context, Result, bail, ensure};
use smithay::{
    backend::{
        allocator::{
            Format, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::{AsDmabuf, Dmabuf},
            format::{FormatSet, get_opaque},
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDeviceFd, PlaneInfo,
            gbm::{GbmFramebuffer, framebuffer_from_bo},
        },
        renderer::sync::SyncPoint,
    },
    reexports::drm::control::{
        AtomicCommitFlags as Flags, Device, Mode, ResourceHandle, atomic::AtomicModeReq, connector,
        crtc, framebuffer, plane, property,
    },
    utils::{Buffer, Rectangle},
};
use std::{
    collections::HashMap,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

struct Props<H> {
    object: H,
    ids: HashMap<String, property::Handle>,
}

impl<H: ResourceHandle> Props<H> {
    fn new(fd: &DrmDeviceFd, object: H) -> Result<Self> {
        let mut ids = HashMap::new();
        for (h, _) in &fd.get_properties(object)? {
            ids.insert(
                fd.get_property(*h)?.name().to_string_lossy().into_owned(),
                *h,
            );
        }
        Ok(Self { object, ids })
    }

    fn set(&self, req: &mut AtomicModeReq, name: &str, value: impl Into<u64>) -> Result<()> {
        let id = self
            .ids
            .get(name)
            .with_context(|| format!("missing DRM property {name}"))?;
        req.add_raw_property(self.object.into(), *id, value.into());
        Ok(())
    }
}

/// The primary plane covers the whole mode and never scales. `size` is the
/// mode size this framebuffer was made for.
pub struct Plane {
    pub fb: framebuffer::Handle,
    pub src: Rectangle<f64, Buffer>,
    pub size: (u16, u16),
    pub fence: Option<OwnedFd>,
}

pub struct Kms {
    pub fd: DrmDeviceFd,
    pub formats: FormatSet,
    pub profiles: Profiles,
    connector: Props<connector::Handle>,
    crtc: Props<crtc::Handle>,
    plane: Props<plane::Handle>,
    trace: bool,
    out_fence: std::cell::Cell<bool>,
}

/// Only the way back from a failed link writes link-status.
fn resets_link<M>(change: &ModeChange<M>) -> bool {
    matches!(change, ModeChange::Retrain(_))
}

fn flags<M>(change: &ModeChange<M>, test: bool) -> Flags {
    let mut flags = if test {
        Flags::TEST_ONLY
    } else {
        Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT
    };
    if !matches!(change, ModeChange::Keep) {
        flags |= Flags::ALLOW_MODESET;
    }
    flags
}

impl Kms {
    pub fn new(
        fd: DrmDeviceFd,
        connector: connector::Handle,
        crtc: crtc::Handle,
        plane: PlaneInfo,
    ) -> Result<Self> {
        Ok(Self {
            connector: Props::new(&fd, connector)?,
            crtc: Props::new(&fd, crtc)?,
            plane: Props::new(&fd, plane.handle)?,
            formats: plane.formats,
            out_fence: std::cell::Cell::new(true),
            trace: std::env::var_os("CHEETAH_TRACE_FRAMES").is_some(),
            fd,
            profiles: Profiles::default(),
        })
    }

    pub fn active(&self) -> Result<bool> {
        let active = self.crtc.ids.get("ACTIVE").context("missing CRTC ACTIVE")?;
        let props = self.fd.get_properties(self.crtc.object)?;
        for (id, value) in &props {
            if id == active {
                return Ok(*value != 0);
            }
        }
        bail!("missing CRTC ACTIVE value")
    }

    /// The kernel sets link-status to BAD when the panel did not take a
    /// commit it had already accepted. For atomic clients it stays BAD
    /// until a request writes GOOD.
    pub fn link_bad(&self) -> Result<bool> {
        let Some(status) = self.connector.ids.get("link-status") else {
            return Ok(false);
        };
        let props = self.fd.get_properties(self.connector.object)?;
        for (id, value) in &props {
            if id == status {
                // DRM_MODE_LINK_STATUS_BAD
                return Ok(*value == 1);
            }
        }
        Ok(false)
    }

    pub fn color_supported(&self) -> bool {
        [
            "DEGAMMA_LUT",
            "GAMMA_LUT",
            "GS_CGC_LUT",
            "GS_GAMMA_MATRIX",
            "CTM",
        ]
        .iter()
        .all(|k| self.crtc.ids.contains_key(*k))
    }

    pub fn fence(&self, sync: SyncPoint) -> Result<Option<OwnedFd>> {
        if self.plane.ids.contains_key("IN_FENCE_FD")
            && let Some(fd) = sync.export()
        {
            return Ok(Some(fd));
        }
        sync.wait()?;
        Ok(None)
    }

    fn primary(&self, req: &mut AtomicModeReq, p: &Plane) -> Result<()> {
        let fixed = |v: f64| (v * 65536.).round() as u64;
        for (name, value) in [
            ("CRTC_ID", u64::from(u32::from(self.crtc.object))),
            ("FB_ID", u64::from(u32::from(p.fb))),
            ("SRC_X", fixed(p.src.loc.x)),
            ("SRC_Y", fixed(p.src.loc.y)),
            ("SRC_W", fixed(p.src.size.w)),
            ("SRC_H", fixed(p.src.size.h)),
            ("CRTC_X", 0),
            ("CRTC_Y", 0),
            ("CRTC_W", p.size.0.into()),
            ("CRTC_H", p.size.1.into()),
        ] {
            self.plane.set(req, name, value)?;
        }
        if let Some(fd) = &p.fence {
            self.plane.set(req, "IN_FENCE_FD", fd.as_raw_fd() as u64)?;
        }
        Ok(())
    }

    pub fn commit(
        &self,
        changes: Changes<Mode>,
        previous: Option<Color>,
        plane: Option<&Plane>,
        test: bool,
    ) -> Result<Option<OwnedFd>> {
        let request_fence =
            !test && self.out_fence.get() && self.crtc.ids.contains_key("OUT_FENCE_PTR");
        let result = self.atomic(changes, previous, plane, test, request_fence);
        if request_fence && let Err(error) = &result {
            // A rejected ioctl has no event. If dropping only this optional
            // property works, retain the original presentation-only path.
            if let Ok(fence) = self.atomic(changes, previous, plane, false, false) {
                tracing::warn!(%error,"CRTC out-fence rejected, disabling missing-event recovery");
                self.out_fence.set(false);
                return Ok(fence);
            }
        }
        result
    }

    fn atomic(
        &self,
        changes: Changes<Mode>,
        previous: Option<Color>,
        plane: Option<&Plane>,
        test: bool,
        request_fence: bool,
    ) -> Result<Option<OwnedFd>> {
        use ModeChange::*;
        ensure!(
            plane.is_some() || !changes.empty(),
            "empty output transaction"
        );
        let mut req = AtomicModeReq::new();
        let mut blobs = Blobs::new(&self.fd);
        match changes.mode {
            Enable(mode) | Switch(mode) | Resize(mode) | Retrain(mode) => {
                ensure!(
                    plane.is_none_or(|p| p.size == mode.size()),
                    "framebuffer does not match the mode"
                );
                // The core applies GOOD only while the state is BAD. The
                // change of link-status makes this a full modeset, so the
                // panel may go through an off/on cycle. A connector without
                // the property gets the mode alone.
                if resets_link(&changes.mode) && self.connector.ids.contains_key("link-status") {
                    self.connector.set(&mut req, "link-status", 0u64)?;
                }
                match changes.mode {
                    Enable(_) | Retrain(_) => {
                        ensure!(plane.is_some(), "enable without a safe frame");
                        self.connector
                            .set(&mut req, "CRTC_ID", u32::from(self.crtc.object))?;
                        self.crtc.set(&mut req, "ACTIVE", 1u64)?;
                    }
                    // The CRTC stays active. The kernel changes the panel
                    // between two frames once it has a framebuffer to show.
                    Resize(_) => ensure!(plane.is_some(), "resolution change without a frame"),
                    _ => {}
                }
                self.crtc
                    .set(&mut req, "MODE_ID", blobs.make(Some(&mode))?)?;
            }
            Disable => {
                ensure!(
                    plane.is_none() && changes.color.is_none(),
                    "invalid disable"
                );
                self.plane.set(&mut req, "FB_ID", 0u64)?;
                self.plane.set(&mut req, "CRTC_ID", 0u64)?;
                self.connector.set(&mut req, "CRTC_ID", 0u64)?;
                self.crtc.set(&mut req, "ACTIVE", 0u64)?;
                self.crtc.set(&mut req, "MODE_ID", 0u64)?;
            }
            Keep => {}
        }
        if let Some(p) = plane {
            self.primary(&mut req, p)?;
        }
        if let Some(color) = changes.color {
            self.profiles
                .stage(color, previous, &mut blobs, |name, value| {
                    self.crtc.set(&mut req, name, value)
                })?;
        }
        let mut completion = -1_i32;
        if request_fence {
            // The kernel writes the fd synchronously, including for NONBLOCK.
            self.crtc.set(
                &mut req,
                "OUT_FENCE_PTR",
                std::ptr::from_mut(&mut completion) as u64,
            )?;
        }
        let flags = flags(&changes.mode, test);
        let result = self.fd.atomic_commit(flags, req);
        if self.trace {
            tracing::info!(
                ?flags, mode = ?changes.mode, color = ?changes.color.map(|c| c.profile),
                fb = plane.map(|p| u32::from(p.fb)), error = ?result.as_ref().err(),
                "KMS atomic"
            );
        }
        result?;
        // SAFETY: a successful atomic ioctl installs a fresh owned sync_file
        // for this property. Failed and TEST_ONLY requests transfer no fd.
        Ok((completion >= 0).then(|| unsafe { OwnedFd::from_raw_fd(completion) }))
    }
}

/// Arm's framebuffer compression with sparse 16x16 blocks: the layout that both
/// the GPU writes and DPP0 reads. DRM_FORMAT_MOD_ARM_AFBC(16x16 | SPARSE).
/// Compression keeps the pixels. It saves half of the GPU's time for a simple
/// frame and about 120 mW of memory traffic at 120 Hz.
const AFBC: u64 = 0x08 << 56 | 1 << 6 | 1;

/// Buffer layouts to try, best first: a format, its modifier and whether the
/// plane only knows the format without its alpha.
fn candidates(
    plane: &FormatSet,
    preferred: &[Fourcc],
    renderable: &FormatSet,
) -> Vec<(Fourcc, Modifier, bool)> {
    let format = |code, modifier| Format { code, modifier };
    // Whether the plane takes the format as it is, or only its opaque twin.
    let opaque = |code, modifier| {
        if plane.contains(&format(code, modifier)) {
            return Some(false);
        }
        get_opaque(code)
            .is_some_and(|other| plane.contains(&format(other, modifier)))
            .then_some(true)
    };
    let afbc = Modifier::from(AFBC);
    let compressed = preferred.iter().filter_map(|&code| {
        (std::env::var_os("CHEETAH_LINEAR").is_none()
            && !matches!(code, Fourcc::Argb2101010 | Fourcc::Xrgb2101010)
            && preferred[0] != Fourcc::Argb2101010
            && renderable.contains(&format(code, afbc)))
        .then(|| Some((code, afbc, opaque(code, afbc)?)))?
    });
    let linear = preferred.iter().filter_map(|&code| {
        let modifier = [Modifier::Linear, Modifier::Invalid]
            .into_iter()
            .find(|m| renderable.contains(&format(code, *m)))?;
        Some((code, modifier, opaque(code, Modifier::Linear)?))
    });
    compressed.chain(linear).collect()
}

pub struct Buffers {
    chain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    opaque: bool,
    size: (u16, u16),
}

impl Buffers {
    pub fn new(
        kms: &Kms,
        gbm: &GbmDevice<DrmDeviceFd>,
        mode: Mode,
        preferred: &[Fourcc],
        renderable: &FormatSet,
    ) -> Result<Self> {
        let (w, h) = mode.size();
        for (code, modifier, opaque) in candidates(&kms.formats, preferred, renderable) {
            let allocator = GbmAllocator::new(
                gbm.clone(),
                GbmBufferFlags::RENDERING
                    | GbmBufferFlags::SCANOUT
                    | if modifier == Modifier::Invalid {
                        GbmBufferFlags::LINEAR
                    } else {
                        GbmBufferFlags::empty()
                    },
            );
            let mut buffers = Self {
                chain: Swapchain::new(allocator, w.into(), h.into(), code, vec![modifier]),
                opaque,
                size: (w, h),
            };
            match buffers.test(kms, ModeChange::Enable(mode)) {
                Ok(()) => {
                    tracing::info!(?code, ?modifier, "primary buffers");
                    return Ok(buffers);
                }
                Err(e) => {
                    tracing::warn!(e = %format_args!("{e:#}"), ?code, ?modifier, "reject primary buffer format")
                }
            }
        }
        bail!("no renderable primary buffer passed atomic validation")
    }

    /// Let the kernel check one buffer of this chain together with the mode
    /// change it is meant for. Nothing reaches the panel. The allocator may
    /// pad the pitch. A refusal names it with the size for the log.
    pub fn test(&mut self, kms: &Kms, mode: ModeChange<Mode>) -> Result<()> {
        let (slot, _, plane) = self.acquire(kms)?;
        kms.commit(Changes { mode, color: None }, None, Some(&plane), true)
            .with_context(|| {
                let (w, h) = self.size;
                format!("{w}x{h} framebuffer with pitch {}", slot.stride())
            })?;
        Ok(())
    }

    pub fn acquire(&mut self, kms: &Kms) -> Result<(Slot<GbmBuffer>, Dmabuf, Plane)> {
        let slot = self.chain.acquire()?.context("no free scanout buffers")?;
        if slot.userdata().get::<GbmFramebuffer>().is_none() {
            let fb = framebuffer_from_bo(&kms.fd, &slot, self.opaque)?;
            slot.userdata().insert_if_missing(|| fb);
        }
        let fb = *slot.userdata().get::<GbmFramebuffer>().unwrap().as_ref();
        let dmabuf = slot.export()?;
        let (w, h) = self.size;
        let src = Rectangle::from_size((f64::from(w), f64::from(h)).into());
        Ok((
            slot,
            dmabuf,
            Plane {
                fb,
                src,
                size: self.size,
                fence: None,
            },
        ))
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    /// Continue with buffers of another mode size in the negotiated format.
    /// The chain forgets every old buffer. One that is on the panel or in
    /// flight stays alive in its transaction until a later frame replaces
    /// it. The scanout pool never has to hold two complete chains.
    pub fn resize(&mut self, size: (u16, u16)) {
        self.chain.resize(size.0.into(), size.1.into());
        self.size = size;
    }

    pub fn depth(&self) -> i32 {
        match self.chain.format() {
            Fourcc::Argb2101010 | Fourcc::Xrgb2101010 => 10,
            _ => 8,
        }
    }

    pub fn submitted(&mut self, slot: &Slot<GbmBuffer>) {
        self.chain.submitted(slot);
    }
    pub fn reset(&mut self) {
        self.chain.reset_buffer_ages();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_buffers_come_first_and_linear_ones_stay_available() {
        let set = |list: &[(Fourcc, Modifier)]| {
            FormatSet::from_iter(
                list.iter()
                    .map(|&(code, modifier)| Format { code, modifier }),
            )
        };
        let (afbc, linear) = (Modifier::from(AFBC), Modifier::Linear);
        let gpu = set(&[
            (Fourcc::Argb8888, linear),
            (Fourcc::Abgr8888, linear),
            (Fourcc::Argb8888, afbc),
            (Fourcc::Abgr8888, afbc),
            (Fourcc::Argb2101010, linear),
            (Fourcc::Argb2101010, afbc),
        ]);
        let eight = [Fourcc::Argb8888, Fourcc::Abgr8888, Fourcc::Xrgb8888];
        // The old driver knows one linear format.
        let old = set(&[(Fourcc::Xrgb8888, linear)]);
        assert_eq!(
            candidates(&old, &eight, &gpu),
            [(Fourcc::Argb8888, linear, true)]
        );
        // The new one reads compressed pixels in one order of channels.
        let new = set(&[
            (Fourcc::Xrgb8888, linear),
            (Fourcc::Xbgr8888, linear),
            (Fourcc::Xbgr8888, afbc),
            (Fourcc::Argb2101010, linear),
        ]);
        assert_eq!(
            candidates(&new, &eight, &gpu),
            [
                (Fourcc::Abgr8888, afbc, true),
                (Fourcc::Argb8888, linear, true),
                (Fourcc::Abgr8888, linear, true),
            ]
        );
        // Ten bits never fall back to compressed eight.
        let ten = [Fourcc::Argb2101010, Fourcc::Argb8888, Fourcc::Abgr8888];
        assert_eq!(
            candidates(&new, &ten, &gpu)[0],
            (Fourcc::Argb2101010, linear, false)
        );
        assert!(candidates(&new, &ten, &gpu).iter().all(|c| c.1 == linear));
    }

    #[test]
    fn only_accepted_requests_expect_an_event() {
        let event = Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT;
        assert_eq!(flags(&ModeChange::<u8>::Keep, false), event);
        for change in [
            ModeChange::Enable(60),
            ModeChange::Switch(120),
            ModeChange::Resize(120),
            ModeChange::Retrain(60),
            ModeChange::Disable,
        ] {
            // A link reset is a full modeset and must be allowed as one.
            assert_eq!(
                resets_link(&change),
                matches!(change, ModeChange::Retrain(_))
            );
            assert_eq!(flags(&change, false), event | Flags::ALLOW_MODESET);
            assert_eq!(
                flags(&change, true),
                Flags::TEST_ONLY | Flags::ALLOW_MODESET
            );
        }
        assert_eq!(flags(&ModeChange::<u8>::Keep, true), Flags::TEST_ONLY);
        assert!(!resets_link(&ModeChange::<u8>::Keep));
    }
}
