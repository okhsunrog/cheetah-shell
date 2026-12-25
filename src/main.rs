mod accessibility;
mod android;
mod applications;
mod backend;
mod battery;
mod bluetooth;
mod burst;
// Only the phone chooses its refresh rate.
#[cfg_attr(not(feature = "phone"), allow(dead_code))]
mod cadence;
mod capture;
mod dconf;
mod display;
#[cfg(feature = "phone")]
mod dqe;
#[cfg(feature = "phone")]
mod editor;
mod file_url;
#[cfg(feature = "phone")]
mod finger;
mod focus;
mod gesture;
mod haptics;
mod idle;
#[cfg(feature = "phone")]
mod kms;
mod media;
mod monitor;
mod notifications;
mod osk;
mod other_system;
mod panel;
#[cfg(feature = "phone")]
mod phone;
mod pin;
mod policy;
mod power_menu;
mod presentation;
mod pulse;
mod recents;
mod render;
mod scene;
mod scheduler;
mod screenshot;
mod sensor;
mod server;
mod services;
mod shell_ui;
mod sleep;
mod snapshot;
mod state;
mod status;
mod storage;
mod system;
mod text_size;
mod timeline;
mod torch;
#[cfg(feature = "phone")]
mod transaction;

mod input;
mod language;
mod launcher;
mod layout;
mod layout_transaction;
mod layouts;
mod lifecycle;
mod low_battery;
mod runtime;
mod session;
mod settings;
mod sheet;
#[cfg(test)]
mod touch_test;
#[cfg(feature = "phone")]
mod vulkan;
mod wallpaper;
mod wifi;
mod wm;
use anyhow::{Context, Result, ensure};
use capture::Capture;
use std::{ffi::OsString, path::PathBuf};

struct Options {
    forced_rotation: Option<panel::Rotation>,
    native: bool,
    test_mode: bool,
    playground: bool,
    record_input: Option<PathBuf>,
    fullscreen: bool,
    bench: bool,
    capture: Option<Capture>,
    command: Vec<OsString>,
}

impl Options {
    fn parse() -> Result<Self> {
        let mut args = std::env::args_os().skip(1).peekable();
        let forced_rotation = if args.peek().is_some_and(|s| s == "--rotation") {
            args.next();
            Some(
                match args.next().and_then(|v| v.into_string().ok()).as_deref() {
                    Some("0") => panel::Rotation::Upright,
                    Some("90") => panel::Rotation::Right,
                    Some("180") => panel::Rotation::Down,
                    Some("270") => panel::Rotation::Left,
                    _ => anyhow::bail!("--rotation requires 0, 90, 180 or 270 degrees clockwise"),
                },
            )
        } else {
            None
        };
        let test_mode = args.peek().is_some_and(|s| s == "--test-mode");
        let playground = test_mode || args.peek().is_some_and(|s| s == "--playground");
        if playground {
            args.next();
        }
        let record_input = if args.peek().is_some_and(|s| s == "--record-input") {
            ensure!(
                playground && !test_mode,
                "--record-input requires --playground"
            );
            args.next();
            Some(PathBuf::from(
                args.next().context("--record-input needs a new file")?,
            ))
        } else {
            None
        };
        let native = args.peek().is_some_and(|s| s == "--drm");
        ensure!(
            !(native && playground),
            "playground requires the nested backend"
        );
        if native {
            args.next();
        }
        let fullscreen = args.peek().is_some_and(|s| s == "--fullscreen");
        if fullscreen {
            args.next();
        }
        let bench = args.peek().is_some_and(|s| s == "--bench");
        if bench {
            args.next();
        }
        let capture = if args.peek().is_some_and(|s| s == "--check") {
            args.next();
            let dir = PathBuf::from(
                args.next()
                    .context("--check requires an artifact directory")?,
            );
            Some(Capture::new(&dir)?)
        } else {
            None
        };
        if args.peek().is_some_and(|s| s == "--") {
            args.next();
        }
        ensure!(
            !test_mode || (!bench && !fullscreen && capture.is_none()),
            "test mode uses its own output"
        );
        let command: Vec<OsString> = args.collect();

        Ok(Self {
            forced_rotation,
            native,
            test_mode,
            playground,
            record_input,
            fullscreen,
            bench,
            capture,
            command,
        })
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();
    runtime::Compositor::new(Options::parse()?)?.run()
}
