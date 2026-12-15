//! CRTC color runs downstream of either GLES composition or a direct flip.
use crate::{display, shell_ui::ScreenPrefs};
use anyhow::{Result, ensure};
use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::drm::control::{Device, property},
};

type Lut<const N: usize> = [[u16; 4]; N];
type Matrix = [u64; 9];
const POINTS: usize = 17 * 17 * 17;

struct Profile {
    checksum: u32,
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
            checksum,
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

pub struct Blobs<'a>(&'a DrmDeviceFd, Vec<u64>);
impl<'a> Blobs<'a> {
    pub fn new(fd: &'a DrmDeviceFd) -> Self {
        Self(fd, vec![])
    }
}
impl Blobs<'_> {
    pub fn make<T>(&mut self, data: Option<&T>) -> Result<property::Value<'static>> {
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProfileId {
    Native,
    Natural,
    Adaptive,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color {
    pub profile: ProfileId,
    checksum: Option<u32>,
    transform: Option<Matrix>,
}

impl Color {
    pub fn new(p: &ScreenPrefs, hour: u32) -> Self {
        let warmth = if display::night(p, hour) { p.warmth } else { 0 };
        Self {
            profile: match p.profile {
                0 => ProfileId::Adaptive,
                2 => ProfileId::Native,
                _ => ProfileId::Natural,
            },
            checksum: None,
            transform: matrix(p, warmth),
        }
    }

    fn tables(self) -> (ProfileId, bool, Option<u32>) {
        (
            self.profile,
            self.profile != ProfileId::Natural && self.transform.is_some(),
            self.checksum,
        )
    }
}

fn encode(v: f64) -> f64 {
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}
fn decode(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn curve(f: fn(f64) -> f64) -> Lut<65> {
    std::array::from_fn(|i| {
        let v = (65535. * f(i as f64 / 64.)).round() as u16;
        [v, v, v, 0]
    })
}

// Adaptive's exported cube expects encoded SDR. When enabling linear CTM,
// compose the inverse transfer into its input grid once, retaining B-fast
// storage and the unit's output LUT. Leave the unadjusted export untouched.
fn linear_grid(cube: &Lut<POINTS>) -> Box<Lut<POINTS>> {
    let axis: [f64; 17] = std::array::from_fn(|i| encode(i as f64 / 16.) * 16.);
    (0..POINTS)
        .map(|i| {
            let mut base = 0;
            let mut weights = [(0., 0); 3];
            for (index, stride) in [289, 17, 1].into_iter().enumerate() {
                let at = axis[i / stride % 17];
                let cell = (at as usize).min(15);
                base += cell * stride;
                weights[index] = (at - cell as f64, stride);
            }
            // Tetrahedral interpolation through the four vertices of the cell.
            weights.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            std::array::from_fn(|c| {
                let mut j = base;
                let mut value = f64::from(cube[j][c]);
                for (weight, step) in weights {
                    value += weight * (f64::from(cube[j + step][c]) - f64::from(cube[j][c]));
                    j += step;
                }
                value.round() as u16
            })
        })
        .collect::<Box<[_]>>()
        .try_into()
        .unwrap()
}

#[derive(Default)]
pub struct Profiles {
    natural: Option<Profile>,
    adaptive: Option<Profile>,
    adjusted: Option<Box<Lut<POINTS>>>,
}

impl Profiles {
    /// Read and validate factory exports together during device acquisition.
    /// On seat reacquisition run this on a worker and keep using the old
    /// immutable tables until the new set arrives.
    pub fn load() -> Self {
        let load = |natural| {
            Profile::load(natural)
                .map_err(|error| tracing::warn!(%error,natural,"missing or invalid calibration"))
                .ok()
        };
        Self::prepare(load(true), load(false))
    }

    fn prepare(natural: Option<Profile>, adaptive: Option<Profile>) -> Self {
        let adjusted = adaptive.as_ref().map(|p| linear_grid(&p.cube));
        Self {
            natural,
            adaptive,
            adjusted,
        }
    }

    fn profile(&self, id: ProfileId) -> Option<&Profile> {
        match id {
            ProfileId::Natural => self.natural.as_ref(),
            ProfileId::Adaptive => self.adaptive.as_ref(),
            ProfileId::Native => None,
        }
    }

    pub fn resolve(&self, mut color: Color) -> Color {
        color.checksum = self.profile(color.profile).map(|p| p.checksum);
        if color.checksum.is_none() {
            color.profile = ProfileId::Native;
        }
        color
    }

    pub fn stage(
        &self,
        color: Color,
        previous: Option<Color>,
        blobs: &mut Blobs<'_>,
        mut add: impl FnMut(&str, property::Value<'static>) -> Result<()>,
    ) -> Result<()> {
        if previous.map(Color::tables) != Some(color.tables()) {
            let profile = self.profile(color.profile);
            let linear = color.tables().1;
            let input = linear.then(|| curve(decode));
            let output = (linear && profile.is_none()).then(|| curve(encode));
            let cube = profile.map(|p| {
                if linear {
                    self.adjusted.as_deref().expect("prepared adaptive grid")
                } else {
                    p.cube.as_ref()
                }
            });
            add(
                "DEGAMMA_LUT",
                blobs.make(
                    input
                        .as_ref()
                        .or_else(|| profile.and_then(|p| p.input.as_ref())),
                )?,
            )?;
            add(
                "GAMMA_LUT",
                blobs.make(output.as_ref().or_else(|| profile.map(|p| &p.output)))?,
            )?;
            add("GS_CGC_LUT", blobs.make(cube)?)?;
            // Neither v1 export contains a factory gamma matrix.
            add("GS_GAMMA_MATRIX", property::Value::Blob(0))?;
        }
        add("CTM", blobs.make(color.transform.as_ref())?)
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
    fn only_profiles_without_degamma_need_new_curves_for_adjustments() {
        for (profile, id) in [
            (0, ProfileId::Adaptive),
            (1, ProfileId::Natural),
            (2, ProfileId::Native),
            (3, ProfileId::Natural),
        ] {
            let mut p = display::parse(&format!("profile={profile}"));
            let base = Color::new(&p, 12);
            assert_eq!(base.tables(), (id, false, None));
            assert_eq!(base.transform, None);
            p.night = 1;
            let night = Color::new(&p, 12);
            assert!(night.transform.is_some());
            assert_eq!(night.tables(), (id, id != ProfileId::Natural, None));
            p.warmth = 10;
            assert_eq!(Color::new(&p, 12).tables(), night.tables());
        }
    }

    #[test]
    fn adaptive_grid_preserves_channel_order_and_endpoints() {
        let identity: Lut<POINTS> = std::array::from_fn(|i| {
            let sample = |n: usize| ((n % 17) as f64 * 65535. / 16.).round() as u16;
            [sample(i / 289), sample(i / 17), sample(i), 0]
        });
        let adjusted = linear_grid(&identity);
        assert_eq!(adjusted[0], [0; 4]);
        assert_eq!(adjusted[POINTS - 1], [65535, 65535, 65535, 0]);
        let encoded = curve(encode);
        for (index, node) in adjusted.iter().enumerate() {
            for (channel, stride) in [289, 17, 1].into_iter().enumerate() {
                let expected = encoded[4 * (index / stride % 17)][0];
                // The input vertices and the interpolated result are each
                // rounded to u16. Together they can differ by one code.
                assert!(node[channel].abs_diff(expected) <= 1);
            }
            assert_eq!(node[3], 0);
        }
        let input = curve(decode);
        assert_eq!(input[0], [0; 4]);
        assert_eq!(input[64], [65535, 65535, 65535, 0]);
        assert!(input.windows(2).all(|p| p[0][0] < p[1][0]));
    }

    #[test]
    fn replacement_calibration_has_a_distinct_transaction_key() {
        let prefs = display::parse("profile=0");
        let requested = Color::new(&prefs, 12);
        assert_eq!(
            Profiles::default().resolve(requested).profile,
            ProfileId::Native
        );
        let prepare = |value: u8| {
            let mut data = vec![0; 8 + 2 * (65 + 195 + POINTS * 3)];
            data[..7].copy_from_slice(b"GS201v1");
            data[10] = value;
            let checksum = data.iter().fold(2166136261u32, |h, &v| {
                (h ^ u32::from(v)).wrapping_mul(16777619)
            });
            data.extend(checksum.to_le_bytes());
            let set = Profiles::prepare(None, Some(Profile::decode(&data, false).unwrap()));
            assert!(set.adjusted.is_some());
            set.resolve(requested)
        };
        let old = prepare(1);
        assert_eq!(old.profile, ProfileId::Adaptive);
        assert_eq!(old, prepare(1));
        assert_ne!(old.tables(), prepare(2).tables());
    }

    #[test]
    fn reject_corrupt() {
        assert!(Profile::decode(&[], false).is_err());
        assert!(Profile::decode(&[0; 30010], true).is_err());
    }
}
