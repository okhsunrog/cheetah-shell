//! Portable geometry-only traces. Never deserialize free-form control
//! commands, key presses, application identifiers, paths or client content.
use crate::tuning::Tuning;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_EVENTS: usize = 16_384;
pub const MAX_TIME_US: u64 = 3_600_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    Home,
    App,
    Settings,
    Overview,
    Drawer,
    Shade,
}
impl Scene {
    pub fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::App => "app",
            Self::Settings => "settings",
            Self::Overview => "overview",
            Self::Drawer => "drawer",
            Self::Shade => "shade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Down(u8, [f64; 2]),
    Move(u8, [f64; 2]),
    Up(u8),
    Cancel,
    Tick,
    Pointer([f64; 2]),
    Press,
    Release,
    Scroll(i16),
    Scene(Scene),
    Rotate(u16),
    Tune([f64; 5]),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub us: u64,
    pub event: Event,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    pub version: u32,
    pub tuning: [f64; 5],
    pub tasks: usize,
    pub scene: Scene,
    pub row: usize,
    pub rotation: u16,
    pub shade_open: bool,
    pub drawer_open: bool,
    pub duration_us: u64,
    pub samples: Vec<Sample>,
}

impl Tuning {
    pub fn values(&self) -> [f64; 5] {
        Self::PARAMETERS.map(|s| self.value(s).unwrap())
    }

    pub fn from_values(values: [f64; 5]) -> Result<Self> {
        let mut result = Self::default();
        for (name, value) in Self::PARAMETERS.into_iter().zip(values) {
            result.set(name, value).map_err(anyhow::Error::msg)?;
        }
        Ok(result)
    }
}

impl Recording {
    /// Check the entire file before sending even the first command.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == VERSION, "unsupported trace version");
        ensure!(
            self.samples.len() <= MAX_EVENTS && self.duration_us <= MAX_TIME_US,
            "trace exceeds recording limits"
        );
        ensure!(
            matches!(self.rotation, 0 | 90 | 180 | 270),
            "invalid initial rotation"
        );
        ensure!(
            matches!(
                self.scene,
                Scene::Home | Scene::Overview | Scene::Settings | Scene::App
            ),
            "invalid starting view"
        );
        ensure!(self.row < self.tasks.max(1), "invalid starting row");
        Tuning::from_values(self.tuning)?;
        let mut held = [false; 16];
        let mut pressed = false;
        let mut previous = 0;
        for Sample { us, event } in &self.samples {
            ensure!(
                (*us >= previous) && *us <= self.duration_us,
                "invalid event time"
            );
            previous = *us;
            let position = |p: [f64; 2]| -> Result<()> {
                ensure!(
                    p.iter().all(|v| (0. ..=1.).contains(v)),
                    "invalid normalized point"
                );
                Ok(())
            };
            match *event {
                Event::Tick => {}
                Event::Down(id, p) | Event::Move(id, p) => {
                    let i = usize::from(id);
                    ensure!(
                        !pressed && i < held.len() && held[i] == matches!(event, Event::Move(..)),
                        "invalid touch sequence"
                    );
                    position(p)?;
                    held[i] = true;
                }
                Event::Up(id) => {
                    let i = usize::from(id);
                    ensure!(i < held.len() && held[i], "inactive touch");
                    held[i] = false;
                }
                Event::Pointer(p) => {
                    ensure!(!held.contains(&true), "overlapping devices");
                    position(p)?;
                }
                Event::Press | Event::Release => {
                    ensure!(
                        !held.contains(&true) && pressed == matches!(event, Event::Release),
                        "invalid pointer sequence"
                    );
                    pressed = !pressed;
                }
                Event::Scroll(_) => ensure!(!held.contains(&true), "overlapping devices"),
                Event::Cancel => {
                    pressed = false;
                    held.fill(false);
                }
                Event::Scene(_) | Event::Rotate(_) => {
                    if let Event::Rotate(angle) = *event {
                        ensure!(matches!(angle, 0 | 90 | 180 | 270), "invalid rotation");
                    }
                    held.fill(false);
                    pressed = false;
                }
                Event::Tune(values) => {
                    Tuning::from_values(values)?;
                }
            }
        }
        ensure!(
            !pressed && !held.contains(&true),
            "trace ends with active input"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn trace(events: &[Event]) -> Recording {
        Recording {
            version: VERSION,
            tuning: Tuning::default().values(),
            tasks: 1,
            scene: Scene::App,
            row: 0,
            rotation: 0,
            shade_open: false,
            drawer_open: false,
            duration_us: 100,
            samples: events
                .iter()
                .enumerate()
                .map(|(i, &event)| Sample {
                    us: i as u64,
                    event,
                })
                .collect(),
        }
    }

    #[test]
    fn trace_roundtrip_preserves_multitouch_and_cancellation() {
        let original = trace(&[
            Event::Down(0, [0.25, 0.5]),
            Event::Down(1, [0.75, 0.6]),
            Event::Up(0),
            Event::Cancel,
            Event::Rotate(90),
        ]);
        let encoded = serde_json::to_vec(&original).unwrap();
        let recording: Recording = serde_json::from_slice(&encoded).unwrap();
        recording.validate().unwrap();
        assert_eq!(recording.samples[1].event, original.samples[1].event);
    }

    #[test]
    fn invalid_events_and_payloads_are_rejected_before_playback() {
        for event in [
            Event::Rotate(75),
            Event::Move(0, [0., 0.]),
            Event::Down(16, [0., 0.]),
            Event::Up(1),
            Event::Press,
            Event::Pointer([f64::NAN, 0.]),
            Event::Tune([0.; 5]),
        ] {
            assert!(trace(&[event]).validate().is_err());
        }
        let mut bad = trace(&[Event::Cancel, Event::Cancel]);
        bad.samples[0].us = 4;
        assert!(bad.validate().is_err());
        for command in [r#"{"key":30}"#, r#""quit""#, r#"{"command":"close 1"}"#] {
            assert!(serde_json::from_str::<Event>(command).is_err());
        }
    }
}
