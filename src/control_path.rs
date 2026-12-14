use anyhow::{Context, Result};
use std::path::PathBuf;

pub fn socket() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("missing XDG_RUNTIME_DIR")?;
    Ok(PathBuf::from(dir).join("cheetah-test.sock"))
}
