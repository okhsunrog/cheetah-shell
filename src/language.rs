use crate::shell_ui::{GestureBar, Language, Preferences};
use slint::ComponentHandle;

pub fn load() -> Language {
    let saved = crate::services::preferences::config_file("language")
        .and_then(|path| std::fs::read_to_string(path).ok());
    match saved.as_deref().map(str::trim) {
        Some("en") => Language::English,
        Some("ru") => Language::Russian,
        _ => Language::System,
    }
}

fn system_language(locales: impl Iterator<Item = String>) -> Language {
    for locale in locales {
        match locale.split(['-', '_', '.', '@']).next() {
            Some("ru") => return Language::Russian,
            Some("en" | "C" | "POSIX") => return Language::English,
            _ => {}
        }
    }
    Language::English
}

impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Russian => "ru",
        }
    }

    pub fn apply(self, bar: &GestureBar) -> anyhow::Result<Self> {
        let locale = if self == Self::System {
            system_language(sys_locale::get_locales())
        } else {
            self
        };
        slint::select_bundled_translation(locale.code()).map_err(|e| anyhow::anyhow!("{e}"))?;
        bar.global::<Preferences>().set_language(self);
        tracing::info!(
            language = self.code(),
            locale = locale.code(),
            "shell language"
        );
        Ok(locale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supported_languages_and_fallback() {
        let resolve = |langs: &[&str]| system_language(langs.iter().map(|s| s.to_string()));
        assert_eq!(resolve(&["ru_RU.UTF-8"]), Language::Russian);
        assert_eq!(resolve(&["de-DE", "ru-KZ", "en"]), Language::Russian);
        assert_eq!(resolve(&["en-GB", "ru"]), Language::English);
        assert_eq!(resolve(&["C", "ru"]), Language::English);
        assert_eq!(resolve(&["fr"]), Language::English);
        assert_eq!(resolve(&[]), Language::English);
    }
}
