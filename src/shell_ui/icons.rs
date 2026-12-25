//! Icon lookup and decoding run off the compositor thread. Only pixels
//! cross the channel. The UI owns every cached Slint image.
use crate::services::Services;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::HashMap,
    path::Path,
    sync::mpsc::{Receiver, TryRecvError},
};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;
type Batch = Vec<(String, Pixels)>;

/// Of an icon theme or a file, at most 192 pixels on its longer side.
pub fn decode(name: &str) -> Option<Pixels> {
    let path = if Path::new(name).is_absolute() {
        name.into()
    } else {
        freedesktop_icons::lookup(name)
            .with_size(64)
            .with_cache()
            .find()?
    };
    let image = Image::load_from_path(&path).ok()?;
    // The largest icon is 42 logical pixels. Rasterize scalable icons once
    // with headroom for high density displays rather than at SVG source size.
    let size = image.size();
    let longest = size.width.max(size.height).max(1);
    let extent = |v: u32| (v.saturating_mul(192) / longest).max(1);
    i_slint_core::graphics::image_to_rgba8_with_target_size(
        &image,
        (extent(size.width), extent(size.height)).into(),
    )
}

#[derive(Default)]
pub(super) struct Icons {
    cache: HashMap<String, Image>,
    queued: Vec<String>,
    pending: Option<Receiver<Batch>>,
}

impl Icons {
    pub fn image(&mut self, name: &str) -> Image {
        if let Some(image) = self.cache.get(name) {
            return image.clone();
        }
        self.cache.insert(name.to_owned(), Image::default());
        self.queued.push(name.to_owned());
        Image::default()
    }

    pub fn poll(&mut self, services: &Services) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(loaded) => {
                    changed = !loaded.is_empty();
                    for (name, pixels) in loaded {
                        self.cache.insert(name, Image::from_rgba8(pixels));
                    }
                }
                Err(TryRecvError::Disconnected) => tracing::warn!("icon decoder stopped"),
                Err(TryRecvError::Empty) => return false,
            }
            self.pending = None;
        }
        if !self.queued.is_empty() {
            let names = self
                .queued
                .drain(..self.queued.len().min(32))
                .collect::<Vec<_>>();
            self.pending = Some(services.request(|_| async move {
                tokio::task::spawn_blocking(move || {
                    names
                        .into_iter()
                        .filter_map(|name| decode(&name).map(|p| (name, p)))
                        .collect::<Batch>()
                })
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(%e, "decode application icons");
                    Vec::new()
                })
            }));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    #[test]
    fn one_worker_request_per_icon_then_cached_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tile.svg");
        std::fs::write(&path, r#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="6"><rect width="12" height="6" fill="red"/></svg>"#).unwrap();
        let name = path.to_str().unwrap();
        let mut icons = Icons::default();
        for _ in 0..3 {
            assert_eq!(icons.image(name).size().width, 0);
        }
        assert_eq!(icons.queued.len(), 1);
        let mut events = EventLoop::try_new().unwrap();
        let services = Services::new(&events.handle()).unwrap();
        assert!(!icons.poll(&services));
        events
            .dispatch(
                std::time::Duration::from_secs(5),
                &mut crate::state::ShellState::new(false),
            )
            .unwrap();
        assert!(icons.poll(&services));
        let size = icons.image(name).size();
        assert_eq!((size.width, size.height), (192, 96));
        assert!(icons.queued.is_empty());
    }
}
