//! Translate libinput and winit events into one shell input path.
use super::{ButtonState, KeyState, Keycode, NamedKey, Reason, ShellEvent, ShellState, Touch};
use crate::focus::KeyboardTarget;
use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Event, InputBackend, InputEvent, KeyboardKeyEvent,
            PointerButtonEvent, TouchEvent,
        },
        winit::WinitEvent,
    },
    reexports::winit::keyboard::Key,
    utils::{Clock, Monotonic},
};
use std::time::{Duration, Instant};

// Both Smithay backends timestamp input on CLOCK_MONOTONIC. libinput can
// deliver a whole batch after rendering a frame. Preserve the finger's timing.
pub(crate) fn event_instant(time_us: u64) -> Instant {
    let now = Instant::now();
    let age = Clock::<Monotonic>::new()
        .now()
        .as_micros()
        .saturating_sub(time_us);
    now.checked_sub(Duration::from_micros(age)).unwrap_or(now)
}

impl ShellState {
    fn touch_input<B: InputBackend>(&mut self, event: InputEvent<B>) {
        let (sample, us) = match event {
            InputEvent::TouchDown { event } => (
                Touch::Down(
                    event.slot(),
                    [event.x_transformed(1), event.y_transformed(1)],
                ),
                event.time(),
            ),
            InputEvent::TouchMotion { event } => (
                Touch::Motion(
                    event.slot(),
                    [event.x_transformed(1), event.y_transformed(1)],
                ),
                event.time(),
            ),
            InputEvent::TouchUp { event } => (Touch::Up(event.slot()), event.time()),
            InputEvent::TouchCancel { event } => (Touch::Cancel, event.time()),
            InputEvent::TouchFrame { .. } => (Touch::Frame, 0),
            _ => return,
        };
        let now = if matches!(sample, Touch::Frame) {
            Instant::now()
        } else {
            event_instant(us)
        };
        self.touch(sample, us, self.motion_time(now));
    }
    #[cfg(feature = "phone")]
    pub fn hardware(
        &mut self,
        event: InputEvent<smithay::backend::libinput::LibinputInputBackend>,
    ) {
        // The volume and power keys are keyboards too.
        let letters =
            |device: &smithay::reexports::input::Device| device.keyboard_has_key(30) == Ok(true);
        match &event {
            InputEvent::DeviceAdded { device } if letters(device) => {
                tracing::info!(name = %device.name(), "keyboard attached");
                self.hardware_keyboards += 1;
            }
            InputEvent::DeviceRemoved { device } if letters(device) => {
                self.hardware_keyboards = self.hardware_keyboards.saturating_sub(1);
            }
            _ => {}
        }
        // A headset in a pocket says nothing about the display.
        if let InputEvent::Keyboard { event } = &event
            && self.media_key(event.key_code(), event.state())
        {
            return;
        }
        self.router.activity = true;
        if let InputEvent::Keyboard { event } = event {
            let code = event.key_code().raw();
            if (122..=124).contains(&code) {
                if code == 124 {
                    self.power_key(
                        event.state() == KeyState::Pressed,
                        event_instant(event.time()),
                    );
                } else {
                    self.volume_key(
                        if code == 122 { -1 } else { 1 },
                        event.state() == KeyState::Pressed,
                        event_instant(event.time()),
                    );
                }
                return;
            }
            self.forward_key(event.key_code(), event.state(), event.time_msec());
        } else {
            self.touch_input(event);
        }
    }
    /// The keys of a headset or a keyboard for the player. No window gets them,
    /// and they work in the dark and at a locked display too.
    pub fn media_key(&mut self, code: Keycode, state: KeyState) -> bool {
        // xkb counts from 8.
        let code = code.raw().checked_sub(8);
        let Some(command) = code.and_then(crate::media::Command::from_key) else {
            return false;
        };
        if state == KeyState::Pressed {
            self.media_orders.push(crate::media::Order::Key(command));
        }
        true
    }
    /// The hardware key, also driven by the test socket.
    pub fn power_key(&mut self, pressed: bool, at: Instant) {
        self.router.activity = true;
        let at = self.motion_time(at);
        let due = self.router.power_key.poll(at);
        self.power_key_action(due, at);
        let action = if pressed {
            self.router.volume_key = None;
            self.router
                .power_key
                .press(at, self.dark() || self.lock.held())
        } else {
            self.router.power_key.release(at)
        };
        self.power_key_action(action, at);
    }
    /// The same for the volume keys. Down may belong to the power key.
    pub fn volume_key(&mut self, step: i32, pressed: bool, at: Instant) {
        let at = self.motion_time(at);
        if step > 0 {
            if pressed {
                self.step_volume(step, true);
            }
        } else {
            let action = if pressed {
                let immediate = self.dark() || self.lock.held();
                self.router.power_key.press_volume_down(at, immediate)
            } else {
                self.router.power_key.release_volume_down()
            };
            self.power_key_action(action, at);
        }
        if !pressed && self.router.volume_key.is_some_and(|(s, _, _)| s == step) {
            self.router.volume_key = None;
        }
    }
    fn step_volume(&mut self, step: i32, held: bool) {
        self.router.events.push(ShellEvent::Volume(step));
        let now = Instant::now();
        // Stop even if a device disappears without a release.
        self.router.volume_key = held.then_some((
            step,
            now + Duration::from_millis(400),
            now + Duration::from_secs(3),
        ));
    }
    /// Call on every pass of the event loop: the hold has no event of its own.
    pub fn poll_power_key(&mut self, now: Instant) {
        let now = self.motion_time(now);
        let action = self.router.power_key.poll(now);
        self.power_key_action(action, now);
    }
    fn power_key_action(&mut self, action: crate::power_menu::KeyAction, now: Instant) {
        use crate::power_menu::KeyAction;
        match action {
            KeyAction::None => {}
            KeyAction::Toggle => self.router.power_toggle = !self.router.power_toggle,
            KeyAction::Menu => self.show_power_menu(now),
            KeyAction::VolumeDown { held } => self.step_volume(-1, held),
            // The cover shows nothing worth a picture.
            KeyAction::Screenshot if self.covered() => {}
            KeyAction::Screenshot => {
                self.screenshot = true;
                self.requests.request(Reason::Output);
            }
        }
    }
    pub fn handle(&mut self, event: WinitEvent) {
        let wall = Instant::now();
        let now = self.motion_time(wall);
        self.router.activity |= matches!(event, WinitEvent::Input(_));
        match event {
            WinitEvent::CloseRequested => self.close = true,
            WinitEvent::Focus(false) => self.cancel(now),
            WinitEvent::Resized { .. } => {
                self.cancel(now);
                self.requests.request(Reason::Output);
            }
            WinitEvent::Redraw => self.requests.request(Reason::Output),
            WinitEvent::Input(
                event @ (InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TouchUp { .. }
                | InputEvent::TouchCancel { .. }
                | InputEvent::TouchFrame { .. }),
            ) => self.touch_input(event),
            WinitEvent::Input(InputEvent::Keyboard { event })
                if self.playground.is_some()
                    && matches!(
                        event.logical_key,
                        Key::Named(
                            NamedKey::F1
                                | NamedKey::F2
                                | NamedKey::F3
                                | NamedKey::F4
                                | NamedKey::F5
                                | NamedKey::F6
                                | NamedKey::F7
                                | NamedKey::F8
                                | NamedKey::F9
                                | NamedKey::F10
                                | NamedKey::F11
                                | NamedKey::F12
                        )
                    ) =>
            {
                if event.state() == KeyState::Pressed
                    && let Key::Named(key) = event.logical_key
                {
                    self.playground_key(key, wall);
                }
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if self.playground.is_some() =>
            {
                self.playground_pointer(
                    Some([event.x_transformed(1), event.y_transformed(1)]),
                    event.time(),
                    None,
                );
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if self.playground.is_some() && event.button_code() == 0x110 =>
            {
                self.playground_pointer(
                    None,
                    event.time(),
                    Some(event.state() == ButtonState::Pressed),
                );
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if !self.router.touching() =>
            {
                self.router.pointer = self.content(event.x_transformed(1), event.y_transformed(1));
                self.motion(self.router.pointer, event_instant(event.time()));
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if !self.router.touching() && event.button_code() == 0x110 =>
            {
                if event.state() == ButtonState::Pressed {
                    if !std::mem::take(&mut self.dimmed) {
                        self.down(self.router.pointer, event_instant(event.time()))
                    }
                } else {
                    self.up(event_instant(event.time()))
                }
            }
            WinitEvent::Input(InputEvent::Keyboard { event })
                if matches!(
                    event.logical_key,
                    Key::Named(NamedKey::AudioVolumeDown | NamedKey::AudioVolumeUp)
                ) =>
            {
                if event.state() == KeyState::Pressed {
                    let step = if event.logical_key == Key::Named(NamedKey::AudioVolumeUp) {
                        1
                    } else {
                        -1
                    };
                    self.router.events.push(ShellEvent::Volume(step));
                }
            }
            WinitEvent::Input(InputEvent::Keyboard { event }) => {
                if self.media_key(event.key_code(), event.state()) {
                } else if event.state() == KeyState::Released
                    || self.keyboard_target() != KeyboardTarget::Shell
                {
                    self.forward_key(event.key_code(), event.state(), event.time_msec());
                } else if event.logical_key == Key::Named(NamedKey::Escape) {
                    self.escape(now);
                } else if !self.shade.engaged()
                    && (self.drawer.position >= 0.99 || self.settings_active())
                {
                    let special = match event.logical_key {
                        Key::Named(NamedKey::Backspace) => Some(slint::platform::Key::Backspace),
                        Key::Named(NamedKey::Delete) => Some(slint::platform::Key::Delete),
                        Key::Named(NamedKey::ArrowLeft) => Some(slint::platform::Key::LeftArrow),
                        Key::Named(NamedKey::ArrowRight) => Some(slint::platform::Key::RightArrow),
                        _ => None,
                    };
                    let text = special.map(|k| char::from(k).to_string()).or_else(|| {
                        event
                            .text
                            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    });
                    if let Some(text) = text {
                        self.router.events.push(ShellEvent::Key(text));
                        self.requests.request(Reason::Shell);
                    }
                }
            }
            _ => {}
        }
    }
}
