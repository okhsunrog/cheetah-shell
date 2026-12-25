//! The layouts of the on-screen keyboard. It takes them from the input sources
//! of the desktop, the first one is in use, and its globe key brings another one
//! to the front.
use crate::{
    dconf,
    services::Services,
    shell_ui::{Action, KeyboardLayout, KeyboardUi, Preferences, Section, ShellUi},
};
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

const KEY: &str = "/org/gnome/desktop/input-sources/sources";

/// What Squeekboard has keys for, by the names of the layouts in themselves.
const KNOWN: &[(&str, &str)] = &[
    ("us", "English"),
    ("us+colemak", "English (Colemak)"),
    ("us+dvorak", "English (Dvorak)"),
    ("ru", "Русский"),
    ("by", "Беларуская"),
    ("bg", "Български"),
    ("bg+phonetic", "Български (фонетична)"),
    ("br", "Português (Brasil)"),
    ("es+cat", "Català"),
    ("cz", "Čeština"),
    ("cz+qwerty", "Čeština (QWERTY)"),
    ("dk", "Dansk"),
    ("de", "Deutsch"),
    ("ch+de", "Deutsch (Schweiz)"),
    ("de+neo", "Deutsch (Neo)"),
    ("gr", "Ελληνικά"),
    ("es", "Español"),
    ("epo", "Esperanto"),
    ("fr", "Français"),
    ("fr+bepo", "Français (BÉPO)"),
    ("be", "Français (Belgique)"),
    ("ca", "Français (Canada)"),
    ("ch+fr", "Français (Suisse)"),
    ("it", "Italiano"),
    ("hu", "Magyar"),
    ("no", "Norsk"),
    ("pl", "Polski"),
    ("pt", "Português"),
    ("ro", "Română"),
    ("si", "Slovenščina"),
    ("fi", "Suomi"),
    ("se", "Svenska"),
    ("tr", "Türkçe"),
    ("ua", "Українська"),
    ("rs", "Српски"),
    ("rs+latin", "Srpski"),
    ("ge", "ქართული"),
    ("am", "Հայերեն"),
    ("il", "עברית"),
    ("ara", "العربية"),
    ("ir", "فارسی"),
    ("in+mal", "മലയാളം"),
    ("th", "ไทย"),
    ("jp+kana", "日本語"),
];

fn name(id: &str) -> &str {
    let known = KNOWN.iter().find(|(known, _)| *known == id);
    known.map_or(id, |(_, name)| name)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Add(String),
    Remove(String),
    /// One place towards the front.
    Raise(String),
}

/// Kind and name. Another program may have put an input method among them.
type Source = (String, String);

/// `[('xkb', 'us'), ('ibus', 'anthy')]`, or nothing.
fn parse(text: &str) -> Vec<Source> {
    let mut words = Vec::new();
    let mut chars = text.chars();
    while let Some(quote) = chars.by_ref().find(|c| matches!(c, '\'' | '"')) {
        let mut word = String::new();
        while let Some(c) = chars.next().filter(|c| *c != quote) {
            word.extend(if c == '\\' { chars.next() } else { Some(c) });
        }
        words.push(word);
    }
    let pairs = words.as_chunks::<2>().0;
    let sources = pairs
        .iter()
        .map(|[kind, name]| (kind.clone(), name.clone()));
    sources.collect()
}

fn print(sources: &[Source]) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"));
    let pairs = sources
        .iter()
        .map(|(kind, name)| format!("({}, {})", quote(kind), quote(name)));
    format!("[{}]", pairs.collect::<Vec<_>>().join(", "))
}

fn layouts(sources: &[Source]) -> impl Iterator<Item = &str> {
    let layouts = sources.iter().filter(|(kind, _)| kind == "xkb");
    layouts.map(|(_, name)| name.as_str())
}

/// False if there is nothing to change.
fn change(sources: &mut Vec<Source>, command: Command) -> bool {
    let (Command::Add(id) | Command::Remove(id) | Command::Raise(id)) = &command;
    let source = ("xkb".to_owned(), id.clone());
    let place = sources.iter().position(|s| *s == source);
    match (command, place) {
        (Command::Add(_), None) => sources.push(source),
        // The keyboard needs one.
        (Command::Remove(_), Some(i)) if layouts(sources).count() > 1 => {
            sources.remove(i);
        }
        (Command::Raise(_), Some(i)) if i > 0 => sources.swap(i, i - 1),
        _ => return false,
    }
    true
}

pub fn listen(ui: &KeyboardUi<'_>, actions: &Rc<RefCell<Vec<Action>>>) {
    macro_rules! on {
        ($name:ident => $command:ident) => {{
            let queue = actions.clone();
            ui.$name(move |id| {
                let command = Command::$command(id.to_string());
                queue.borrow_mut().push(Action::Layout(command));
            });
        }};
    }
    on!(on_add => Add);
    on!(on_remove => Remove);
    on!(on_raise => Raise);
}

#[derive(Default)]
pub struct Controller {
    key: dconf::Key,
    sources: Vec<Source>,
}

impl Controller {
    pub fn act(&mut self, command: Command) {
        if change(&mut self.sources, command) {
            self.key.set(print(&self.sources));
        }
    }

    /// Whether the page has to be painted again.
    pub fn update(&mut self, services: &Services, ui: &ShellUi, visible: bool) -> bool {
        let section = ui.bar.global::<Preferences>().get_section();
        let looking = visible && section == Section::Keyboard;
        let Some(answer) = self.key.update(services, KEY, looking) else {
            return false;
        };
        let state = ui.bar.global::<KeyboardUi>();
        state.set_failed(answer.is_err());
        match answer {
            Ok(text) => {
                self.sources = parse(&text);
                if self.sources.is_empty() {
                    // What Squeekboard does with an empty list.
                    self.sources.push(("xkb".into(), "us".into()));
                }
            }
            Err(e) => tracing::warn!(%e, "layouts of the keyboard"),
        }
        let row = |id: &str| KeyboardLayout {
            id: id.into(),
            name: name(id).into(),
        };
        let chosen: Vec<_> = layouts(&self.sources).map(row).collect();
        let others: Vec<_> = KNOWN
            .iter()
            .filter(|(id, _)| !layouts(&self.sources).any(|chosen| chosen == *id))
            .map(|(id, _)| row(id))
            .collect();
        state.set_chosen(chosen.as_slice().into());
        state.set_others(others.as_slice().into());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_what_dconf_has() {
        let text = "[('xkb', 'us'), ('ibus', 'it\\'s'), ('xkb', 'ru')]";
        let sources = parse(text);
        assert_eq!(sources[1], ("ibus".into(), "it's".into()));
        assert_eq!(print(&sources), text);
        assert_eq!(parse("[('xkb', \"us\")]"), parse("[('xkb', 'us')]"));
        for nothing in ["", "@a(ss) []", "[('xkb"] {
            assert!(parse(nothing).is_empty(), "{nothing}");
        }
    }

    #[test]
    fn one_layout_always_stays_and_an_input_method_keeps_its_place() {
        let mut s = parse("[('xkb', 'us'), ('ibus', 'anthy')]");
        let id = |s: &str| s.to_owned();
        assert!(!change(&mut s, Command::Remove(id("us"))));
        assert!(!change(&mut s, Command::Add(id("us"))));
        assert!(change(&mut s, Command::Add(id("ru"))));
        assert!(change(&mut s, Command::Raise(id("ru"))));
        assert!(change(&mut s, Command::Raise(id("ru"))));
        assert!(!change(&mut s, Command::Raise(id("ru"))));
        assert_eq!(
            print(&s),
            "[('xkb', 'ru'), ('xkb', 'us'), ('ibus', 'anthy')]"
        );
        assert!(change(&mut s, Command::Remove(id("us"))));
        assert!(!change(&mut s, Command::Remove(id("ru"))));
        assert_eq!(layouts(&s).collect::<Vec<_>>(), ["ru"]);
    }

    #[test]
    fn every_layout_has_one_name() {
        let ids: std::collections::HashSet<_> = KNOWN.iter().map(|(id, _)| id).collect();
        assert_eq!(ids.len(), KNOWN.len());
        assert_eq!((name("ru"), name("xx")), ("Русский", "xx"));
    }
}
