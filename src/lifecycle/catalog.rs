//! Desktop IDs are catalog keys. A Wayland app_id or StartupWMClass is
//! only a hint for navigation and presentation, never a process identity.
use super::{App, AppKey};
use crate::launcher::SETTINGS_ID;
use std::collections::{HashMap, HashSet};

/// The keys stay valid for the session, also when the list of installed
/// applications changes: a new one goes to the end, and a removed one keeps
/// its place for the windows and cards it still has.
#[derive(Default)]
pub struct Catalog {
    entries: Box<[App]>,
    removed: HashSet<AppKey>,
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

    pub(crate) fn new(apps: Vec<App>) -> Self {
        Self::build(apps, HashSet::new())
    }

    fn build(apps: Vec<App>, removed: HashSet<AppKey>) -> Self {
        let mut catalog = Self::default();
        for (index, app) in apps.iter().enumerate() {
            let key = AppKey(index);
            if !removed.contains(&key) {
                catalog.insert(key, &app.id, app.startup_class.as_deref());
            }
        }
        catalog.entries = apps.into_boxed_slice();
        catalog.removed = removed;
        catalog
    }

    /// The next catalog, unless `installed` is what this one has.
    pub fn replaced(&self, installed: Vec<App>) -> Option<Self> {
        let mut entries = self.entries.to_vec();
        let mut removed: HashSet<_> = (0..entries.len()).map(AppKey).collect();
        for app in installed {
            match self.entries.iter().position(|old| old.id == app.id) {
                Some(index) => {
                    removed.remove(&AppKey(index));
                    entries[index] = app;
                }
                None => entries.push(app),
            }
        }
        (removed != self.removed || entries != *self.entries).then(|| Self::build(entries, removed))
    }

    pub fn installed(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.entries.len()).filter(|&i| self.has(AppKey(i)))
    }

    pub fn has(&self, key: AppKey) -> bool {
        !self.removed.contains(&key)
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
            .filter(|&key| self.has(key))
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
    fn a_change_of_the_installed_applications_keeps_every_key() {
        let app = |id| App::android(id, id);
        let ids = |c: &Catalog| c.installed().map(|i| c[i].id.clone()).collect::<Vec<_>>();
        let first = Catalog::new(vec![app("a"), app("b"), app("c")]);
        assert!(first.replaced(vec![app("c"), app("a"), app("b")]).is_none());
        let next = first.replaced(vec![app("d"), app("c"), app("a")]).unwrap();
        assert_eq!(ids(&next), ["a", "c", "d"]);
        assert_eq!(next.resolve("c"), Some(AppKey(2)));
        // A window of the removed one is still named.
        assert_eq!(next[1].id, "b");
        assert_eq!(next.resolve("b"), None);
        assert_eq!(next.package("b").next(), None);
        let mut renamed = app("b");
        renamed.name = "B".into();
        let back = next
            .replaced(vec![app("a"), renamed, app("c"), app("d")])
            .unwrap();
        assert_eq!(back.resolve("b"), Some(AppKey(1)));
        assert_eq!((back[1].name.as_str(), back.len()), ("B", 4));
        assert!(back.replaced(vec![app("a")]).unwrap().has(AppKey(0)));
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
