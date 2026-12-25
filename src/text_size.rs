//! The size of the text in applications that follow the desktop's setting.
use crate::{
    dconf,
    services::Services,
    shell_ui::{Preferences, Section, ShellUi},
};
use slint::ComponentHandle;

const KEY: &str = "/org/gnome/desktop/interface/text-scaling-factor";

/// In percent. Nobody has set it: 100.
fn parse(text: &str) -> i32 {
    let factor = text.parse::<f64>().ok().filter(|f| f.is_finite());
    (factor.unwrap_or(1.) * 100.).round().clamp(50., 300.) as i32
}

fn print(percent: i32) -> String {
    format!("{:.2}", f64::from(percent) / 100.)
}

#[derive(Default)]
pub struct Controller {
    key: dconf::Key,
}

impl Controller {
    pub fn set(&mut self, percent: i32) {
        self.key.set(print(percent));
    }

    /// Whether the page has to be painted again.
    pub fn update(&mut self, services: &Services, ui: &ShellUi, visible: bool) -> bool {
        let prefs = ui.bar.global::<Preferences>();
        let looking = visible && prefs.get_section() == Section::Accessibility;
        let Some(answer) = self.key.update(services, KEY, looking) else {
            return false;
        };
        // Zero hides the slider.
        prefs.set_text_size(answer.map_or_else(
            |e| {
                tracing::warn!(%e, "size of the text");
                0
            },
            |text| parse(&text),
        ));
        true
    }
}

#[test]
fn a_size_survives_the_way_through_dconf() {
    for percent in [80, 100, 115, 160] {
        assert_eq!(parse(&print(percent)), percent);
    }
    assert_eq!((parse(""), parse("nan"), parse("1.25")), (100, 100, 125));
    assert_eq!(print(125), "1.25");
}
