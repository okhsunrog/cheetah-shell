//! Persistent display policy. Only the DRM backend programs hardware.
use crate::panel::Rotation;
use crate::{services::preferences::config_file, shell_ui::ScreenPrefs};
use chrono::Timelike;

/// User intent is independent of the accelerometer and the next output.
/// A lock preserves the exact displayed angle across session restarts.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum RotationMode {
    #[default]
    Sensor,
    Fixed(Rotation),
}

impl RotationMode {
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "0" => Self::Fixed(Rotation::Upright),
            "90" => Self::Fixed(Rotation::Right),
            "180" => Self::Fixed(Rotation::Down),
            "270" => Self::Fixed(Rotation::Left),
            _ => Self::Sensor,
        }
    }

    pub fn load() -> Self {
        config_file("rotation-mode")
            .and_then(|file| std::fs::read_to_string(file).ok())
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    pub fn encode(self) -> String {
        match self {
            Self::Sensor => "auto".into(),
            Self::Fixed(r) => r.degrees().to_string(),
        }
    }

    pub fn toggle(self, displayed: Rotation) -> Self {
        match self {
            Self::Sensor => Self::Fixed(displayed),
            Self::Fixed(_) => Self::Sensor,
        }
    }

    pub fn resolve(self, sensor: Rotation) -> Rotation {
        match self {
            Self::Sensor => sensor,
            Self::Fixed(r) => r,
        }
    }
}

#[test]
fn rotation_lock_restores_the_displayed_angle_then_releases_to_the_latest_sample() {
    use Rotation::*;
    for displayed in [Upright, Right, Down, Left] {
        let fixed = RotationMode::Sensor.toggle(displayed);
        let restored = RotationMode::parse(&fixed.encode());
        assert_eq!(restored, fixed);
        for sample in [Upright, Right, Down, Left] {
            assert_eq!(restored.resolve(sample), displayed);
            assert_eq!(restored.toggle(displayed).resolve(sample), sample);
        }
    }
    for invalid in ["", "auto\n", "1", "-90", "45", "360", "corrupt"] {
        assert_eq!(RotationMode::parse(invalid), RotationMode::Sensor);
    }
}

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
    // Pixel size of the panel mode. Zero selects the largest size offered.
    // Older files may carry `reduced`, which only asked apps for smaller
    // buffers and never changed the mode. It is ignored like any unknown key
    // and dropped at the next save.
    width: 0, 0, 16384;
    height: 0, 0, 16384;
    // Seconds without a touch until the display goes dark. Zero is never.
    timeout: 60, 0, 600;
    // Minutes in the dark until the phone sleeps. Zero is never.
    sleep: 0, 0, 60;
}

/// Pixel size of a connector mode.
#[cfg(any(feature = "phone", test))]
pub type Size = (u16, u16);

/// Distinct sizes among the connector modes, largest first. Each mode is its
/// size and nominal refresh rate in Hz.
#[cfg(any(feature = "phone", test))]
pub fn sizes(modes: &[(Size, i32)]) -> Vec<Size> {
    let mut sizes = Vec::new();
    for (size, _) in modes {
        if !sizes.contains(size) {
            sizes.push(*size);
        }
    }
    sizes.sort_by_key(|&(w, h)| std::cmp::Reverse(u32::from(w) * u32::from(h)));
    sizes
}

/// The saved size if the connector offers it, otherwise full resolution.
#[cfg(any(feature = "phone", test))]
pub fn resolution(p: &ScreenPrefs, offered: &[Size]) -> Option<Size> {
    offered
        .iter()
        .find(|&&(w, h)| (i32::from(w), i32::from(h)) == (p.width, p.height))
        .or(offered.first())
        .copied()
}

/// What the connector's link-status asks of the output.
#[cfg(any(feature = "phone", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Good,
    /// The panel did not take the last size. Return to this one.
    Return(Size),
    /// The link failed and no other size is known to work.
    Lost,
}

/// gs-decon accepts a size switch before the panel has taken it. If the
/// panel then fails, the kernel keeps the old size running with a black
/// frame, sets link-status to BAD and sends a hotplug uevent. Remember the
/// size that ran before a requested switch, to return to it once.
#[cfg(any(feature = "phone", test))]
pub struct Fallback(Option<Size>);

#[cfg(any(feature = "phone", test))]
impl Fallback {
    /// A session that starts below full resolution can still fall back to it.
    pub fn starting(size: Size, full: Size) -> Self {
        Self((size != full).then_some(full))
    }

    /// A requested switch leaves this size.
    pub fn switched(&mut self, from: Size) {
        self.0 = Some(from);
    }

    /// The way back is not a requested switch. A second failure finds
    /// nothing to return to, so two sizes cannot alternate.
    pub fn check(&mut self, bad: bool, current: Size) -> Link {
        if !bad {
            return Link::Good;
        }
        match self.0.take() {
            Some(size) if size != current => Link::Return(size),
            _ => Link::Lost,
        }
    }
}

/// Index of the mode of one size for the rate the refresh policy asks for.
/// A size without that rate gets its nearest one, the faster on a tie.
#[cfg(any(feature = "phone", test))]
pub fn pick(modes: &[(Size, i32)], size: Size, hz: i32) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .filter(|(_, mode)| mode.0 == size)
        .min_by_key(|(_, mode)| ((mode.1 - hz).abs(), -mode.1))
        .map(|(index, _)| index)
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

/// The panel level of a display that is about to go dark.
#[cfg(any(feature = "phone", test))]
pub fn dimmed(level: u32) -> u32 {
    (level / 4).clamp(4.min(level), 160)
}

/// The next level on the way down, half a second in steps of 25 ms.
#[cfg(any(feature = "phone", test))]
pub fn fade(from: u32, to: u32) -> u32 {
    let rest = from.saturating_sub(to);
    if rest < 12 { to } else { from - rest / 4 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_dimmed_display_can_still_be_read_and_gets_there_in_steps() {
        assert_eq!(dimmed(2047), 160);
        assert_eq!(dimmed(400), 100);
        assert_eq!(dimmed(20), 5);
        assert_eq!(dimmed(8), 4);
        assert_eq!(dimmed(3), 3);
        for from in [20, 400, 1024, 2047] {
            let to = dimmed(from);
            let mut level = from;
            let mut steps = 0;
            while level != to {
                let next = fade(level, to);
                assert!(next < level && next >= to);
                level = next;
                steps += 1;
            }
            assert!(steps <= 20, "{steps}");
        }
    }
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
    fn files_from_before_the_resolution_switch_still_load() {
        // The old key never changed the panel mode. Do not turn it into one.
        let p = parse("hz=2\nreduced=1\ndensity=325");
        assert_eq!((p.hz, p.density, p.width, p.height), (2, 325, 0, 0));
        assert!(!encode(&p).contains("reduced"));
        assert_eq!(parse(&encode(&p)), p);
        let p = parse("reduced=1\nwidth=1080\nheight=2340");
        assert_eq!((p.width, p.height), (1080, 2340));
        assert_eq!(parse(&encode(&p)), p);
        let p = parse("width=-5\nheight=99999");
        assert_eq!((p.width, p.height), (0, 0));
    }
    const FULL: Size = (1440, 3120);
    const SMALL: Size = (1080, 2340);
    // The order gs-decon reports is not part of the contract.
    const MODES: [(Size, i32); 4] = [(SMALL, 60), (FULL, 60), (FULL, 120), (SMALL, 120)];
    #[test]
    fn saved_resolution_applies_only_if_the_connector_offers_it() {
        assert_eq!(sizes(&MODES), [FULL, SMALL]);
        let both = sizes(&MODES);
        let only = sizes(&MODES[1..3]);
        assert_eq!(only, [FULL]);
        let saved = parse("width=1080\nheight=2340");
        assert_eq!(resolution(&saved, &both), Some(SMALL));
        assert_eq!(resolution(&saved, &only), Some(FULL));
        assert_eq!(resolution(&parse(""), &both), Some(FULL));
        assert_eq!(
            resolution(&parse("width=1440\nheight=3120"), &both),
            Some(FULL)
        );
        // Both dimensions must name an offered mode.
        assert_eq!(
            resolution(&parse("width=1080\nheight=3120"), &both),
            Some(FULL)
        );
        assert_eq!(resolution(&saved, &[]), None);
    }
    #[test]
    fn refresh_policy_picks_a_mode_of_the_selected_size() {
        let mode = |size, hz| pick(&MODES, size, hz).map(|i| MODES[i]);
        for size in [FULL, SMALL] {
            for hz in [60, 120] {
                assert_eq!(mode(size, hz), Some((size, hz)));
            }
        }
        assert_eq!(mode((720, 1560), 60), None);
        // A size listed at one rate keeps it. Never leave the size for a rate.
        let modes = [(FULL, 60), (FULL, 120), (SMALL, 60)];
        assert_eq!(pick(&modes, SMALL, 120), Some(2));
        assert_eq!(pick(&modes, FULL, 120), Some(1));
        assert_eq!(pick(&[(FULL, 60), (FULL, 120)], FULL, 90), Some(1));
        assert_eq!(pick(&[(FULL, 120), (FULL, 120)], FULL, 120), Some(0));
    }
    #[test]
    fn a_bad_link_returns_once_to_the_size_before_the_switch() {
        let mut fallback = Fallback::starting(FULL, FULL);
        assert_eq!(fallback.check(false, FULL), Link::Good);
        // FULL to SMALL was accepted. Other hotplug events leave it alone.
        fallback.switched(FULL);
        assert_eq!(fallback.check(false, SMALL), Link::Good);
        assert_eq!(fallback.check(true, SMALL), Link::Return(FULL));
        // Back at FULL the failed size is no fallback.
        assert_eq!(fallback.check(true, FULL), Link::Lost);
        assert_eq!(fallback.check(false, FULL), Link::Good);
        // Each requested switch replaces the size to return to.
        fallback.switched(FULL);
        fallback.switched(SMALL);
        assert_eq!(fallback.check(true, FULL), Link::Return(SMALL));
        // A session that started at the saved smaller size has the native one.
        assert_eq!(
            Fallback::starting(SMALL, FULL).check(true, SMALL),
            Link::Return(FULL)
        );
        assert_eq!(Fallback::starting(FULL, FULL).check(true, FULL), Link::Lost);
        // Never return to the size that is failing.
        let mut same = Fallback::starting(FULL, FULL);
        same.switched(SMALL);
        assert_eq!(same.check(true, SMALL), Link::Lost);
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
