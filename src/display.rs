//! Persistent display policy. Only the DRM backend programs hardware.
use crate::{services::preferences::config_file, shell_ui::ScreenPrefs};
use chrono::Timelike;

macro_rules! options {
    ($($key:ident: $default:literal, $min:literal, $max:literal;)*) => {
        pub fn parse(text: &str) -> ScreenPrefs {
            let mut p = ScreenPrefs { $($key:$default,)* };
            for line in text.lines() {
                if let Some((key,value)) = line.split_once('=')
                    && let Ok(v) = value.trim().parse::<i32>() {
                    match key {
                        $(stringify!($key) if ($min..=$max).contains(&v) => p.$key = v,)*
                        _ => (),
                    }
                }
            }
            if p.depth != 10 {p.depth = 8;}
            p
        }

        pub fn encode(p:&ScreenPrefs) -> String {
            [$(format!("{}={}",stringify!($key),p.$key),)*].join("\n")
        }
    }
}

options! {
    profile: 0, 0, 3;
    kelvin: 6500, 3500, 8500;
    saturation: 100, 0, 150;
    correction: 0, 0, 4;
    night: 0, 0, 2;
    start: 22, 0, 23;
    end: 7, 0, 23;
    warmth: 65, 0, 100;
    brightness: 50, 1, 100;
    auto: 0, 0, 1;
    outdoor: 0, 0, 1;
    hdr: 1, 0, 1;
    intensity: 100, 0, 100;
    hz: 0, 0, 2;
    density: 350, 300, 400;
    depth: 8, 8, 10;
    reduced: 0, 0, 1;
}

pub fn load() -> ScreenPrefs {
    parse(
        &config_file("display")
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default(),
    )
}

pub fn night(p: &ScreenPrefs, hour: u32) -> bool {
    let h = hour as i32;
    p.night == 1
        || (p.night == 2
            && if p.start > p.end {
                h >= p.start || h < p.end
            } else {
                (p.start..p.end).contains(&h)
            })
}

pub fn current_hour() -> u32 {
    chrono::Local::now().hour()
}

#[cfg(any(feature = "phone", test))]
pub fn brightness(p: &ScreenPrefs, lux: Option<f64>) -> u32 {
    let manual = p.brightness as f64 / 100.;
    let Some(lux) = lux.filter(|x| p.auto == 1 && x.is_finite() && *x >= 0.) else {
        return (manual * 2047.).round() as u32;
    };
    // Offset the log curve with the manual slider. Never send local HBM
    // (fingerprint illumination) or out-of-range values to the panel.
    if p.outdoor == 1 && lux >= 5725. {
        return 2047;
    }
    let fraction = (0.025 + 0.9 * (lux.ln_1p() / 5726f64.ln()).powi(2)) * (manual + 0.5);
    (fraction * 2047.).round().clamp(4., 1900.) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_round_trip() {
        let p = parse("profile=3\nkelvin=4800\nbrightness=0\nhz=9\ndensity=325");
        assert_eq!(
            (p.profile, p.kelvin, p.brightness, p.hz, p.density),
            (3, 4800, 50, 0, 325)
        );
        assert_eq!(parse(&encode(&p)), p);
    }
    #[test]
    fn overnight() {
        let mut p = parse("night=2");
        assert!(night(&p, 22) && night(&p, 0) && !night(&p, 7));
        p.start = 5;
        assert!(night(&p, 6) && !night(&p, 7) && !night(&p, 4));
        p.end = 5;
        assert!(!night(&p, 5));
    }
    #[test]
    fn ambient_curve() {
        let p = parse("auto=1\noutdoor=1");
        assert_eq!(brightness(&p, None), 1024);
        assert!(brightness(&p, Some(0.)) < brightness(&p, Some(200.)));
        assert_eq!(brightness(&p, Some(5725.)), 2047);
    }
}
