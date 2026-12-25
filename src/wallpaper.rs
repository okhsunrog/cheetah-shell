//! The picture behind Home and the cover: one of the drawn ones, or a file of
//! the user's. That is cut to the page, darkened where text stands and painted
//! into one texture. No copy of its pixels stays in memory.
use crate::{
    services::{Services, preferences},
    shell_ui::{Action, Preferences, Section, ShellUi, WallpaperPhoto, WallpaperUi},
};
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::Receiver,
    time::SystemTime,
};

pub const FILE: &str = "wallpaper";
/// Drawn ones in ui/wallpaper.slint.
const DRAWN: i32 = 4;
/// The newest ones that the page offers.
const PHOTOS: usize = 30;
const PREVIEW: (u32, u32) = (240, 384);
const LARGEST: u64 = 64 << 20;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Clone, Debug, PartialEq)]
enum Choice {
    Drawn(i32),
    Photo(PathBuf),
}

impl Choice {
    /// What is saved, and what the page calls it.
    fn parse(text: &str) -> Self {
        let text = text.trim_end_matches('\n');
        if text.starts_with('/') {
            return Self::Photo(text.into());
        }
        let number = text.parse().ok().filter(|n| (0..DRAWN).contains(n));
        Self::Drawn(number.unwrap_or(0))
    }

    fn print(&self) -> String {
        match self {
            Self::Drawn(n) => n.to_string(),
            Self::Photo(path) => path.to_string_lossy().into_owned(),
        }
    }
}

fn is_picture(path: &Path) -> bool {
    let kind = path.extension().and_then(|e| e.to_str());
    kind.is_some_and(|e| {
        ["jpg", "jpeg", "png", "webp"]
            .iter()
            .any(|known| e.eq_ignore_ascii_case(known))
    })
}

/// The newest pictures of a folder and of those in it.
fn newest(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut todo = vec![(root.to_owned(), 0)];
    while let Some((folder, depth)) = todo.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            // A path has to fit in a line of the settings.
            let Some(name) = path.to_str().filter(|p| preferences::valid_id(p)) else {
                continue;
            };
            let hidden = name.rsplit('/').next().is_some_and(|n| n.starts_with('.'));
            let Ok(info) = std::fs::metadata(&path) else {
                continue;
            };
            if info.is_dir() && !hidden && depth < 3 {
                todo.push((path, depth + 1));
            } else if info.is_file() && !hidden && is_picture(&path) && info.len() <= LARGEST {
                found.push((info.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.truncate(PHOTOS);
    found.into_iter().map(|(_, path)| path).collect()
}

/// Fills `size` and loses what does not fit.
fn load(path: &Path, size: (u32, u32)) -> Result<DynamicImage> {
    let info = path.metadata()?;
    ensure!(info.is_file() && info.len() <= LARGEST, "not a picture");
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let turned = decoder.orientation().context("orientation")?;
    let mut picture = DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(turned);
    Ok(picture.resize_to_fill(size.0, size.1, FilterType::Triangle))
}

/// Where text stands, from 0 at the top to 1: the date, the clock and the names
/// of applications down to `full`, and the way out of the cover below `low`. On
/// a page that lies the same text takes more of the height.
struct Text {
    full: f32,
    none: f32,
    low: f32,
}

impl Text {
    fn new(wide: bool) -> Self {
        let (full, none, low) = if wide {
            (0.6, 1.3, 0.8)
        } else {
            (0.4, 0.85, 0.9)
        };
        Self { full, none, low }
    }

    /// How much black goes over a row at `y`. Bright parts need more of it.
    fn shade(&self, y: f32, upper: f32, lower: f32) -> f32 {
        let above = ((self.none - y) / (self.none - self.full)).clamp(0., 1.);
        let below = ((y - self.low) / 0.1 + 1.).clamp(0., 1.);
        let black = |light: f32| 0.1 + 0.42 * light;
        0.08 + (above * black(upper)).max(below * black(lower))
    }
}

/// The brightest of some bands, from 0 to 1. One value for all of them: rows
/// that differ in what lies over them would show as stripes.
fn light(rows: &[Rgba8Pixel]) -> f32 {
    let bands = rows.chunks(rows.len().div_ceil(8).max(1)).map(|band| {
        let bright = |p: &Rgba8Pixel| 2 * u64::from(p.r) + 5 * u64::from(p.g) + u64::from(p.b);
        band.iter().map(bright).sum::<u64>() as f32 / (8 * 255 * band.len()) as f32
    });
    bands.fold(0., f32::max)
}

fn backdrop(path: &Path, size: (u32, u32)) -> Result<Pixels> {
    let picture = load(path, size)?.into_rgba8();
    let mut pixels = Pixels::clone_from_slice(picture.as_raw(), picture.width(), picture.height());
    drop(picture);
    let (width, height) = (pixels.width() as usize, pixels.height() as f32);
    let text = Text::new(size.0 > size.1);
    let all = pixels.make_mut_slice();
    let row = |y: f32| (y * height) as usize * width;
    let (upper, lower) = (light(&all[..row(text.full)]), light(&all[row(text.low)..]));
    for (y, row) in all.chunks_exact_mut(width).enumerate() {
        let keep = ((1. - text.shade(y as f32 / height, upper, lower)) * 256.) as u32;
        for p in row {
            let dim = |v: u8| ((u32::from(v) * keep) >> 8) as u8;
            *p = Rgba8Pixel {
                r: dim(p.r),
                g: dim(p.g),
                b: dim(p.b),
                a: 255,
            };
        }
    }
    Ok(pixels)
}

pub fn listen(ui: &WallpaperUi<'_>, actions: &Rc<RefCell<Vec<Action>>>) {
    let queue = actions.clone();
    ui.on_choose(move |choice| {
        queue
            .borrow_mut()
            .push(Action::Wallpaper(choice.to_string()));
    });
}

type Wanted = (PathBuf, (i32, i32));

#[derive(Default)]
pub struct Controller {
    choice: Option<Choice>,
    pending: Option<(Wanted, Receiver<Result<Pixels>>)>,
    /// What is on the screen, or could not be read.
    settled: Option<Wanted>,
    previews: Option<Receiver<Option<(PathBuf, Pixels)>>>,
    photos: Rc<VecModel<WallpaperPhoto>>,
    looking: bool,
}

impl Controller {
    pub fn choose(&mut self, choice: &str, services: &Services) {
        let choice = Choice::parse(choice);
        services.save(preferences::Edit::Wallpaper(choice.print()));
        self.choice = Some(choice);
        self.settled = None;
    }

    /// Whether something has to be painted again.
    pub fn update(&mut self, services: &Services, ui: &mut ShellUi, visible: bool) -> bool {
        let choice = self.choice.get_or_insert_with(|| {
            let file = preferences::config_file(FILE);
            let saved = file.and_then(|path| std::fs::read_to_string(path).ok());
            Choice::parse(&saved.unwrap_or_default())
        });
        let state = ui.bar.global::<WallpaperUi>();
        let mut dirty = false;
        let name = choice.print();
        if state.get_chosen() != name.as_str() {
            state.set_chosen(name.as_str().into());
            dirty = true;
        }
        match choice {
            Choice::Drawn(n) => {
                self.pending = None;
                dirty |= ui.draw_wallpaper(*n);
            }
            Choice::Photo(path) => {
                // The old one, or the first of the drawn ones, stays until then.
                let wanted = (path.clone(), (ui.atlas.pw, ui.atlas.ph));
                let asked = self.pending.as_ref().map(|(wanted, _)| wanted);
                if self.settled.as_ref() != Some(&wanted) && asked != Some(&wanted) {
                    let (path, (w, h)) = wanted.clone();
                    let job = move || backdrop(&path, (w.max(1) as u32, h.max(1) as u32));
                    let pixels = services
                        .request(|_| async move { tokio::task::spawn_blocking(job).await? });
                    self.pending = Some((wanted, pixels));
                }
            }
        }
        if let Some((wanted, reply)) = &self.pending
            && let Ok(result) = reply.try_recv()
        {
            match result {
                Ok(pixels) => ui.show_wallpaper(Image::from_rgba8(pixels)),
                Err(e) => {
                    // The file may be on a drive that comes back.
                    tracing::info!(e = %format_args!("{e:#}"), "wallpaper");
                    ui.draw_wallpaper(0);
                }
            }
            self.settled = Some(wanted.clone());
            self.pending = None;
            dirty = true;
        }
        dirty | self.offer(services, ui, visible)
    }

    /// The previews on the page, one after the other, only while it is open.
    fn offer(&mut self, services: &Services, ui: &ShellUi, visible: bool) -> bool {
        let state = ui.bar.global::<WallpaperUi>();
        let section = ui.bar.global::<Preferences>().get_section();
        let looking = visible && section == Section::Wallpaper;
        if looking != self.looking {
            self.looking = looking;
            self.photos.set_vec(Vec::new());
            self.previews = looking.then(|| {
                let (send, previews) = std::sync::mpsc::channel();
                let wake = services.waker();
                let root = std::env::var_os("HOME").map(|home| Path::new(&home).join("Pictures"));
                services.spawn(async move {
                    let read = move || {
                        for path in newest(&root.unwrap_or_default()) {
                            let Ok(preview) = load(&path, PREVIEW) else {
                                continue;
                            };
                            let preview = preview.into_rgba8();
                            let (w, h) = preview.dimensions();
                            let pixels = Pixels::clone_from_slice(preview.as_raw(), w, h);
                            // Nobody looks any more.
                            if send.send(Some((path, pixels))).is_err() {
                                return;
                            }
                            wake.ping();
                        }
                        let _ = send.send(None);
                        wake.ping();
                    };
                    let _ = tokio::task::spawn_blocking(read).await;
                });
                previews
            });
            state.set_photos(self.photos.clone().into());
            state.set_looking(looking);
            state.set_none(false);
            return looking;
        }
        let mut dirty = false;
        for preview in self.previews.iter().flat_map(Receiver::try_iter) {
            match preview {
                Some((path, pixels)) => self.photos.push(WallpaperPhoto {
                    path: path.to_string_lossy().as_ref().into(),
                    preview: Image::from_rgba8(pixels),
                }),
                None => {
                    state.set_looking(false);
                    state.set_none(self.photos.row_count() == 0);
                }
            }
            dirty = true;
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_choice_is_a_number_or_a_path_and_nonsense_is_the_first_one() {
        for text in ["2", "/home/me/Pictures/a b.jpg"] {
            assert_eq!(Choice::parse(&format!("{text}\n")).print(), text);
        }
        for text in ["", "7", "-1", "beach.jpg"] {
            assert_eq!(Choice::parse(text), Choice::Drawn(0));
        }
    }

    #[test]
    fn offers_the_newest_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("2026")).unwrap();
        std::fs::create_dir_all(root.join(".thumbnails")).unwrap();
        let now = SystemTime::now();
        for (i, name) in ["old.JPG", "2026/new.webp", "note.txt", ".thumbnails/x.png"]
            .iter()
            .enumerate()
        {
            let file = std::fs::File::create(root.join(name)).unwrap();
            file.set_modified(now + Duration::from_secs(i as u64))
                .unwrap();
        }
        assert_eq!(
            newest(root),
            ["2026/new.webp", "old.JPG"].map(|n| root.join(n))
        );
        assert!(newest(&root.join("missing")).is_empty());
    }

    #[test]
    fn a_picture_fills_the_page_and_leaves_text_readable() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wide.png");
        // White, with a red rim that a tall page cuts off.
        let mut wide = image::RgbImage::from_pixel(400, 100, image::Rgb([255; 3]));
        wide.put_pixel(0, 50, image::Rgb([255, 0, 0]));
        wide.save(&file).unwrap();
        let pixels = backdrop(&file, (50, 100)).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (50, 100));
        let row = |y: usize| pixels.as_slice()[y * 50];
        assert_eq!((row(50).r, row(50).a), (row(50).g, 255));
        // White text on this is 5 to 1, by the rule for small text.
        for y in [5, 20, 38, 95] {
            assert!(row(y).g < 118, "{y}: {}", row(y).g);
        }
        assert!(row(77).g > 200, "the picture itself stays bright");
        assert!(backdrop(&dir.path().join("gone.png"), (50, 100)).is_err());
        std::fs::write(&file, "not a picture").unwrap();
        assert!(backdrop(&file, (50, 100)).is_err());
    }
}
