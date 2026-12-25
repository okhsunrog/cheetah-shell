//! What Slint shows of the notifications.
use super::{CoverApp, ShellUi, SystemUi};
use slint::ComponentHandle;

/// The cover has room for this many applications.
const NAMES: usize = 3;

/// How many of its notifications each application has, the newest first.
fn count(names: impl Iterator<Item = String>) -> Vec<(String, usize)> {
    let mut apps: Vec<(String, usize)> = Vec::new();
    for name in names {
        match apps.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => apps.push((name, 1)),
        }
    }
    apps
}

impl ShellUi {
    /// The name and the icon of an application from its desktop entry and from
    /// what it calls itself.
    fn application(&mut self, entry: &str, name: &str) -> (String, slint::Image) {
        let key = self.apps.resolve(entry).or_else(|| self.apps.resolve(name));
        match key {
            Some(key) => {
                let tile = self.tile(key.0);
                (tile.title.into(), tile.icon)
            }
            None if name.is_empty() => (entry.to_owned(), Default::default()),
            None => (name.to_owned(), Default::default()),
        }
    }

    /// Whose notifications wait, as pairs of a desktop entry and a name. The
    /// cover shows no more of them.
    pub fn name_applications(&mut self, sources: &[(String, String)]) {
        let named: Vec<_> = sources
            .iter()
            .map(|(entry, name)| self.application(entry, name))
            .collect();
        let apps = count(named.iter().map(|(name, _)| name.clone()));
        let rest: usize = apps.iter().skip(NAMES).map(|(_, count)| count).sum();
        let shown: Vec<_> = apps
            .into_iter()
            .take(NAMES)
            .map(|(name, count)| {
                let icon = named.iter().find(|(n, _)| *n == name);
                let icon = icon.map(|(_, icon)| icon.clone()).unwrap_or_default();
                CoverApp {
                    name: name.into(),
                    has_icon: icon.size().width > 0,
                    icon,
                    count: count as i32,
                }
            })
            .collect();
        let sys = self.bar.global::<SystemUi>();
        sys.set_cover_apps(shown.as_slice().into());
        sys.set_cover_rest(rest as i32);
    }
}

#[test]
fn applications_are_counted_in_the_order_of_their_newest_message() {
    let names = ["Chat", "Mail", "Chat", "Files"].map(str::to_owned);
    assert_eq!(
        count(names.into_iter()),
        [("Chat".into(), 2), ("Mail".into(), 1), ("Files".into(), 1)]
    );
}
