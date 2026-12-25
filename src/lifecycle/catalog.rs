//! Desktop IDs are catalog keys. A Wayland app_id or StartupWMClass is
//! only a hint for navigation and presentation, never a process identity.
use super::{App, AppKey};
use crate::launcher::SETTINGS_ID;
use std::collections::HashMap;

#[derive(Default)]
pub struct Catalog {
    entries: Box<[App]>,
    exact: HashMap<String, AppKey>,
    aliases: HashMap<String, Option<AppKey>>,
}

impl std::ops::Deref for Catalog {
    type Target = [App];
    fn deref(&self) -> &[App] {
        &self.entries
    }
}
impl Catalog {
    pub fn load() -> Self {
        Self::new(App::installed())
    }

    pub(super) fn new(apps: Vec<App>) -> Self {
        let mut catalog = Self::default();
        for (index, app) in apps.iter().enumerate() {
            catalog.insert(AppKey(index), &app.id, app.startup_class.as_deref());
        }
        catalog.entries = apps.into_boxed_slice();
        catalog
    }

    fn insert(&mut self, key: AppKey, id: &str, class: Option<&str>) {
        if id == SETTINGS_ID {
            return;
        }
        self.exact.insert(id.to_owned(), key);
        let mut alias = |name: &str| {
            if !name.is_empty() {
                self.aliases
                    .entry(name.to_ascii_lowercase())
                    .and_modify(|value| {
                        if *value != Some(key) {
                            *value = None;
                        }
                    })
                    .or_insert(Some(key));
            }
        };
        alias(id);
        if let Some(class) = class {
            alias(class);
        }
        // NixOS ships chromium-browser.desktop with Exec=chromium. Ozone
        // versions report either spelling. An exact desktop ID always wins.
        match id {
            "chromium-browser" => alias("chromium"),
            "chromium" => alias("chromium-browser"),
            _ => {}
        }
    }

    pub fn resolve(&self, reported: &str) -> Option<AppKey> {
        // The file name, or an ID that ends like one: org.telegram.desktop.
        self.find(reported)
            .or_else(|| self.find(reported.strip_suffix(".desktop")?))
    }

    fn find(&self, name: &str) -> Option<AppKey> {
        if name.is_empty() || name.eq_ignore_ascii_case(SETTINGS_ID) || name.contains('/') {
            return None;
        }
        self.exact.get(name).copied().or_else(|| {
            self.aliases
                .get(&name.to_ascii_lowercase())
                .copied()
                .flatten()
        })
    }
}

impl Catalog {
    /// An Android package has an entry for each of its launcher icons. Its
    /// windows do not say which one they belong to.
    pub fn package<'a>(&'a self, name: &'a str) -> impl Iterator<Item = AppKey> + 'a {
        self.entries
            .iter()
            .enumerate()
            .filter(move |(_, app)| app.package.as_deref() == Some(name))
            .map(|(index, _)| AppKey(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_first_and_never_guess_between_two_classes() {
        let mut c = Catalog::default();
        c.insert(AppKey(1), "org.example.Mail", Some("Example"));
        assert_eq!(c.resolve("example.desktop"), Some(AppKey(1)));
        c.insert(AppKey(2), "org.example.Chat", Some("EXAMPLE"));
        assert_eq!(c.resolve("Example"), None);
        assert_eq!(c.resolve("org.EXAMPLE.mail"), Some(AppKey(1)));
        c.insert(AppKey(3), "Example", None);
        assert_eq!(c.resolve("Example"), Some(AppKey(3)));
        assert_eq!(c.resolve("example"), None);
        for invalid in [SETTINGS_ID, "", "/org.example.Mail", "Mail", "org.example"] {
            assert_eq!(c.resolve(invalid), None);
        }
    }

    #[test]
    fn an_id_may_end_like_a_file_name() {
        let mut c = Catalog::default();
        c.insert(AppKey(1), "org.telegram.desktop", None);
        c.insert(AppKey(2), "org.example.Mail", None);
        for name in ["org.telegram.desktop", "org.telegram.desktop.desktop"] {
            assert_eq!(c.resolve(name), Some(AppKey(1)));
        }
        assert_eq!(c.resolve("org.example.Mail.desktop"), Some(AppKey(2)));
        assert_eq!(c.resolve("org.telegram"), None);
    }

    #[test]
    fn chromium_uses_the_installed_browser_without_stealing_a_distinct_entry() {
        let mut c = Catalog::default();
        c.insert(AppKey(1), "chromium-browser", Some("Chromium-browser"));
        assert_eq!(c.resolve("Chromium"), Some(AppKey(1)));
        c.insert(AppKey(2), "chromium", None);
        assert_eq!(c.resolve("chromium"), Some(AppKey(2)));
        assert_eq!(c.resolve("chromium-browser"), Some(AppKey(1)));
        assert_eq!(c.resolve("Chromium"), None);
    }
}
