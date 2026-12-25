//! The layouts of the on-screen keyboard. It shows the first of GNOME's input
//! sources, and its own menu moves the chosen one there.
use crate::services::spawn_process;
use std::{
    io,
    process::{Command, Stdio},
};

const SOURCES: &str = "/org/gnome/desktop/input-sources/sources";

/// The sources, an array of pairs, with the next one first. Nothing if there is
/// no other.
fn next(sources: &str) -> Option<String> {
    let list = sources.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (first, rest) = list.split_once("), ")?;
    Some(format!("[{rest}, {first})]"))
}

async fn dconf(args: &[&str]) -> anyhow::Result<String> {
    let mut command = Command::new("dconf");
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = spawn_process(command, true)
        .await?
        .wait_with_output()
        .await?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(why.trim()).into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether there is a second layout, after moving on to it if `turn` says so.
pub(super) async fn another(turn: bool) -> bool {
    let found = async {
        let next = next(&dconf(&["read", SOURCES]).await?);
        if let Some(next) = next.as_ref().filter(|_| turn) {
            dconf(&["write", SOURCES, next]).await?;
        }
        anyhow::Ok(next.is_some())
    };
    found.await.unwrap_or_else(|e| {
        tracing::warn!(%e, "layouts of the on-screen keyboard");
        false
    })
}

#[test]
fn the_next_layout_moves_to_the_front() {
    let two = "[('xkb', 'us'), ('xkb', 'ru')]\n";
    assert_eq!(next(two).unwrap(), "[('xkb', 'ru'), ('xkb', 'us')]");
    let three = "[('xkb', 'us'), ('xkb', 'de+neo'), ('ibus', 'anthy')]";
    assert_eq!(
        next(three).unwrap(),
        "[('xkb', 'de+neo'), ('ibus', 'anthy'), ('xkb', 'us')]"
    );
    for none in ["", "@a(ss) []", "[('xkb', 'us')]"] {
        assert_eq!(next(none), None);
    }
}
