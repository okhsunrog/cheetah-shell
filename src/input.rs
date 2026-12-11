use crate::{gesture::Lift, shade::Shade};
use smithay::backend::{
    input::{
        AbsolutePositionEvent, ButtonState, InputEvent, KeyState, KeyboardKeyEvent,
        PointerButtonEvent, TouchEvent, TouchSlot,
    },
    winit::WinitEvent,
};
use smithay::reexports::winit::keyboard::{Key, NamedKey};
use std::time::Instant;

pub enum ShellEvent {
    Tap([f64; 2], bool),
    Page(i32),
    Key(String),
}
enum Contact {
    Navigation,
    Home([f64; 2]),
    Shade { start: [f64; 2], open: bool },
}
pub struct Input {
    pub lift: Lift,
    pub shade: Shade,
    pub events: Vec<ShellEvent>,
    pub viewport: [f64; 4],
    pointer: [f64; 2],
    touch_slot: Option<TouchSlot>,
    contact: Option<Contact>,
    moved: bool,
    pub handle_top: f64,
    pub redraw: bool,
    pub close: bool,
}
impl Input {
    pub fn new() -> Self {
        Self {
            lift: Lift::default(),
            shade: Shade::default(),
            events: vec![],
            viewport: [0., 0., 1., 1.],
            pointer: [0.; 2],
            touch_slot: None,
            contact: None,
            moved: false,
            handle_top: 1.,
            redraw: true,
            close: false,
        }
    }
    fn content(&self, x: f64, y: f64) -> [f64; 2] {
        let [l, t, w, h] = self.viewport;
        [(x - l) / w, (y - t) / h]
    }
    fn down(&mut self, p: [f64; 2], now: Instant) {
        if self.contact.is_some() {
            return;
        }
        self.moved = false;
        self.contact = Some(if p[1] < 0. || self.shade.captures(p[1]) {
            let open = self.shade.position >= 0.99;
            self.shade.begin(p[1], now);
            Contact::Shade { start: p, open }
        } else if self.lift.home_visible() && p[1] < self.handle_top {
            Contact::Home(p)
        } else {
            self.lift.down(p[0], p[1], now);
            Contact::Navigation
        });
    }
    fn motion(&mut self, p: [f64; 2], now: Instant) {
        let start = match self.contact {
            Some(Contact::Shade { start, .. }) => {
                self.shade.motion(p[1]);
                start
            }
            Some(Contact::Home(start)) => start,
            Some(Contact::Navigation) => {
                self.lift.motion(p[0], p[1], now);
                self.redraw = true;
                return;
            }
            None => return,
        };
        self.moved |= (start[0] - p[0]).abs() > 0.025 || (start[1] - p[1]).abs() > 0.016;
    }
    fn up(&mut self, now: Instant) {
        let p = self.pointer;
        match self.contact.take() {
            Some(Contact::Shade { open, .. }) => {
                self.shade.end(p[1], now);
                if open && !self.moved && p[1] >= 0. {
                    self.events.push(ShellEvent::Tap(p, true));
                }
            }
            Some(Contact::Home(start)) => {
                if !self.moved {
                    self.events.push(ShellEvent::Tap(p, false));
                } else if (p[0] - start[0]).abs() > 0.12
                    && (p[0] - start[0]).abs() > (p[1] - start[1]).abs()
                {
                    self.events
                        .push(ShellEvent::Page(if p[0] < start[0] { 1 } else { -1 }));
                }
            }
            Some(Contact::Navigation) => self.lift.up(now),
            None => {}
        }
        self.redraw = true;
    }
    fn cancel(&mut self, now: Instant) {
        match self.contact.take() {
            Some(Contact::Shade { .. }) => self.shade.cancel(now),
            Some(Contact::Navigation) => self.lift.cancel(),
            _ => {}
        }
        self.touch_slot = None;
        self.redraw = true;
    }
    pub fn handle(&mut self, event: WinitEvent) {
        let now = Instant::now();
        let old = (self.shade.position, self.lift.progress, self.lift.row);
        match event {
            WinitEvent::CloseRequested => self.close = true,
            WinitEvent::Focus(false) => self.cancel(now),
            WinitEvent::Resized { .. } => self.cancel(now),
            WinitEvent::Redraw => self.redraw = true,
            WinitEvent::Input(InputEvent::TouchDown { event })
                if self.touch_slot.is_none() && self.contact.is_none() =>
            {
                self.touch_slot = Some(event.slot());
                self.pointer = self.content(event.x_transformed(1), event.y_transformed(1));
                self.down(self.pointer, now);
            }
            WinitEvent::Input(InputEvent::TouchMotion { event })
                if self.touch_slot == Some(event.slot()) =>
            {
                self.pointer = self.content(event.x_transformed(1), event.y_transformed(1));
                self.motion(self.pointer, now);
            }
            WinitEvent::Input(InputEvent::TouchUp { event })
                if self.touch_slot == Some(event.slot()) =>
            {
                self.touch_slot = None;
                self.up(now);
            }
            WinitEvent::Input(InputEvent::TouchCancel { event })
                if self.touch_slot == Some(event.slot()) =>
            {
                self.cancel(now)
            }
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event })
                if self.touch_slot.is_none() =>
            {
                self.pointer = self.content(event.x_transformed(1), event.y_transformed(1));
                self.motion(self.pointer, now);
            }
            WinitEvent::Input(InputEvent::PointerButton { event })
                if self.touch_slot.is_none() && event.button_code() == 0x110 =>
            {
                if event.state() == ButtonState::Pressed {
                    self.down(self.pointer, now)
                } else {
                    self.up(now)
                }
            }
            WinitEvent::Input(InputEvent::Keyboard { event })
                if event.state() == KeyState::Pressed =>
            {
                if event.logical_key == Key::Named(NamedKey::Escape) && self.shade.position > 0. {
                    self.shade.close(now);
                    self.redraw = true;
                } else if self.shade.position == 0. && self.lift.home_visible() {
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
                        self.events.push(ShellEvent::Key(text));
                        self.redraw = true;
                    }
                }
            }
            _ => {}
        }
        self.redraw |= old != (self.shade.position, self.lift.progress, self.lift.row);
    }
}
