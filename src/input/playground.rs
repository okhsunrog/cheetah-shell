//! Nested-only inspection controls. The animation clock must not alter protocol,
//! scheduler, service or hardware timestamps.
use super::*;

const STEP: Duration = Duration::from_nanos(8_333_333);

pub struct Playground {
    anchor: Instant,
    motion: Instant,
    paused: bool,
    slow: bool,
    step_pending: bool,
    pointer: [f64; 2],
    pressed: bool,
    title: String,
    parameter: usize,
    pub overlay: diagnostics::Mode,
    pub rotation: crate::panel::Rotation,
    pub(super) recorder: super::record::Recorder,
}

impl Playground {
    pub fn new(now: Instant) -> Self {
        Self {
            anchor: now,
            motion: now,
            paused: false,
            slow: false,
            step_pending: false,
            pointer: [0.; 2],
            pressed: false,
            title: String::new(),
            parameter: 0,
            overlay: Default::default(),
            rotation: crate::panel::Rotation::Upright,
            recorder: super::record::Recorder::Off,
        }
    }

    pub(super) fn at(&self, wall: Instant) -> Instant {
        if self.paused {
            self.motion
        } else {
            let dt = wall.saturating_duration_since(self.anchor);
            self.motion + if self.slow { dt / 4 } else { dt }
        }
    }

    pub(super) fn set_time(&mut self, wall: Instant, paused: bool, delta: Duration) {
        self.rebase(wall);
        self.paused = paused;
        self.motion += delta;
        if !delta.is_zero() {
            self.add(self.motion, cheetah_shell::recording::Event::Tick);
        }
        self.step_pending = true;
    }

    fn rebase(&mut self, wall: Instant) {
        self.motion = self.at(wall);
        self.anchor = wall;
    }
}

impl ShellState {
    pub fn motion_time(&self, now: Instant) -> Instant {
        self.playground.as_ref().map_or(now, |p| p.at(now))
    }

    pub fn motion_running(&self) -> bool {
        self.playground.as_ref().is_none_or(|p| !p.paused)
    }

    pub fn hold_wait(&self, wall: Instant) -> Option<Duration> {
        if !self.motion_running() {
            return None;
        }
        let now = self.motion_time(wall);
        let handle = self
            .router
            .handle_hold
            .map(|due| due.saturating_duration_since(now));
        let wait = self
            .wm
            .lift
            .hold_timeout(now)
            .into_iter()
            .chain(handle)
            .min()?;
        Some(if self.playground.as_ref().is_some_and(|p| p.slow) {
            wait * 4
        } else {
            wait
        })
    }

    pub fn take_step(&mut self) -> bool {
        self.playground
            .as_mut()
            .is_some_and(|p| std::mem::take(&mut p.step_pending))
    }

    pub fn update_title(&mut self, window: &smithay::reexports::winit::window::Window) {
        let Some(p) = &mut self.playground else {
            return;
        };
        let speed = if p.paused {
            "paused"
        } else if p.slow {
            "¼×"
        } else {
            "1×"
        };
        let name = crate::gesture::Tuning::PARAMETERS[p.parameter];
        let value = self.wm.lift.tuning.value(name).unwrap();
        let overlay = p.overlay.name();
        let title = format!(
            "Cheetah {speed} · overlay {overlay} · {name} {value:.2} · lift {:.2} · row {:.2} · drawer {:.2} · shade {:.2}",
            self.wm.lift.progress, self.wm.lift.row, self.drawer.position, self.shade.position
        );
        if title != p.title {
            window.set_title(&title);
            p.title = title;
        }
    }

    pub(super) fn playground_key(&mut self, key: NamedKey, wall: Instant) -> bool {
        use NamedKey::*;
        let Some(p) = &mut self.playground else {
            return false;
        };
        use cheetah_shell::recording::{Event, Scene};
        let t = p.at(wall);
        match key {
            F9 => p.overlay = p.overlay.next(),
            F10 => p.parameter = (p.parameter + 1) % crate::gesture::Tuning::PARAMETERS.len(),
            F11 | F12 => {
                let name = crate::gesture::Tuning::PARAMETERS[p.parameter];
                let tuning = &mut self.wm.lift.tuning;
                let value = tuning.value(name).unwrap();
                let _ = tuning.set(name, if key == F11 { value / 1.1 } else { value * 1.1 });
            }
            F6 | F7 | F8 => {
                p.rebase(wall);
                match key {
                    F6 => p.paused = !p.paused,
                    F7 => {
                        p.paused = true;
                        p.motion += STEP;
                        p.add(p.motion, Event::Tick);
                        p.step_pending = true;
                    }
                    _ => {
                        p.slow = !p.slow;
                        p.paused = false;
                    }
                }
            }
            F1 | F2 | F3 | F4 | F5 => {
                p.add(
                    t,
                    Event::Scene(match key {
                        F1 => Scene::Home,
                        F2 => Scene::Drawer,
                        F3 => Scene::Shade,
                        F4 => Scene::Overview,
                        _ => Scene::App,
                    }),
                );
                self.cancel(t);
                self.shade = Default::default();
                self.drawer = Default::default();
                self.cards = Default::default();
                match key {
                    F1 => self.wm.lift.go_home(t),
                    F2 => self.drawer.open(t),
                    F3 => self.shade.open(t),
                    F4 => self.wm.lift.center_card(0, t),
                    _ if !self.wm.lift.is_empty() => self.wm.lift.open_app(0, t),
                    _ => {}
                }
            }
            _ => return false,
        }
        if matches!(key, F11 | F12) {
            self.playground
                .as_mut()
                .unwrap()
                .add(t, Event::Tune(self.wm.lift.tuning.values()));
        }
        self.requests.request(Reason::Shell);
        tracing::info!(?key, "playground");
        true
    }

    pub(super) fn playground_pointer(
        &mut self,
        point: Option<[f64; 2]>,
        us: u64,
        pressed: Option<bool>,
    ) {
        let p = self.playground.as_mut().unwrap();
        let slot = Some(i32::MAX as u32).into();
        if let Some(point) = point {
            p.pointer = point;
        }
        let sample = match pressed {
            Some(true) if !p.pressed => {
                p.pressed = true;
                Touch::Down(slot, p.pointer)
            }
            Some(false) if p.pressed => {
                p.pressed = false;
                Touch::Up(slot)
            }
            None if p.pressed => Touch::Motion(slot, p.pointer),
            _ => return,
        };
        let now = self.motion_time(event_instant(us));
        self.touch(sample, us, now);
        self.touch(Touch::Frame, us, now);
    }

    pub(super) fn reset_pointer(&mut self) {
        if let Some(p) = &mut self.playground {
            p.pressed = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pause_step_and_resume_preserve_motion_time() {
        let mut input = ShellState::new(false);
        let start = Instant::now();
        input.playground = Some(Playground::new(start));
        let later = start + Duration::from_secs(10);
        input.playground_key(NamedKey::F6, start);
        input.playground_key(NamedKey::F3, start);
        assert_eq!(input.motion_time(later), start);
        assert!(input.hold_wait(later).is_none());
        input.playground_key(NamedKey::F7, later);
        assert!(input.take_step());
        assert!(!input.take_step());
        let next = input.motion_time(later);
        assert_eq!(next, start + STEP);
        input.shade.tick(next);
        assert!(input.shade.position > 0.);
        input.playground_key(NamedKey::F8, later);
        assert_eq!(input.motion_time(later + STEP * 4), next + STEP);
        input.playground_key(NamedKey::F8, later + STEP * 4);
        assert_eq!(input.motion_time(later + STEP * 5), next + STEP * 2);
    }
}
