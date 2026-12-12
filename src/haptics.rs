//! Two short, pre-uploaded effects. Never wait for the motor on the frame path.
use crate::input::Input;
use evdev::{Device, FFEffect, FFEffectData, FFEffectKind, FFReplay};
use std::time::{Duration, Instant};

pub struct Haptics {
    confirm: FFEffect,
    step: FFEffect,
    previous: Option<(bool, bool, usize)>,
    last: Option<Instant>,
}

impl Haptics {
    pub fn connect() -> Option<Self> {
        if std::env::var_os("CHEETAH_NO_HAPTICS").is_some() {
            return None;
        }
        let entry = std::fs::read_dir("/sys/class/input")
            .ok()?
            .flatten()
            .find(|e| {
                e.file_name().as_encoded_bytes().starts_with(b"event")
                    && std::fs::read_to_string(e.path().join("device/name"))
                        .is_ok_and(|s| s.trim() == "cs40l26_vibra")
            })?;
        let path = std::path::Path::new("/dev/input").join(entry.file_name());
        match Self::open(Device::open(path)) {
            Ok(h) => {
                tracing::info!("CS40L26 gesture feedback ready");
                Some(h)
            }
            Err(error) => {
                tracing::warn!(%error, "gesture feedback unavailable");
                None
            }
        }
    }

    fn open(device: std::io::Result<Device>) -> std::io::Result<Self> {
        let mut device = device?;
        let mut pulse = |length, strong_magnitude| {
            device.upload_ff_effect(FFEffectData {
                trigger: Default::default(),
                direction: 0,
                replay: FFReplay { length, delay: 0 },
                kind: FFEffectKind::Rumble {
                    strong_magnitude,
                    weak_magnitude: 0,
                },
            })
        };
        Ok(Self {
            confirm: pulse(18, 0x6800)?,
            step: pulse(11, 0x3900)?,
            previous: None,
            last: None,
        })
    }

    pub fn update(&mut self, input: &Input) {
        let lift = &input.lift;
        let overview = lift.in_overview();
        let row = lift.row.round() as usize;
        let home = lift.home_visible();
        let previous = self.previous.replace((overview, home, row));
        let Some((was_overview, was_home, old)) = previous else {
            return;
        };
        if input.locked
            || input.opening.is_some()
            || self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_millis(65))
        {
            return;
        }
        let effect = if (overview && !was_overview) || lift.close_request.is_some() {
            &mut self.confirm
        } else if (overview && row != old) || (home && !was_home) || input.home_from_sheet {
            &mut self.step
        } else {
            return;
        };
        self.last = Some(Instant::now());
        if let Err(error) = effect.play(1) {
            tracing::warn!(%error, "gesture pulse failed");
        }
    }
}
