//! Paths as `file:` URLs, for the applications on the bus.
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub fn from_path(path: &Path) -> String {
    let mut url = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// None for a file of another computer.
pub fn to_path(url: &str) -> Option<PathBuf> {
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
    let path = PathBuf::from(OsString::from_vec(out));
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_name_files_of_this_computer() {
        let file = |url| to_path(url).map(|p| p.to_str().unwrap().to_owned());
        assert_eq!(file("file:///tmp/a%20b.png").unwrap(), "/tmp/a b.png");
        assert_eq!(file("file://localhost/a.png").unwrap(), "/a.png");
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
    fn a_path_survives_the_way_through_a_url() {
        for path in ["/tmp/a b%.png", "/Изображения/я?#.png"] {
            let url = from_path(Path::new(path));
            assert!(url.is_ascii() && !url.contains(['?', '#', ' ']));
            assert_eq!(to_path(&url).unwrap(), Path::new(path));
        }
    }
}
