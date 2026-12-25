//! Pulses of the CS40L26 for gestures: a settled pause under a held finger
//! confirms entry to Overview, an armed back gesture, a held power key and a
//! held navigation handle answer the finger before it lifts. A charger that
//! takes is felt too: on a wireless pad nothing else tells.
use crate::{services::Services, state::ShellState};
use evdev::{
    Device, EventType, FFEffect, FFEffectCode, FFEffectData, FFEffectKind, FFReplay, InputEvent,
};
use futures_lite::StreamExt;
use smithay::reexports::rustix::ioctl::{self, Updater, opcode};
use std::{
    io,
    os::fd::AsFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Applications vibrate through feedbackd. The shell plays its own pulses to
/// save the way over the bus, but keeps to the same profile.
#[zbus::proxy(
    interface = "org.sigxcpu.Feedback",
    default_service = "org.sigxcpu.Feedback",
    default_path = "/org/sigxcpu/Feedback",
    gen_blocking = false
)]
trait Feedback {
    #[zbus(property)]
    fn profile(&self) -> zbus::Result<String>;
}

async fn follow_profile(silent: &AtomicBool) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let feedback = FeedbackProxy::new(&bus).await?;
    // The stream starts with the current value
    let mut changes = feedback.receive_profile_changed().await;
    while let Some(change) = changes.next().await {
        let profile = change.get().await?;
        tracing::debug!(profile, "feedback profile");
        silent.store(profile == "silent", Ordering::Relaxed);
    }
    Ok(())
}

/// The click of the stock wavetable: 9 ms of drive and 17 ms of braking.
/// Android's clicks and ticks are this waveform at different levels
/// (docs/pixel-haptics.md).
const CLICK: i16 = 2;

/// Power Delivery can switch the supply off and on while it negotiates. That
/// is still the same charger.
const RECONNECT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum Pulse {
    Overview,
    Menu,
    Back,
    Key,
    Refusal,
    Charger,
}

impl Pulse {
    const ALL: [Self; 6] = [
        Self::Overview,
        Self::Menu,
        Self::Back,
        Self::Key,
        Self::Refusal,
        Self::Charger,
    ];

    /// Percent of full scale. The device's gain comes on top: feedbackd sets
    /// 75% when it starts.
    fn level(self) -> u8 {
        match self {
            Self::Overview => 90,
            Self::Menu => 100,
            Self::Back => 55,
            Self::Key => 45,
            Self::Refusal => 100,
            Self::Charger => 100,
        }
    }
}

pub struct Haptics {
    device: Device,
    /// By the order of `Pulse`
    effects: [u16; Pulse::ALL.len()],
    /// Erases the effect when dropped
    _rumble: Option<FFEffect>,
    silent: Arc<AtomicBool>,
    paused: bool,
    menu: bool,
    back_pulses: u64,
    keyboard_holds: u64,
    pin: (u64, u64),
    finger: (u64, u64),
    /// Since when there is no charger.
    unplugged: Option<Instant>,
}

impl Haptics {
    pub fn connect(services: &Services) -> Option<Self> {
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
        match Device::open(path).and_then(Self::open) {
            Ok(h) => {
                let kind = if h._rumble.is_some() { "buzz" } else { "click" };
                tracing::info!(kind, "CS40L26 gesture feedback ready");
                let silent = h.silent.clone();
                services.spawn(async move {
                    loop {
                        if let Err(error) = follow_profile(&silent).await {
                            tracing::debug!(%error, "no feedback profile");
                        }
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                });
                Some(h)
            }
            Err(error) => {
                tracing::warn!(%error, "gesture feedback unavailable");
                None
            }
        }
    }

    fn open(mut device: Device) -> io::Result<Self> {
        let waves = device
            .supported_ff()
            .is_some_and(|ff| ff.contains(FFEffectCode::FF_CUSTOM));
        let mut effects = [0; Pulse::ALL.len()];
        let rumble = if waves {
            for pulse in Pulse::ALL {
                effects[pulse as usize] = upload_wave(&device, CLICK, pulse.level())?;
            }
            None
        } else {
            // A driver with the resonant buzz only: feedbackd's preset for
            // button-pressed (7 ms, 20%).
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
            effects.fill(tap.id());
            Some(tap)
        };
        Ok(Self {
            device,
            effects,
            _rumble: rumble,
            silent: Default::default(),
            paused: false,
            menu: false,
            back_pulses: 0,
            keyboard_holds: 0,
            pin: (0, 0),
            finger: (0, 0),
            unplugged: None,
        })
    }

    fn play(&mut self, pulse: Pulse) {
        if self.silent.load(Ordering::Relaxed) {
            return;
        }
        let start = InputEvent::new(EventType::FORCEFEEDBACK.0, self.effects[pulse as usize], 1);
        if let Err(error) = self.device.send_events(&[start]) {
            tracing::warn!(%error, "gesture pulse failed");
        }
    }

    pub fn update(&mut self, input: &ShellState) {
        let paused = input.wm.lift.paused();
        let menu = input.overlays.power.is_some();
        let back = input.router.back.pulses;
        let holds = input.router.keyboard_holds;
        if menu && !self.menu {
            self.play(Pulse::Menu);
        } else if paused && !self.paused && !input.lock.held() && input.opening.is_none()
            || holds != self.keyboard_holds
        {
            self.play(Pulse::Overview);
        } else if back != self.back_pulses && !input.dark() && !input.lock.held() {
            self.play(Pulse::Back);
        } else if input.pin.refusals != self.pin.1 || input.finger.refusals != self.finger.1 {
            self.play(Pulse::Refusal);
        } else if input.pin.keys != self.pin.0 || input.finger.rights != self.finger.0 {
            self.play(Pulse::Key);
        } else if input.plugged && self.unplugged.is_some_and(|t| t.elapsed() > RECONNECT) {
            self.play(Pulse::Charger);
        }
        self.unplugged = (!input.plugged).then(|| self.unplugged.unwrap_or_else(Instant::now));
        self.pin = (input.pin.keys, input.pin.refusals);
        self.finger = (input.finger.rights, input.finger.refusals);
        self.back_pulses = back;
        self.keyboard_holds = holds;
        self.paused = paused;
        self.menu = menu;
    }
}

/// linux/input.h: struct ff_effect with its periodic member. The evdev crate
/// has no custom effects.
#[repr(C)]
struct Custom {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    /// ms
    length: u16,
    delay: u16,
    _pad: u16,
    waveform: u16,
    period: u16,
    magnitude: i16,
    offset: i16,
    phase: u16,
    envelope: [u16; 4],
    data_len: u32,
    data: *const i16,
}
const _: () = assert!(size_of::<Custom>() == 48);
const FF_PERIODIC: u16 = 0x51;
const UPLOAD: ioctl::Opcode = opcode::write::<Custom>(b'E', 0x80);

/// The bank and the index of a waveform are the driver's custom data.
fn upload_wave(device: &Device, index: i16, percent: u8) -> io::Result<u16> {
    const WAVETABLE: i16 = 0;
    let data = [WAVETABLE, index];
    let mut effect = Custom {
        kind: FF_PERIODIC,
        id: -1,
        direction: 0,
        trigger: [0; 2],
        // Longer than the click, so it only tells the driver when the firmware
        // is free again: a later effect needs no stop before it.
        length: 40,
        delay: 0,
        _pad: 0,
        waveform: FFEffectCode::FF_CUSTOM.0,
        period: 0,
        magnitude: (i32::from(i16::MAX) * i32::from(percent) / 100) as i16,
        offset: 0,
        phase: 0,
        envelope: [0; 4],
        data_len: data.len() as u32,
        data: data.as_ptr(),
    };
    // SAFETY: an event device; the kernel copies `data` during the call and
    // stores the new effect's number in `effect`.
    unsafe { ioctl::ioctl(device.as_fd(), Updater::<UPLOAD, _>::new(&mut effect))? };
    Ok(effect.id as u16)
}
