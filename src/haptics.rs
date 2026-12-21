//! The first settled pause under a held finger confirms entry to Overview.
//! The same pulse confirms a held power key when its menu opens.
use crate::state::ShellState;
use evdev::{Device, FFEffect, FFEffectData, FFEffectKind, FFReplay};

pub struct Haptics {
    tap: FFEffect,
    paused: bool,
    menu: bool,
    back_pulses: u64,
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

        // The current cs40l26 driver has a resonant buzz generator only.
        // Match the local feedbackd button-pressed preset (7 ms, 20%).
        let tap = device.upload_ff_effect(FFEffectData {
            trigger: Default::default(),
            direction: 0,
            replay: FFReplay {
                length: 7,
                delay: 0,
            },
            kind: FFEffectKind::Rumble {
                strong_magnitude: 0x3300,
                weak_magnitude: 0,
            },
        })?;
        Ok(Self {
            tap,
            paused: false,
            menu: false,
            back_pulses: 0,
        })
    }

    pub fn update(&mut self, input: &ShellState) {
        let now = input.wm.lift.paused();
        let menu = input.overlays.power.is_some();
        if ((now && !self.paused && !input.lock.held() && input.opening.is_none())
            || (menu && !self.menu)
            || (input.router.back.pulses != self.back_pulses
                && !input.dark()
                && !input.lock.held()))
            && let Err(error) = self.tap.play(1)
        {
            tracing::warn!(%error,"gesture pulse failed");
        }
        self.back_pulses = input.router.back.pulses;
        self.paused = now;
        self.menu = menu;
    }
}
