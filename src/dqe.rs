//! CRTC color runs downstream of either GLES composition or a direct flip.
use crate::{display, shell_ui::ScreenPrefs};
use anyhow::{Context, Result, ensure};
use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::drm::control::{AtomicCommitFlags, Device, atomic::AtomicModeReq, crtc, property},
};

type Lut<const N: usize> = [[u16; 4]; N];
type Matrix = [u64; 9];
const POINTS: usize = 17 * 17 * 17;

struct Profile {
    input: Option<Lut<65>>,
    output: Lut<65>,
    cube: Box<Lut<POINTS>>,
}

impl Profile {
    fn decode(bytes: &[u8], natural: bool) -> Result<Self> {
        ensure!(
            bytes.len() == 8 + 2 * (65 + 195 + POINTS * 3) + 4,
            "wrong profile length"
        );
        let (data, tail) = bytes.split_at(bytes.len() - 4);
        let checksum = data
            .iter()
            .fold(2166136261u32, |h, &v| (h ^ v as u32).wrapping_mul(16777619));
        ensure!(
            checksum.to_le_bytes() == tail && &data[..7] == b"GS201v1" && data[7] == natural as u8,
            "invalid calibration"
        );
        let samples = data[8..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b) as u32);
        ensure!(samples.clone().all(|v| v <= 4096), "invalid LUT value");
        let mut words = samples.map(|v| ((v * 65535 + 2048) / 4096) as u16);
        let input = std::array::from_fn(|_| {
            let v = words.next().unwrap();
            [v, v, v, 0]
        });
        let mut rgb = || {
            [
                words.next().unwrap(),
                words.next().unwrap(),
                words.next().unwrap(),
                0,
            ]
        };
        let output = std::array::from_fn(|_| rgb());
        let cube = (0..POINTS)
            .map(|_| rgb())
            .collect::<Box<[_]>>()
            .try_into()
            .unwrap();
        Ok(Self {
            input: natural.then_some(input),
            output,
            cube,
        })
    }

    fn load(natural: bool) -> Result<Self> {
        let name = if natural { "natural" } else { "adaptive" };
        let data = std::fs::read(format!("/var/lib/cheetah-color/{name}.bin"))?;
        Self::decode(&data, natural)
    }
}

fn fixed(v: f64) -> u64 {
    let magnitude = (v.abs().min(1.999) * 4294967296.).round() as u64;
    magnitude | (u64::from(v < 0.) << 63)
}

// Relative channel gains. The Kelvin label is a target, not a measured white point.
fn gains(k: i32, night: f64) -> [f64; 3] {
    let t = (k as f64 - 6500.) / 3000.;
    let warm = (-t).max(0.);
    let cool = t.max(0.);
    [
        1. - 0.22 * cool,
        (1. - 0.22 * warm - 0.09 * cool) * (1. - 0.24 * night),
        (1. - 0.48 * warm) * (1. - 0.56 * night),
    ]
}

fn matrix(p: &ScreenPrefs, warmth: i32) -> Option<Matrix> {
    let sat = if p.profile == 3 {
        p.saturation as f64 / 100.
    } else {
        1.
    };
    let k = if p.profile == 3 { p.kelvin } else { 6500 };
    if sat == 1. && k == 6500 && warmth == 0 && p.correction == 0 {
        return None;
    }
    let gains = gains(k, warmth as f64 / 100.);
    let luma = [0.2126, 0.7152, 0.0722];
    let mut m = [[0.; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for j in 0..3 {
            row[j] = if p.correction == 1 {
                luma[j]
            } else {
                luma[j] * (1. - sat) + if i == j { sat } else { 0. }
            };
        }
    }
    // Move some of the contrast along the confused axis into the third
    // channel. Preserve the grey axis. These are adjustable display aids.
    if let Some((a, b, c)) = match p.correction {
        2 => Some((0, 1, 2)),
        3 => Some((1, 0, 2)),
        4 => Some((2, 1, 0)),
        _ => None,
    } {
        let (first, second) = (m[a], m[b]);
        for ((channel, x), y) in m[c].iter_mut().zip(first).zip(second) {
            *channel += 0.55 * (x - y);
        }
    }
    Some(std::array::from_fn(|i| {
        fixed(m[i / 3][i % 3] * gains[i / 3])
    }))
}

struct Blobs<'a>(&'a DrmDeviceFd, Vec<u64>);
impl Blobs<'_> {
    fn make<T>(&mut self, data: Option<&T>) -> Result<property::Value<'static>> {
        let Some(data) = data else {
            return Ok(property::Value::Blob(0));
        };
        let blob = self.0.create_property_blob(data)?;
        if let property::Value::Blob(id) = blob {
            self.1.push(id);
        }
        Ok(blob)
    }
}
impl Drop for Blobs<'_> {
    fn drop(&mut self) {
        for id in self.1.drain(..) {
            let _ = self.0.destroy_property_blob(id);
        }
    }
}

#[derive(Default)]
pub struct Pipeline {
    applied: Option<(i32, Option<Matrix>)>,
    pub calibrated: bool,
    failed: bool,
}
impl Pipeline {
    pub fn invalidate(&mut self) {
        self.applied = None;
    }
    pub fn update(&mut self, fd: &DrmDeviceFd, crtc: crtc::Handle, p: &ScreenPrefs, hour: u32) {
        let warmth = if display::night(p, hour) { p.warmth } else { 0 };
        let key = (p.profile, matrix(p, warmth));
        if self.applied == Some(key) {
            return;
        }
        let reload = self.applied.is_none_or(|old| old.0 != p.profile) || self.failed;
        match self.commit(fd, crtc, key, reload) {
            Ok(()) => {
                self.failed = false;
                tracing::info!(
                    profile = p.profile,
                    warmth,
                    calibrated = self.calibrated,
                    "DQE applied"
                );
            }
            Err(e) => {
                self.failed = true;
                self.calibrated = false;
                tracing::warn!(%e,"DQE update failed");
            }
        }
        self.applied = Some(key);
    }
    fn commit(
        &mut self,
        fd: &DrmDeviceFd,
        crtc: crtc::Handle,
        (mode, transform): (i32, Option<Matrix>),
        reload: bool,
    ) -> Result<()> {
        let props = fd.get_properties(crtc)?;
        let mut handles = std::collections::HashMap::new();
        for (h, _) in &props {
            let info = fd.get_property(*h)?;
            handles.insert(info.name().to_string_lossy().to_string(), *h);
        }
        let mut req = AtomicModeReq::new();
        let mut add = |name: &str, value| -> Result<()> {
            req.add_property(
                crtc,
                *handles
                    .get(name)
                    .with_context(|| format!("missing {name}"))?,
                value,
            );
            Ok(())
        };
        let mut blobs = Blobs(fd, vec![]);
        if reload {
            let profile = if mode == 2 {
                None
            } else {
                Profile::load(mode != 0)
                    .map_err(|e| tracing::warn!(%e,"no valid calibration, using panel native"))
                    .ok()
            };
            self.calibrated = profile.is_some();
            add(
                "DEGAMMA_LUT",
                blobs.make(profile.as_ref().and_then(|p| p.input.as_ref()))?,
            )?;
            add(
                "GAMMA_LUT",
                blobs.make(profile.as_ref().map(|p| &p.output))?,
            )?;
            add(
                "GS_CGC_LUT",
                blobs.make(profile.as_ref().map(|p| p.cube.as_ref()))?,
            )?;
            add("CTM", property::Value::Blob(0))?;
        }
        add("GS_GAMMA_MATRIX", blobs.make(transform.as_ref())?)?;
        fd.atomic_commit(AtomicCommitFlags::empty(), req)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gains_and_sign() {
        assert_eq!(fixed(-0.5), 0x8000000080000000);
        let p = display::parse("");
        assert_eq!(matrix(&p, 0), None);
        let m = matrix(&p, 100).unwrap();
        assert!(m[0] > m[4] && m[4] > m[8]);
        assert_eq!(m[0], 1 << 32);
    }
    #[test]
    fn reject_corrupt() {
        assert!(Profile::decode(&[], false).is_err());
        assert!(Profile::decode(&[0; 30010], true).is_err());
    }
}
