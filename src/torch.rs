//! The camera's lamp as a light: an LED of the kernel whose name ends in
//! `:torch`. Whoever holds the camera has it through the same driver.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn find(root: &Path) -> Option<PathBuf> {
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .find(|e| e.file_name().as_encoded_bytes().ends_with(b":torch"))
        .map(|e| e.path())
}

fn level(led: &Path, name: &str) -> Result<u32> {
    let text = std::fs::read_to_string(led.join(name)).with_context(|| format!("torch {name}"))?;
    Ok(text.trim().parse()?)
}

fn state_in(root: &Path) -> Option<bool> {
    Some(level(&find(root)?, "brightness").ok()? > 0)
}

fn toggle_in(root: &Path) -> Result<()> {
    let led = find(root).context("no torch")?;
    let next = if level(&led, "brightness")? > 0 {
        0
    } else {
        // Half of it lights a room, and the lamp stays cool.
        (level(&led, "max_brightness")? / 2).max(1)
    };
    std::fs::write(led.join("brightness"), next.to_string()).context("torch")
}

const LEDS: &str = "/sys/class/leds";

/// None without a lamp.
pub fn state() -> Option<bool> {
    state_in(Path::new(LEDS))
}

pub fn toggle() -> Result<()> {
    toggle_in(Path::new(LEDS))
}

#[test]
fn finds_the_lamp_and_toggles_it() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(state_in(root.path()), None);
    assert!(toggle_in(root.path()).is_err());
    let led = root.path().join("white:torch");
    std::fs::create_dir(&led).unwrap();
    std::fs::write(led.join("brightness"), "0\n").unwrap();
    std::fs::write(led.join("max_brightness"), "36\n").unwrap();
    assert_eq!(state_in(root.path()), Some(false));
    toggle_in(root.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(led.join("brightness")).unwrap(),
        "18"
    );
    toggle_in(root.path()).unwrap();
    assert_eq!(state_in(root.path()), Some(false));
}
