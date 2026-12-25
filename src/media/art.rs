//! The picture of a track. It is read and scaled off the compositor thread, and
//! only for a card that is on the screen.
use crate::services::Services;
use anyhow::{Context, Result, ensure};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    io::{Cursor, Read},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
};

/// The largest is 60 dp at a scale of 4.
const SIDE: u32 = 256;
const LIMIT: u64 = 16 * 1024 * 1024;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Of a `file:` URL of this computer.
fn path(url: &str) -> Option<PathBuf> {
    let path = url.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    let mut bytes = path.bytes();
    let mut out = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let digit = |b: Option<u8>| char::from(b?).to_digit(16);
            (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
        } else {
            byte
        });
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(out));
    path.is_absolute().then_some(path)
}

fn load(url: &str) -> Result<Pixels> {
    let data = if url.starts_with("data:") {
        ensure!(url.len() as u64 <= LIMIT, "too large");
        let url = data_url::DataUrl::process(url).ok().context("data URL")?;
        url.decode_to_vec().ok().context("data URL")?.0
    } else {
        let path = path(url).context("not a file")?;
        let info = path.metadata()?;
        ensure!(info.is_file() && info.len() <= LIMIT, "not a picture");
        let mut data = Vec::with_capacity(info.len() as usize);
        std::fs::File::open(path)?
            .take(LIMIT)
            .read_to_end(&mut data)?;
        data
    };
    decode(&data)
}

fn decode(data: &[u8]) -> Result<Pixels> {
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut picture = reader.decode()?;
    if picture.width().max(picture.height()) > SIDE {
        picture = picture.thumbnail(SIDE, SIDE);
    }
    let picture = picture.into_rgba8();
    Ok(Pixels::clone_from_slice(
        picture.as_raw(),
        picture.width(),
        picture.height(),
    ))
}

#[derive(Default)]
pub(super) struct Art {
    url: String,
    picture: Option<Image>,
    pending: Option<Receiver<Result<Pixels>>>,
}

impl Art {
    /// The last one stays until the next is there. Returns whether another one
    /// is to be shown.
    pub fn follow(&mut self, url: &str, services: &Services) -> bool {
        if self.url != url {
            url.clone_into(&mut self.url);
            let known = ["file:", "data:"].iter().any(|p| url.starts_with(p));
            // The shell does not fetch pictures from the network.
            self.pending = known.then(|| {
                let url = url.to_owned();
                services.request(|_| async move {
                    tokio::task::spawn_blocking(move || load(&url)).await?
                })
            });
            return !known && self.picture.take().is_some();
        }
        let result = match self.pending.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return false,
            Some(Err(TryRecvError::Disconnected)) => Err(anyhow::anyhow!("stopped")),
            Some(Ok(result)) => result,
        };
        self.pending = None;
        let old = self.picture.take();
        match result {
            Ok(pixels) => self.picture = Some(Image::from_rgba8(pixels)),
            Err(e) => tracing::debug!(e = %format_args!("{e:#}"), "no cover art"),
        }
        old.is_some() || self.picture.is_some()
    }

    pub fn picture(&self) -> Option<&Image> {
        self.picture.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, width, height);
        encoder.set_color(png::ColorType::Rgb);
        let pixels = [200, 100, 50].repeat((width * height) as usize);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        data
    }

    #[test]
    fn file_urls_name_files_of_this_computer() {
        let file = |url| path(url).map(|p| p.to_str().unwrap().to_owned());
        assert_eq!(file("file:///tmp/a%20b.png").unwrap(), "/tmp/a b.png");
        assert_eq!(file("file://localhost/a.png").unwrap(), "/a.png");
        assert_eq!(file("file:///%D1%8F.png").unwrap(), "/я.png");
        for wrong in [
            "file://host/a.png",
            "file:///a%2",
            "file:///a%zz",
            "file:a.png",
            "https://example.org/a.png",
            "",
        ] {
            assert_eq!(file(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn pictures_come_from_files_and_urls_and_are_made_small() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a cover.png");
        std::fs::write(&file, png(1024, 512)).unwrap();
        let url = format!("file://{}", file.to_str().unwrap().replace(' ', "%20"));
        let picture = load(&url).unwrap();
        assert_eq!((picture.width(), picture.height()), (SIDE, SIDE / 2));
        let middle = picture.as_slice()[1000];
        assert_eq!(
            (middle.r, middle.g, middle.b, middle.a),
            (200, 100, 50, 255)
        );
        // One pixel, in base64.
        let url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let picture = load(url).unwrap();
        assert_eq!((picture.width(), picture.height()), (1, 1));
        for wrong in [
            format!("file://{}", dir.path().display()),
            "file:///dev/zero".into(),
            "data:image/png;base64,AAAA".into(),
            "file:///no/such/file.png".into(),
        ] {
            assert!(load(&wrong).is_err(), "{wrong}");
        }
    }
}
