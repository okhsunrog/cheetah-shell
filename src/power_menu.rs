//! The power key and the menu a hold opens: sleep, restart and power off.
//! A short press still toggles the display, on release once a hold can
//! follow. The menu is modal below the volume panel. Together with volume
//! down it takes a picture of the screen instead.
use crate::panel::{Rect, rect};
use std::time::{Duration, Instant};

/// A shorter press toggles the display.
pub const HOLD: Duration = Duration::from_millis(500);
/// How long volume down waits for the power key before it changes the volume.
pub const CHORD: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Sleep,
    Shutdown(ShutdownKind),
}

/// Only these actions can reach the one-shot logind shutdown path.
/// Sleep must go through ManualSleep and its external power checks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShutdownKind {
    Restart,
    PowerOff,
}

impl Choice {
    pub const ALL: [Self; 3] = [
        Self::Sleep,
        Self::Shutdown(ShutdownKind::Restart),
        Self::Shutdown(ShutdownKind::PowerOff),
    ];

    pub fn index(self) -> i32 {
        match self {
            Self::Sleep => 0,
            Self::Shutdown(ShutdownKind::Restart) => 1,
            Self::Shutdown(ShutdownKind::PowerOff) => 2,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyAction {
    None,
    Toggle,
    Menu,
    /// Volume down was meant alone, and may still be held.
    VolumeDown {
        held: bool,
    },
    Screenshot,
}

/// Two keys that mean something else together. One waits at a time.
#[derive(Default)]
pub struct Key {
    /// When a press of the power key becomes a hold.
    hold: Option<Instant>,
    /// Until when volume down waits for the power key.
    volume: Option<Instant>,
}

impl Key {
    /// A dark or locked display has no menu: act on the press itself. Ask
    /// `poll` first for a volume step that is due.
    pub fn press(&mut self, at: Instant, immediate: bool) -> KeyAction {
        self.hold = None;
        if immediate {
            return KeyAction::Toggle;
        }
        if self.volume.take().is_some() {
            return KeyAction::Screenshot;
        }
        self.hold = Some(at + HOLD);
        KeyAction::None
    }

    /// Nor are there pictures of a dark or locked display.
    pub fn press_volume_down(&mut self, at: Instant, immediate: bool) -> KeyAction {
        if immediate {
            return KeyAction::VolumeDown { held: true };
        }
        if self.hold.take().is_some() {
            return KeyAction::Screenshot;
        }
        self.volume = Some(at + CHORD);
        KeyAction::None
    }

    pub fn release_volume_down(&mut self) -> KeyAction {
        match self.volume.take() {
            Some(_) => KeyAction::VolumeDown { held: false },
            None => KeyAction::None,
        }
    }

    /// The event loop can deliver a long press and its release together.
    pub fn release(&mut self, at: Instant) -> KeyAction {
        match self.hold.take() {
            Some(due) if at >= due => KeyAction::Menu,
            Some(_) => KeyAction::Toggle,
            None => KeyAction::None,
        }
    }

    /// Open the menu while the key is still down. Also ends a press whose
    /// device disappeared without a release.
    pub fn poll(&mut self, now: Instant) -> KeyAction {
        if self.hold.is_some_and(|due| now >= due) {
            self.hold = None;
            KeyAction::Menu
        } else if self.volume.is_some_and(|due| now >= due) {
            self.volume = None;
            KeyAction::VolumeDown { held: true }
        } else {
            KeyAction::None
        }
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        let due = [self.hold, self.volume].into_iter().flatten().min()?;
        Some(due.saturating_duration_since(now))
    }
}

/// What input needs to know about the open menu.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Menu {
    #[default]
    Ready,
    Busy,
}

// One sprite per choice, 2 dp of clear margin around each visible button.
// Three of them fill the strip between the banner sprite and the drawer.
const CELL: [f64; 2] = [136., 74.];
const GAP: f64 = 6.;
const HEIGHT: f64 = 3. * CELL[1] + 2. * GAP;

/// The cells in dp from the top left corner of the work area: `[x, y]`.
pub fn cells_dp(width: f64, height: f64) -> [[f64; 2]; 3] {
    // Reserve the right edge even with the slider hidden. A volume key
    // cannot move a live power action under a finger.
    let top = ((height - HEIGHT) / 2.).max(8.);
    let x = ((width - CELL[0]) / 2.)
        .min(width - CELL[0] - crate::system::VOLUME_RAIL_DP - GAP)
        .max(0.);
    [0., 1., 2.].map(|i| [x, top + i * (CELL[1] + GAP)])
}

/// The cells on the output. Their size matches `sources` to the pixel.
pub fn cells(app: Rect, scale: f64) -> [Rect; 3] {
    let px = |dp: f64| (dp * scale).round() as i32;
    cells_dp(f64::from(app.size.w) / scale, f64::from(app.size.h) / scale).map(|[x, y]| {
        rect(
            app.loc.x + px(x),
            app.loc.y + px(y),
            px(CELL[0]),
            px(CELL[1]),
        )
    })
}

/// The cells in the sprite atlas, below the notification banner.
pub fn sources(a: &crate::shell_ui::Atlas) -> [Rect; 3] {
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let base = a.pw.max(px(240.));
    // Whole pixels per cell: rounding each origin on its own can overlap
    // two neighbours. The clear margin absorbs the fraction against Slint.
    let width = px(CELL[0]);
    [0, 1, 2].map(|i| rect(base + px(70.) + i * width, px(397.), width, px(CELL[1])))
}

type Reply = std::sync::mpsc::Receiver<anyhow::Result<()>>;

/// Longer than logind's inhibitor delay and the stop of this session.
const ACCEPTED: Duration = Duration::from_secs(30);

fn request(choice: ShutdownKind, services: &crate::services::Services) -> Reply {
    services.request(move |bus| async move {
        let method = match choice {
            ShutdownKind::Restart => "Reboot",
            ShutdownKind::PowerOff => "PowerOff",
        };
        let connection = bus.get().await?;
        let manager = zbus::Proxy::new(
            &connection,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        // Not interactive: there is nobody to ask on this display.
        manager.call::<_, _, ()>(method, &(false,)).await?;
        Ok(())
    })
}

/// A restart or power off handed to logind. It is sent once and never retried.
#[derive(Default)]
pub enum Shutdown {
    #[default]
    Idle,
    Waiting(ShutdownKind, Reply),
    /// logind accepted. The menu stays as it is while the system goes down,
    /// and is released if that did not happen.
    Accepted(ShutdownKind, Instant),
    Failed(ShutdownKind, Instant),
}

impl Shutdown {
    pub fn start(&mut self, choice: ShutdownKind, services: &crate::services::Services) {
        self.start_with(choice, |c| request(c, services));
    }

    fn start_with(&mut self, choice: ShutdownKind, send: impl FnOnce(ShutdownKind) -> Reply) {
        if matches!(self, Self::Idle | Self::Failed(..)) {
            *self = Self::Waiting(choice, send(choice));
        }
    }

    /// Return true when the state changed.
    pub fn step(&mut self, now: Instant) -> bool {
        use std::sync::mpsc::TryRecvError;
        match self {
            Self::Waiting(choice, reply) => {
                let choice = *choice;
                match reply.try_recv() {
                    Err(TryRecvError::Empty) => return false,
                    Ok(Ok(())) => *self = Self::Accepted(choice, now + ACCEPTED),
                    result => {
                        tracing::warn!(?choice, ?result, "logind refused");
                        *self = Self::Failed(choice, now + Duration::from_secs(3));
                    }
                }
                true
            }
            Self::Accepted(_, until) | Self::Failed(_, until) if now >= *until => {
                *self = Self::Idle;
                true
            }
            _ => false,
        }
    }

    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        match self {
            Self::Accepted(_, until) | Self::Failed(_, until) => {
                Some(until.saturating_duration_since(now))
            }
            _ => None,
        }
    }

    pub fn busy(&self) -> Option<ShutdownKind> {
        match self {
            Self::Waiting(choice, _) | Self::Accepted(choice, _) => Some(*choice),
            _ => None,
        }
    }

    pub fn failed(&self) -> Option<ShutdownKind> {
        match self {
            Self::Failed(choice, _) => Some(*choice),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_press_toggles_on_release_and_a_hold_opens_the_menu_once() {
        let t = Instant::now();
        let mut key = Key::default();
        assert_eq!(key.press(t, false), KeyAction::None);
        assert_eq!(key.timeout(t), Some(HOLD));
        assert_eq!(key.poll(t + HOLD / 2), KeyAction::None);
        assert_eq!(key.release(t + HOLD / 2), KeyAction::Toggle);
        assert_eq!(key.timeout(t), None);
        assert_eq!(key.release(t + HOLD), KeyAction::None);

        assert_eq!(key.press(t, false), KeyAction::None);
        assert_eq!(key.poll(t + HOLD), KeyAction::Menu);
        assert_eq!(key.poll(t + 2 * HOLD), KeyAction::None);
        assert_eq!(key.release(t + 2 * HOLD), KeyAction::None);
    }

    #[test]
    fn a_dark_or_locked_display_acts_on_the_press() {
        let t = Instant::now();
        let mut key = Key::default();
        assert_eq!(key.press(t, true), KeyAction::Toggle);
        assert_eq!(key.timeout(t), None);
        assert_eq!(key.poll(t + HOLD), KeyAction::None);
        assert_eq!(key.release(t + HOLD), KeyAction::None);
    }

    #[test]
    fn a_long_press_delivered_late_with_its_release_is_still_a_hold() {
        let t = Instant::now();
        let mut key = Key::default();
        key.press(t, false);
        assert_eq!(key.release(t + HOLD), KeyAction::Menu);
        assert_eq!(key.poll(t + HOLD), KeyAction::None);
    }

    #[test]
    fn both_keys_take_one_picture_in_either_order_and_nothing_else() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut key = Key::default();
        assert_eq!(key.press(t, false), KeyAction::None);
        // The menu is not open yet.
        let late = t + HOLD - ms(1);
        assert_eq!(key.press_volume_down(late, false), KeyAction::Screenshot);
        for _ in 0..2 {
            assert_eq!(key.timeout(late), None);
            assert_eq!(key.poll(t + 4 * HOLD), KeyAction::None);
            assert_eq!(key.release(t + 4 * HOLD), KeyAction::None);
            assert_eq!(key.release_volume_down(), KeyAction::None);
            // The other key first.
            assert_eq!(key.press_volume_down(t, false), KeyAction::None);
            assert_eq!(key.timeout(t), Some(CHORD));
            assert_eq!(key.press(t + ms(100), false), KeyAction::Screenshot);
        }
    }

    #[test]
    fn volume_down_alone_only_starts_a_little_later() {
        let t = Instant::now();
        let mut key = Key::default();
        assert_eq!(key.press_volume_down(t, false), KeyAction::None);
        assert_eq!(key.poll(t + CHORD / 2), KeyAction::None);
        let once = KeyAction::VolumeDown { held: false };
        assert_eq!(key.release_volume_down(), once);
        assert_eq!(key.press_volume_down(t, false), KeyAction::None);
        let held = KeyAction::VolumeDown { held: true };
        assert_eq!(key.poll(t + CHORD), held);
        assert_eq!(key.release_volume_down(), KeyAction::None);
        // A power key long after that is one of its own.
        assert_eq!(key.press(t + 2 * CHORD, false), KeyAction::None);
        assert_eq!(key.release(t + 3 * CHORD), KeyAction::Toggle);
        // In the dark there is nothing to wait for.
        assert_eq!(key.press_volume_down(t, true), held);
        assert_eq!(key.press(t, true), KeyAction::Toggle);
    }

    #[test]
    fn the_column_stays_on_short_and_narrow_outputs() {
        for (w, h) in [(411., 850.), (850., 411.), (240., 260.), (120., 100.)] {
            let cells = cells_dp(w, h);
            assert!(cells[0][0] >= 0.);
            assert!(cells[0][1] >= 8.);
            for pair in cells.windows(2) {
                assert_eq!(pair[1][1] - pair[0][1], CELL[1] + GAP);
            }
            if h >= HEIGHT + 16. {
                assert!(cells[2][1] + CELL[1] <= h - 8.);
            }
        }
    }

    #[test]
    fn sprites_and_their_destinations_have_the_same_size() {
        use crate::panel::{Panel, Rotation};
        for rotation in [Rotation::Upright, Rotation::Right] {
            for size in [(1440, 3120), (1080, 2340)] {
                let p = Panel::new(size.into(), rotation, false);
                let a = crate::shell_ui::Atlas::new(&p);
                let src = sources(&a);
                let dst = cells(p.app, a.scale);
                for (s, d) in src.iter().zip(dst) {
                    assert_eq!(s.size, d.size);
                    assert!(s.loc.x + s.size.w <= a.width && s.loc.y + s.size.h <= a.top);
                    assert!(p.app.contains_rect(d));
                }
                assert!(src[0].loc.x + src[0].size.w <= src[1].loc.x);
                assert!(src[1].loc.x + src[1].size.w <= src[2].loc.x);
            }
        }
    }

    fn reply(result: anyhow::Result<()>) -> Reply {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(result).unwrap();
        rx
    }

    #[test]
    fn a_shutdown_is_sent_once_and_a_refusal_clears_after_three_seconds() {
        let now = Instant::now();
        let mut shutdown = Shutdown::default();
        let mut sent = vec![];
        assert!(shutdown.busy().is_none());
        shutdown.start_with(ShutdownKind::Restart, |c| {
            sent.push(c);
            reply(Ok(()))
        });
        shutdown.start_with(ShutdownKind::PowerOff, |_| panic!("already waiting"));
        assert_eq!(shutdown.busy(), Some(ShutdownKind::Restart));
        assert!(shutdown.step(now));
        assert!(matches!(
            shutdown,
            Shutdown::Accepted(ShutdownKind::Restart, _)
        ));
        shutdown.start_with(ShutdownKind::PowerOff, |_| panic!("already accepted"));
        assert!(!shutdown.step(now + ACCEPTED / 2));
        assert_eq!(shutdown.busy(), Some(ShutdownKind::Restart));
        assert_eq!(sent, [ShutdownKind::Restart]);
        // Still running after all: the menu must not stay blocked.
        assert!(shutdown.step(now + ACCEPTED));
        assert!(shutdown.busy().is_none());

        let mut shutdown = Shutdown::default();
        shutdown.start_with(ShutdownKind::PowerOff, |_| {
            reply(Err(anyhow::anyhow!("denied")))
        });
        assert!(shutdown.step(now));
        assert_eq!(shutdown.failed(), Some(ShutdownKind::PowerOff));
        assert_eq!(shutdown.timeout(now), Some(Duration::from_secs(3)));
        assert!(!shutdown.step(now + Duration::from_secs(2)));
        assert!(shutdown.step(now + Duration::from_secs(3)));
        assert!(matches!(shutdown, Shutdown::Idle));
    }
}
