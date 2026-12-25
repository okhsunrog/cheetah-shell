//! The picture of a notification: pixels in the message, a file or an icon.
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{collections::HashMap, fmt};
use zbus::zvariant::{DeserializeValue, OwnedValue, Signature, Type};

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Width, height, bytes of a row, alpha, bits of a sample, channels, bytes.
type Raw = (i32, i32, i32, bool, i32, i32, Vec<u8>);

/// A card shows 52 dp of it.
const SIDE: u32 = 192;

/// The hints of a notification. The pixels go past `OwnedValue`, which would
/// take about a hundred bytes for each byte of theirs.
#[derive(Default)]
pub struct Hints {
    pub values: HashMap<String, OwnedValue>,
    pub picture: Option<Pixels>,
}

impl Type for Hints {
    const SIGNATURE: &'static Signature = <HashMap<String, OwnedValue>>::SIGNATURE;
}

impl<'de> Deserialize<'de> for Hints {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Pairs;
        impl<'de> Visitor<'de> for Pairs {
            type Value = Hints;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the hints of a notification")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Hints, A::Error> {
                let mut hints = Hints::default();
                while let Some(key) = map.next_key::<String>()? {
                    // The names of versions 1.2, 1.1 and 1.0.
                    if matches!(key.as_str(), "image-data" | "image_data" | "icon_data") {
                        let raw = map.next_value::<DeserializeValue<'de, Raw>>()?.0;
                        hints.picture = shrink(&raw).or(hints.picture);
                    } else {
                        hints.values.insert(key, map.next_value()?);
                    }
                }
                Ok(hints)
            }
        }
        deserializer.deserialize_map(Pairs)
    }
}

impl Hints {
    pub fn text(&self, key: &str) -> &str {
        self.values
            .get(key)
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or_default()
    }
    pub fn answer(&self, key: &str) -> Option<bool> {
        self.values.get(key).and_then(|v| bool::try_from(v).ok())
    }
    pub fn flag(&self, key: &str) -> bool {
        self.answer(key).unwrap_or(false)
    }
}

/// The picture with its longer side at most `SIDE`. An average over whole
/// pixels is enough for a thumbnail.
fn shrink((width, height, stride, alpha, bits, channels, data): &Raw) -> Option<Pixels> {
    let size = |n: i32| usize::try_from(n).ok().filter(|n| (1..=8192).contains(n));
    let (width, height) = (size(*width)?, size(*height)?);
    let (stride, channels) = (
        usize::try_from(*stride).ok()?,
        usize::try_from(*channels).ok()?,
    );
    if !matches!((channels, alpha), (3, false) | (4, _)) {
        return None;
    }
    let row = width * channels;
    if *bits != 8 || stride < row || data.len() < stride.checked_mul(height - 1)? + row {
        return None;
    }
    let step = width.max(height).div_ceil(SIDE as usize);
    let (w, h) = (width.div_ceil(step), height.div_ceil(step));
    let mut pixels = Pixels::new(w as u32, h as u32);
    for (i, out) in pixels.make_mut_slice().iter_mut().enumerate() {
        let (left, top) = (i % w * step, i / w * step);
        let (mut sum, mut opacity, mut count) = ([0u64; 3], 0u64, 0u64);
        for y in top..(top + step).min(height) {
            for x in left..(left + step).min(width) {
                let p = &data[y * stride + x * channels..][..channels];
                let a = if *alpha { u64::from(p[3]) } else { 255 };
                for (sum, value) in sum.iter_mut().zip(p) {
                    *sum += u64::from(*value) * a;
                }
                opacity += a;
                count += 1;
            }
        }
        let [r, g, b] = sum.map(|s| (s / opacity.max(1)) as u8);
        *out = Rgba8Pixel {
            r,
            g,
            b,
            a: (opacity / count.max(1)) as u8,
        };
    }
    Some(pixels)
}

/// The file or the icon that a hint names.
pub fn source(name: &str) -> Option<String> {
    let Some(path) = name.strip_prefix("file://") else {
        return (!name.is_empty()).then(|| name.to_owned());
    };
    // Behind the scheme a host may stand, which has no slash.
    let path = path.get(path.find('/')?..)?.as_bytes();
    let mut bytes = Vec::with_capacity(path.len());
    let mut at = 0;
    while at < path.len() {
        let code = path
            .get(at + 1..at + 3)
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match code.filter(|_| path[at] == b'%') {
            Some(byte) => {
                bytes.push(byte);
                at += 3;
            }
            None => {
                bytes.push(path[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(bytes).ok()
}

/// Reads and shrinks it, away from the event loop.
pub async fn load(source: String) -> Option<Pixels> {
    const LIMIT: u64 = 32 << 20;
    tokio::task::spawn_blocking(move || {
        let file = std::fs::metadata(&source);
        if file.is_ok_and(|f| !f.is_file() || f.len() > LIMIT) {
            return None;
        }
        crate::shell_ui::load_image(&source)
    })
    .await
    .ok()?
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{LE, Value, serialized::Context, to_bytes};

    #[test]
    fn pixels_in_the_hints_become_a_thumbnail_and_the_rest_stays() {
        // Three channels, a row longer than its pixels, red on the left.
        let (w, h, stride) = (400usize, 200usize, 1204usize);
        let mut data = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                data[y * stride + 3 * x] = if x < w / 2 { 255 } else { 0 };
            }
        }
        let raw: Raw = (w as i32, h as i32, stride as i32, false, 8, 3, data);
        let hints = HashMap::from([
            ("image-data", Value::from(raw)),
            ("urgency", Value::from(2u8)),
            ("category", Value::from("im.received")),
            ("suppress-sound", Value::from(true)),
        ]);
        let bytes = to_bytes(Context::new_dbus(LE, 0), &hints).unwrap();
        let (hints, _) = bytes.deserialize::<Hints>().unwrap();
        assert_eq!(hints.text("category"), "im.received");
        assert!(hints.flag("suppress-sound") && !hints.flag("transient"));
        assert_eq!(hints.values.len(), 3);
        let picture = hints.picture.unwrap();
        assert_eq!((picture.width(), picture.height()), (134, 67));
        let at = |x: usize| picture.as_slice()[x];
        assert_eq!((at(0).r, at(0).a), (255, 255));
        assert_eq!((at(133).r, at(133).a), (0, 255));
    }

    #[test]
    fn sizes_that_do_not_fit_the_bytes_give_no_picture() {
        let raw = |w, h, stride, bits, len| (w, h, stride, true, bits, 4, vec![7u8; len]);
        assert!(shrink(&raw(2, 2, 8, 8, 16)).is_some());
        for bad in [
            raw(2, 2, 8, 8, 15),
            raw(2, 2, 7, 8, 16),
            raw(2, 2, 8, 16, 16),
            raw(0, 2, 8, 8, 16),
            raw(-1, 2, 8, 8, 16),
            raw(i32::MAX, i32::MAX, i32::MAX, 8, 16),
        ] {
            assert!(shrink(&bad).is_none());
        }
    }

    #[test]
    fn a_fourth_channel_counts_only_as_opacity_if_it_is_one() {
        let pixel = |alpha, channels| shrink(&(1, 1, 4, alpha, 8, channels, vec![9, 8, 7, 100]));
        assert_eq!(pixel(true, 4).unwrap().as_slice()[0].a, 100);
        assert_eq!(pixel(false, 4).unwrap().as_slice()[0].a, 255);
        assert_eq!(pixel(false, 3).unwrap().as_slice()[0].r, 9);
        assert!(pixel(true, 3).is_none() && pixel(false, 5).is_none());
    }

    #[test]
    fn a_hint_names_a_file_or_an_icon() {
        for (hint, wanted) in [
            ("", None),
            ("mail-unread", Some("mail-unread")),
            ("/tmp/a.png", Some("/tmp/a.png")),
            ("file:///tmp/a%20%D0%B1.png", Some("/tmp/a б.png")),
            ("file://localhost/tmp/100%.png", Some("/tmp/100%.png")),
            ("file://nowhere", None),
        ] {
            assert_eq!(source(hint).as_deref(), wanted, "{hint}");
        }
    }
}
