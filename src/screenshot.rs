//! A picture of the screen with Power and Volume down, into the user's folder
//! (docs/0026-media.md#screenshots). The compositor only copies the pixels of one
//! frame. Everything else happens on other threads.
use crate::services::Services;
use anyhow::{Context, Result, ensure};
use futures_lite::StreamExt as _;
use smithay::{
    reexports::calloop::ping::Ping,
    utils::{Physical, Point, Size, Transform},
};
use std::{
    collections::HashMap,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zbus::zvariant::Value;

/// The screen lights up for a moment when a picture was taken.
#[derive(Default)]
pub struct Flash(Option<(Instant, f64)>);

impl Flash {
    const TIME: Duration = Duration::from_millis(280);

    pub fn start(&mut self, now: Instant) {
        self.0 = Some((now, 1.));
    }

    pub fn tick(&mut self, now: Instant) {
        self.0 = self.0.and_then(|(start, _)| {
            let passed = now.saturating_duration_since(start).as_secs_f64();
            let left = 1. - passed / Self::TIME.as_secs_f64();
            (left > 0.).then_some((start, left))
        });
    }

    pub fn on(&self) -> bool {
        self.0.is_some()
    }

    /// How much white is over the screen, not enough to dazzle at night.
    pub fn white(&self) -> f32 {
        self.0.map_or(0., |(_, left)| 0.45 * left * left) as f32
    }
}

/// What the notification says, in the language of the shell.
#[derive(Clone)]
pub struct Words {
    pub app: String,
    pub saved: String,
    pub failed: String,
    pub open: String,
    pub delete: String,
}

/// RGBA pixels of a frame, wherever they still are.
pub enum Pixels {
    Here(Vec<u8>),
    #[cfg(feature = "phone")]
    Gpu(crate::vulkan::Readback),
}

pub struct Shot {
    pub pixels: Pixels,
    /// Of the buffer that was drawn.
    pub size: Size<i32, Physical>,
    /// From the way the user holds the phone to that buffer.
    pub transform: Transform,
}

struct Picture {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// Turns the pixels as the user has seen them.
fn upright(rgba: &[u8], size: Size<i32, Physical>, transform: Transform) -> Result<Picture> {
    ensure!(
        size.w > 0 && size.h > 0 && rgba.len() == size.w as usize * size.h as usize * 4,
        "{} bytes for {size:?}",
        rgba.len()
    );
    let back = transform.invert();
    let turned = back.transform_size(size);
    // Where a pixel goes depends linearly on where it was.
    let place = |x: i32, y: i32| {
        let middle = Point::<f64, Physical>::from((f64::from(x) + 0.5, f64::from(y) + 0.5));
        let at = back.transform_point_in(middle, &size.to_f64());
        (at.y as isize) * turned.w as isize + at.x as isize
    };
    let start = place(0, 0);
    let right = if size.w > 1 { place(1, 0) - start } else { 0 };
    let down = if size.h > 1 { place(0, 1) - start } else { 0 };
    let mut rgb = vec![0; rgba.len() / 4 * 3];
    for (y, row) in rgba.chunks_exact(size.w as usize * 4).enumerate() {
        let mut at = start + y as isize * down;
        for pixel in row.as_chunks::<4>().0 {
            let to = at as usize * 3;
            rgb[to..to + 3].copy_from_slice(&pixel[..3]);
            at += right;
        }
    }
    Ok(Picture {
        width: turned.w as u32,
        height: turned.h as u32,
        rgb,
    })
}

/// The folder for pictures of the user, from the text of user-dirs.dirs.
fn pictures(dirs: &str, home: &Path) -> PathBuf {
    dirs.lines()
        .filter_map(|line| {
            let value = line.trim().strip_prefix("XDG_PICTURES_DIR=")?;
            let value = value.trim().trim_matches('"');
            match value.strip_prefix("$HOME") {
                Some(rest) => Some(home.join(rest.trim_matches('/'))),
                None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
            }
        })
        .next_back()
        .unwrap_or_else(|| home.join("Pictures"))
}

fn folder() -> Result<PathBuf> {
    let absolute = |name: &str| {
        let path = std::env::var_os(name).map(PathBuf::from);
        path.filter(|p| p.is_absolute())
    };
    let home = absolute("HOME").context("no home directory")?;
    let config = absolute("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    Ok(pictures(&dirs, &home).join("Screenshots"))
}

/// A new file, whose name is `name` or that with a number.
fn create(folder: &Path, name: &str) -> Result<(PathBuf, std::fs::File)> {
    std::fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
    for n in 1..100 {
        let path = folder.join(match n {
            1 => format!("{name}.png"),
            n => format!("{name}-{n}.png"),
        });
        match std::fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
        }
    }
    anyhow::bail!("too many pictures at once")
}

impl Picture {
    fn save(&self, folder: &Path, name: &str) -> Result<PathBuf> {
        let (path, file) = create(folder, name)?;
        let write = || -> Result<()> {
            let file = std::io::BufWriter::new(file);
            let mut png = png::Encoder::new(file, self.width, self.height);
            png.set_color(png::ColorType::Rgb);
            png.set_depth(png::BitDepth::Eight);
            png.set_compression(png::Compression::Fast);
            let mut png = png.write_header()?;
            png.write_image_data(&self.rgb)?;
            Ok(png.finish()?)
        };
        write()
            .inspect_err(|_| drop(std::fs::remove_file(&path)))
            .with_context(|| format!("write {}", path.display()))?;
        Ok(path)
    }

    /// The `image-data` hint of a notification: width, height, bytes in a row,
    /// alpha, bits of a sample, samples of a pixel, the bytes.
    fn small(self) -> Option<Hint> {
        const SIDE: u32 = 256;
        let picture = image::RgbImage::from_raw(self.width, self.height, self.rgb)?;
        let longest = picture.width().max(picture.height());
        let fit = |v: u32| (v * SIDE.min(longest) / longest).max(1);
        let (w, h) = (fit(picture.width()), fit(picture.height()));
        let small = image::imageops::thumbnail(&picture, w, h);
        let (w, h) = (w as i32, h as i32);
        Some((w, h, w * 3, false, 8, 3, small.into_raw()))
    }
}

type Hint = (i32, i32, i32, bool, i32, i32, Vec<u8>);

struct Saved {
    path: PathBuf,
    hint: Option<Hint>,
    /// That open pictures, the best one first.
    apps: Vec<String>,
}

impl Shot {
    fn save(self, folder: &Path, name: &str) -> Result<Saved> {
        let pixels = match self.pixels {
            Pixels::Here(pixels) => pixels,
            #[cfg(feature = "phone")]
            Pixels::Gpu(readback) => readback.finish()?,
        };
        let picture = upright(&pixels, self.size, self.transform)?;
        drop(pixels);
        let path = picture.save(folder, name)?;
        Ok(Saved {
            path,
            hint: picture.small(),
            apps: crate::launcher::default_apps("image/png"),
        })
    }
}

/// A picture that the user wants to see, and the applications for that.
pub struct Open {
    pub path: PathBuf,
    pub apps: Vec<String>,
}

type Outcome = (Result<Saved>, Words);

pub struct Screenshots {
    tell: Option<UnboundedSender<Outcome>>,
    opens: Receiver<Open>,
}

impl Screenshots {
    /// Without `notify` nobody hears of them: the notifications of a nested
    /// shell would go to its host.
    pub fn new(services: &Services, notify: bool) -> Self {
        let (open, opens) = channel();
        let tell = notify.then(|| {
            let (tell, outcomes) = unbounded_channel();
            let wake = services.waker();
            services.spawn(async move {
                if let Err(e) = notifications(outcomes, open, wake).await {
                    tracing::warn!(%e, "notifications about screenshots");
                }
            });
            tell
        });
        Self { tell, opens }
    }

    pub fn save(&self, shot: Shot, words: Words, services: &Services) {
        let name = chrono::Local::now().format("Screenshot_%Y%m%d-%H%M%S");
        let name = name.to_string();
        let tell = self.tell.clone();
        services.spawn(async move {
            let save = move || shot.save(&folder()?, &name);
            let result = match tokio::task::spawn_blocking(save).await {
                Ok(result) => result,
                Err(e) => Err(e.into()),
            };
            match &result {
                Ok(saved) => tracing::info!(path = %saved.path.display(), "screenshot"),
                Err(e) => tracing::warn!(e = %format_args!("{e:#}"), "no screenshot"),
            }
            if let Some(tell) = tell {
                let _ = tell.send((result, words));
            }
        });
    }

    /// What was chosen in a notification since the last call.
    pub fn opens(&self) -> impl Iterator<Item = Open> + '_ {
        self.opens.try_iter()
    }
}

const DELETE: &str = "delete";

/// Tells of each picture over the bus, like any other program, and does what
/// the user chooses.
async fn notifications(
    mut outcomes: UnboundedReceiver<Outcome>,
    open: Sender<Open>,
    wake: Ping,
) -> zbus::Result<()> {
    const BUS: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    let mut next = outcomes.recv().await;
    let bus = zbus::Connection::session().await?;
    let server = zbus::Proxy::new(&bus, BUS, PATH, BUS).await?;
    // One stream for all signals: a choice comes before the end of its
    // notification.
    let mut signals = server.receive_all_signals().await?;
    let mut shown = HashMap::<u32, Saved>::new();
    while let Some((result, words)) = next.take() {
        let saved = result.map_err(|e| format!("{e:#}"));
        let told = server.call("Notify", &message(&saved, &words)).await;
        match (told, saved) {
            (Ok(id), Ok(saved)) => drop(shown.insert(id, saved)),
            (Ok(_), Err(_)) => {}
            (Err(e), _) => tracing::warn!(%e, "notification about a screenshot"),
        }
        next = loop {
            tokio::select! {
                outcome = outcomes.recv() => break outcome,
                Some(signal) = signals.next() => {
                    let body = signal.body();
                    match signal.header().member().map(|m| m.as_str()) {
                        Some("ActionInvoked") => {
                            let (id, key): (u32, String) = body.deserialize()?;
                            let Some(saved) = shown.get(&id) else {
                                continue;
                            };
                            let path = saved.path.clone();
                            if key != DELETE {
                                let apps = saved.apps.clone();
                                let _ = open.send(Open { path, apps });
                                wake.ping();
                            } else if let Err(e) = tokio::fs::remove_file(&path).await {
                                tracing::warn!(%e, path = %path.display(), "delete a screenshot");
                            }
                        }
                        Some("NotificationClosed") => {
                            let (id, _): (u32, u32) = body.deserialize()?;
                            shown.remove(&id);
                        }
                        _ => {}
                    }
                }
            }
        };
    }
    Ok(())
}

type Message<'a> = (
    &'a str,
    u32,
    &'a str,
    &'a str,
    String,
    Vec<&'a str>,
    HashMap<&'a str, Value<'a>>,
    i32,
);

fn message<'a>(saved: &'a Result<Saved, String>, words: &'a Words) -> Message<'a> {
    // The flash has said it already.
    let mut hints = HashMap::from([("suppress-sound", Value::from(true))]);
    let mut actions = Vec::new();
    let (title, body) = match saved {
        Ok(saved) => {
            if !saved.apps.is_empty() {
                actions.extend(["default", &words.open, "open", &words.open]);
            }
            actions.extend([DELETE, &words.delete]);
            if let Some(hint) = &saved.hint {
                hints.insert("image-data", Value::from(hint.clone()));
            }
            let name = saved.path.file_name().unwrap_or_default();
            (&words.saved, name.to_string_lossy().into_owned())
        }
        Err(e) => (&words.failed, e.clone()),
    };
    (&words.app, 0, "", title, body, actions, hints, -1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(width: i32, height: i32) -> (Vec<u8>, Size<i32, Physical>) {
        let pixels = (0..width * height).flat_map(|i| [i as u8, 0, 7, 0]);
        (pixels.collect(), (width, height).into())
    }

    #[test]
    fn a_picture_stands_as_the_user_has_seen_it() {
        // The buffer: 0 1
        //             2 3
        //             4 5
        let (pixels, size) = gray(2, 3);
        for (transform, width, expected) in [
            (Transform::Normal, 2, [0, 1, 2, 3, 4, 5]),
            // GLES draws a window upside down.
            (Transform::Flipped180, 2, [4, 5, 2, 3, 0, 1]),
            (Transform::_180, 2, [5, 4, 3, 2, 1, 0]),
        ] {
            let picture = upright(&pixels, size, transform).unwrap();
            assert_eq!((picture.width, picture.height), (width, 6 / width));
            let seen: Vec<_> = picture.rgb.chunks(3).map(|p| p[0]).collect();
            assert_eq!(seen, expected, "{transform:?}");
            assert!(picture.rgb.chunks(3).all(|p| p[1..] == [0, 7]));
        }
        assert!(upright(&pixels[4..], size, Transform::Normal).is_err());
        assert!(upright(&[], (0, 3).into(), Transform::Normal).is_err());
    }

    /// The finger knows where a pixel of the panel is on the turned phone.
    #[test]
    fn a_turned_picture_agrees_with_the_touches() {
        use crate::panel::Rotation;
        let (pixels, size) = gray(5, 9);
        for rotation in [Rotation::Right, Rotation::Down, Rotation::Left] {
            let touch = rotation.transform();
            let picture = upright(&pixels, size, touch.invert()).unwrap();
            let turned = touch.transform_size(size);
            let shape = (picture.width as i32, picture.height as i32);
            assert_eq!(shape, (turned.w, turned.h));
            for (x, y) in [(0, 0), (4, 0), (1, 7), (4, 8)] {
                let part = (
                    (f64::from(x) + 0.5) / f64::from(size.w),
                    (f64::from(y) + 0.5) / f64::from(size.h),
                );
                let at = touch.transform_point_in(
                    Point::<f64, smithay::utils::Logical>::from(part),
                    &(1., 1.).into(),
                );
                let column = (at.x * f64::from(turned.w)) as usize;
                let row = (at.y * f64::from(turned.h)) as usize;
                let seen = picture.rgb[(row * turned.w as usize + column) * 3];
                assert_eq!(i32::from(seen), y * size.w + x, "{rotation:?} {x} {y}");
            }
        }
    }

    #[test]
    fn a_flash_fades_and_ends() {
        let now = Instant::now();
        let mut flash = Flash::default();
        assert!(!flash.on() && flash.white() == 0.);
        flash.start(now);
        let first = flash.white();
        flash.tick(now + Flash::TIME / 2);
        assert!(flash.on() && flash.white() > 0. && flash.white() < first);
        flash.tick(now + Flash::TIME);
        assert!(!flash.on() && flash.white() == 0.);
    }

    #[test]
    fn the_folder_is_the_one_for_pictures() {
        let home = Path::new("/home/me");
        for (dirs, folder) in [
            ("", "/home/me/Pictures"),
            (
                "XDG_PICTURES_DIR=\"$HOME/Изображения\"\n",
                "/home/me/Изображения",
            ),
            (
                "# x\n XDG_PICTURES_DIR=\"/data/p\"\nXDG_MUSIC_DIR=\"/m\"",
                "/data/p",
            ),
            ("XDG_PICTURES_DIR=\"$HOME/\"", "/home/me"),
            ("XDG_PICTURES_DIR=\"pictures\"", "/home/me/Pictures"),
        ] {
            assert_eq!(pictures(dirs, home), Path::new(folder), "{dirs}");
        }
    }

    #[test]
    fn two_pictures_of_one_second_have_two_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Pictures/Screenshots");
        let shot = || {
            let (pixels, size) = gray(300, 600);
            Shot {
                pixels: Pixels::Here(pixels),
                size,
                transform: Transform::_90,
            }
        };
        let first = shot().save(&folder, "now").unwrap();
        let second = shot().save(&folder, "now").unwrap();
        assert_eq!(first.path, folder.join("now.png"));
        assert_eq!(second.path, folder.join("now-2.png"));
        let file = image::open(&first.path).unwrap();
        assert_eq!((file.width(), file.height()), (600, 300));
        let (w, h, row, alpha, bits, samples, data) = first.hint.unwrap();
        assert_eq!((w, h, row), (256, 128, 768));
        assert_eq!((alpha, bits, samples), (false, 8, 3));
        assert_eq!(data.len(), 768 * 128);
        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "").unwrap();
        assert!(shot().save(&blocked, "now").is_err());
    }

    #[test]
    fn a_notification_offers_only_what_is_possible() {
        let words = Words {
            app: "App".into(),
            saved: "Saved".into(),
            failed: "Failed".into(),
            open: "Open".into(),
            delete: "Delete".into(),
        };
        let saved = |apps: &[&str]| {
            Ok(Saved {
                path: "/p/a.png".into(),
                hint: Some((1, 1, 3, false, 8, 3, vec![1, 2, 3])),
                apps: apps.iter().map(|a| a.to_string()).collect(),
            })
        };
        let with = saved(&["viewer"]);
        let (app, _, _, title, body, actions, hints, _) = message(&with, &words);
        assert_eq!((app, title, &*body), ("App", "Saved", "a.png"));
        assert_eq!(
            actions,
            ["default", "Open", "open", "Open", "delete", "Delete"]
        );
        assert_eq!(
            hints["image-data"].value_signature().to_string(),
            "(iiibiiay)"
        );
        assert_eq!(message(&saved(&[]), &words).5, ["delete", "Delete"]);
        let error = Err("disk full".into());
        let failed = message(&error, &words);
        assert_eq!((failed.3, &*failed.4), ("Failed", "disk full"));
        assert!(failed.5.is_empty());
    }
}
