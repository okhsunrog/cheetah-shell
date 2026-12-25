//! One client plays both the application and the on-screen keyboard. The
//! server tells them apart by window and role, never by process.
pub(super) mod insets;

use super::layers::PanelClient;
use super::*;
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3 as manager, zwp_text_input_v3 as field,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2 as methods, zwp_input_method_v2 as method,
};

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    clippy::all
)]
mod denial {
    use wayland_client;
    use wayland_protocols::wp::text_input::zv3::client::*;
    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_protocols::wp::text_input::zv3::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("src/server/keyboard/denial-text-input-panel-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("src/server/keyboard/denial-text-input-panel-v1.xml");
}
use denial::{
    denial_text_input_panel_manager_v1::DenialTextInputPanelManagerV1,
    denial_text_input_panel_v1::{self as panel, DenialTextInputPanelV1},
};

pub(super) type Fields = manager::ZwpTextInputManagerV3;
pub(super) type Panels = DenialTextInputPanelManagerV1;
delegate_noop!(Client: ignore DenialTextInputPanelManagerV1);
impl Dispatch<DenialTextInputPanelV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &DenialTextInputPanelV1,
        event: panel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let panel::Event::Dismissed { serial } = event;
        s.dismissals.push(serial);
    }
}
pub(super) type Methods = methods::ZwpInputMethodManagerV2;
delegate_noop!(Client: ignore manager::ZwpTextInputManagerV3);
delegate_noop!(Client: ignore field::ZwpTextInputV3);
delegate_noop!(Client: ignore methods::ZwpInputMethodManagerV2);
delegate_noop!(Client: ignore method::ZwpInputMethodV2);

const HEIGHT: u32 = 240;
const MIDDLE: [f64; 2] = [0.5, 0.5];

struct Typist {
    f: Fixture,
    field: field::ZwpTextInputV3,
    keyboard: PanelClient,
    ms: u64,
}

impl Typist {
    fn new() -> Self {
        Self::speaking(1)
    }

    /// The version of text-input-v3 that the application knows.
    fn speaking(version: usize) -> Self {
        let mut f = Fixture::with_role(Role::Keyboard);
        f.map_fullscreen();
        let q = f.queue.handle();
        let seat = f.client.seat.clone().unwrap();
        f.client
            .methods
            .as_ref()
            .unwrap()
            .get_input_method(&seat, &q, ());
        let field = f.client.fields.as_ref().unwrap()[version - 1].get_text_input(&seat, &q, ());
        let keyboard = f.panel_client(
            layer_shell::Layer::Top,
            layer::Anchor::Left | layer::Anchor::Right | layer::Anchor::Bottom,
            (0, HEIGHT),
            HEIGHT as i32,
            layer::KeyboardInteractivity::None,
        );
        let frame = f.submit();
        assert!(f.server.frames.borrow_mut().complete(frame));
        f.sync();
        Self {
            f,
            field,
            keyboard,
            ms: 0,
        }
    }

    fn enable(&mut self) {
        self.field.enable();
        self.field.commit();
        self.f.sync();
    }

    /// The keyboard as the next frame would have it.
    fn placed(&mut self) -> bool {
        self.f.server.refresh_keyboard(Instant::now());
        let mut panel = self.f.server.panel.unwrap();
        self.f.server.layout_layers(&mut panel);
        let placed = self.f.server.placed_layers().len() == 1;
        // With 34 logical pixels for the handle, which cover the last one.
        assert_eq!(panel.keyboard, if placed { 956 } else { 0 });
        assert_eq!(panel.layer_zone.size, panel.output_size);
        assert_eq!(self.f.server.keyboard_up(), placed);
        placed
    }

    fn drag(&mut self, points: &[[f64; 2]]) {
        let slot = Some(0).into();
        for (i, p) in points.iter().enumerate() {
            self.ms += 10;
            let sample = if i == 0 {
                Touch::Down(slot, *p)
            } else {
                Touch::Motion(slot, *p)
            };
            self.f.send(self.ms, sample);
        }
        self.ms += 10;
        self.f.send(self.ms, Touch::Up(slot));
    }

    fn back(&mut self) -> bool {
        self.f.client.keys.clear();
        self.drag(&[[0.005, 0.3], [0.1, 0.3], [0.4, 0.3]]);
        // evdev's Escape
        self.f
            .client
            .keys
            .iter()
            .any(|e| matches!(e, wl_keyboard::Event::Key { key: 1, .. }))
    }

    fn focus_plan(&mut self) {
        let plan = self.f.input.focus_plan(self.f.server.dialogs(), None);
        self.f.server.apply_focus(&plan, 0);
        self.f.sync();
    }
}

#[test]
fn a_field_with_focus_leaves_the_keyboard_ready_but_out_of_the_layout() {
    let mut t = Typist::new();
    assert!(!t.placed());
    assert_eq!(t.f.client.layer_configures.len(), 1);
    t.enable();
    assert!(!t.placed());
    // Its place belongs to the application.
    t.drag(&[[0.25, 0.9]]);
    let app = t.f.client.surface.clone().unwrap();
    assert!(
        matches!(t.f.client.touch.first(), Some(wl_touch::Event::Down { surface, .. }) if *surface == app)
    );
}

#[test]
fn a_tap_with_an_answer_opens_the_keyboard_and_back_closes_it_first() {
    let mut t = Typist::new();
    t.enable();
    t.drag(&[MIDDLE]);
    assert!(!t.placed());
    t.enable();
    // The field may be about to lose the focus.
    assert!(!t.placed());
    std::thread::sleep(Duration::from_millis(160));
    assert!(t.placed());
    assert!(!t.back());
    assert!(!t.placed());
    assert!(t.back());
    // Typing on a real keyboard is no reason to come back.
    t.field.set_surrounding_text("a".into(), 1, 1);
    t.field.commit();
    t.f.sync();
    assert!(!t.placed());
}

#[test]
fn a_scroll_over_a_field_opens_nothing() {
    let mut t = Typist::new();
    t.drag(&[MIDDLE, [0.5, 0.49], [0.5, 0.4]]);
    t.enable();
    assert!(!t.placed());
}

#[test]
fn the_shade_takes_the_keyboard_and_gives_it_back() {
    let mut t = Typist::new();
    t.drag(&[MIDDLE]);
    t.enable();
    assert!(t.placed());
    t.f.input.shade.open(t.f.start);
    t.focus_plan();
    assert!(!t.placed());
    t.f.input.shade = Default::default();
    t.focus_plan();
    t.enable();
    assert!(t.placed());
}

#[test]
fn a_request_opens_it_without_a_field_and_a_lost_surface_leaves_back_alone() {
    let mut t = Typist::new();
    std::thread::sleep(Duration::from_millis(260));
    t.f.server.toggle_keyboard();
    assert!(t.placed());
    assert_eq!(t.f.server.keyboard_missing(), None);
    t.keyboard.root.attach(None, 0, 0);
    t.keyboard.root.commit();
    t.f.sync();
    assert_eq!(t.f.server.keyboard_missing(), Some(true));
    assert!(!t.placed());
    assert!(t.back());
}

#[test]
fn a_finger_on_a_key_lets_go_when_the_keyboard_leaves() {
    let mut t = Typist::new();
    t.f.show_keyboard();
    assert!(t.placed());
    let mut panel = t.f.server.panel.unwrap();
    t.f.server.layout_layers(&mut panel);
    t.f.server.configure_work_area(&panel);
    t.f.sync();
    t.f.commit_top(*t.f.client.serials.last().unwrap());
    let frame = t.f.submit();
    assert!(t.f.server.frames.borrow_mut().complete(frame));
    t.f.send(500, Touch::Down(Some(0).into(), [0.25, 0.9]));
    assert_eq!(t.f.server.client_contacts(), 1);
    t.f.server.toggle_keyboard();
    assert!(!t.placed());
    t.f.sync();
    assert_eq!(t.f.server.client_contacts(), 0);
    assert!(matches!(
        t.f.client.touch.last(),
        Some(wl_touch::Event::Cancel)
    ));
    // The last frame still shows it. That does not make it touchable.
    t.f.client.touch.clear();
    t.f.send(600, Touch::Down(Some(1).into(), [0.25, 0.9]));
    assert!(t.f.client.touch.is_empty());
}

#[test]
fn a_hint_from_the_future_is_ignored() {
    let mut t = Typist::new();
    t.drag(&[MIDDLE]);
    t.field.enable();
    t.field.set_content_type(
        field::ContentHint::from_bits_retain(1 << 30),
        field::ContentPurpose::Normal,
    );
    t.field.commit();
    t.f.sync();
    assert!(t.placed());
}

#[test]
fn a_client_of_the_second_version_asks_for_the_keyboard_and_gives_it_back() {
    let mut t = Typist::speaking(2);
    t.enable();
    t.field.show_input_panel();
    t.f.sync();
    assert!(!t.placed());
    t.drag(&[MIDDLE]);
    t.field.set_available_actions(vec![1, 0, 0, 0]);
    t.field.commit();
    t.f.sync();
    std::thread::sleep(Duration::from_millis(160));
    assert!(!t.placed());
    t.field.show_input_panel();
    t.f.sync();
    assert!(t.placed());
    t.field.hide_input_panel();
    t.f.sync();
    assert!(!t.placed());
}

#[test]
fn an_application_with_a_keypad_opens_the_keyboard_only_by_request() {
    let mut t = Typist::speaking(2);
    t.drag(&[MIDDLE]);
    t.field.enable();
    t.field.set_content_type(
        field::ContentHint::OnScreenInputProvided,
        field::ContentPurpose::Normal,
    );
    t.field.commit();
    t.field.show_input_panel();
    t.f.sync();
    assert!(!t.placed());
    t.f.server.toggle_keyboard();
    assert!(t.placed());
}

#[test]
fn a_client_hears_when_the_user_closes_its_keyboard() {
    for version in [1, 2] {
        let mut t = Typist::speaking(version);
        let q = t.f.queue.handle();
        t.f.client
            .panels
            .as_ref()
            .unwrap()
            .get_panel(&t.field, &q, ());
        t.drag(&[MIDDLE]);
        t.enable();
        t.field.set_surrounding_text("a".into(), 1, 1);
        t.field.commit();
        t.f.sync();
        assert!(t.placed());
        assert!(!t.back());
        t.f.sync();
        // After two commits.
        assert_eq!(t.f.client.dismissals, [2]);
        assert!(!t.placed());
        t.back();
        assert_eq!(t.f.client.dismissals.len(), 1);
    }
}

#[test]
fn the_window_makes_room_and_gets_it_back() {
    let mut t = Typist::new();
    let tall = t.f.client.size.1;
    let resize = |t: &mut Typist| {
        t.f.server.refresh_keyboard(Instant::now());
        let mut panel = t.f.server.panel.unwrap();
        t.f.server.layout_layers(&mut panel);
        t.f.server.configure_work_area(&panel);
        t.f.sync();
        t.f.client.size.1
    };
    t.drag(&[MIDDLE]);
    t.enable();
    assert_eq!(resize(&mut t), tall - 273);
    t.f.server.dismiss_keyboard();
    assert_eq!(resize(&mut t), tall);
    // Nothing on the screen types into it.
    t.f.input.shade.open(t.f.start);
    t.focus_plan();
    t.f.server.toggle_keyboard();
    assert_eq!(resize(&mut t), tall);
}

#[test]
fn in_landscape_no_key_is_under_the_status() {
    let mut t = Typist::new();
    for rotation in [Rotation::Right, Rotation::Left] {
        let mut panel = Panel::new((3120, 1440).into(), rotation, true);
        let app = f64::from(panel.app.size.w) / panel.pixels_per_logical;
        assert!(app < 860.);
        t.f.server.layout_layers(&mut panel);
        t.f.sync();
        let (_, width, _) = *t.f.client.layer_configures.last().unwrap();
        assert!((f64::from(width) - app).abs() < 1.);
    }
}
