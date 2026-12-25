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

/// The day as people say it. `language` is a resolved one.
pub fn day(language: Language, date: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    let (days, months) = if language == Language::Russian {
        (
            [
                "Понедельник",
                "Вторник",
                "Среда",
                "Четверг",
                "Пятница",
                "Суббота",
                "Воскресенье",
            ],
            [
                "января",
                "февраля",
                "марта",
                "апреля",
                "мая",
                "июня",
                "июля",
                "августа",
                "сентября",
                "октября",
                "ноября",
                "декабря",
            ],
        )
    } else {
        (
            [
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday",
                "Sunday",
            ],
            [
                "January",
                "February",
                "March",
                "April",
                "May",
                "June",
                "July",
                "August",
                "September",
                "October",
                "November",
                "December",
            ],
        )
    };
    format!(
        "{}, {} {}",
        days[date.weekday().num_days_from_monday() as usize],
        date.day(),
        months[date.month0() as usize]
    )
}

/// When something was: the time if it was today, or else the day.
pub fn moment(
    language: Language,
    time: chrono::DateTime<chrono::Local>,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let date = time.date_naive();
    if date == now.date_naive() {
        return time.format("%H:%M").to_string();
    }
    let day = day(language, date);
    day.split_once(", ")
        .map_or(day.as_str(), |d| d.1)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_moment_of_today_has_a_time_and_an_older_one_its_day() {
        use chrono::TimeZone;
        let at = |d, h| {
            chrono::Local
                .with_ymd_and_hms(2026, 12, d, h, 5, 0)
                .unwrap()
        };
        assert_eq!(moment(Language::Russian, at(25, 9), at(25, 23)), "09:05");
        assert_eq!(
            moment(Language::Russian, at(24, 23), at(25, 0)),
            "24 декабря"
        );
        assert_eq!(
            moment(Language::English, at(24, 23), at(25, 0)),
            "24 December"
        );
    }
    #[test]
    fn the_day_is_written_out() {
        let day_of = |l, y, m, d| day(l, chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap());
        assert_eq!(
            day_of(Language::Russian, 2026, 12, 25),
            "Пятница, 25 декабря"
        );
        assert_eq!(
            day_of(Language::Russian, 2027, 1, 3),
            "Воскресенье, 3 января"
        );
        assert_eq!(
            day_of(Language::English, 2026, 12, 25),
            "Friday, 25 December"
        );
    }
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
