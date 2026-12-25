use super::*;
use crate::server::Room;

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    clippy::all
)]
mod protocol {
    use wayland_client::{self, protocol::*};
    pub mod __interfaces {
        use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("src/server/keyboard/denial-insets-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("src/server/keyboard/denial-insets-v1.xml");
}
use protocol::{
    denial_insets_manager_v1::DenialInsetsManagerV1,
    denial_keyboard_inset_v1::{self as inset, DenialKeyboardInsetV1},
    denial_system_insets_v1::{self as system, DenialSystemInsetsV1},
};

pub(in crate::server::fixture) type Manager = DenialInsetsManagerV1;
delegate_noop!(Client: ignore DenialInsetsManagerV1);

/// The user data is the number of the window.
impl Dispatch<DenialKeyboardInsetV1, u32> for Client {
    fn event(
        s: &mut Self,
        _: &DenialKeyboardInsetV1,
        event: inset::Event,
        window: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let inset::Event::Inset { height, .. } = event;
        s.covered.push((*window, height));
    }
}
impl Dispatch<DenialSystemInsetsV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &DenialSystemInsetsV1,
        event: system::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let system::Event::Insets { top, bottom } = event;
        s.bars.push((top, bottom));
    }
}

/// 956 pixels at a scale of 3.5.
const COVERED: u32 = 273;

impl Typist {
    /// What the application hears of the next frame, and its height then.
    fn next(&mut self) -> (Vec<(u32, u32)>, i32) {
        self.f.client.covered.clear();
        self.f.server.refresh_keyboard(Instant::now());
        let mut panel = self.f.server.panel.unwrap();
        self.f.server.layout_layers(&mut panel);
        self.f.server.configure_work_area(&panel);
        self.f.sync();
        (
            std::mem::take(&mut self.f.client.covered),
            self.f.client.size.1,
        )
    }

    fn inform(&mut self, window: u32) -> DenialKeyboardInsetV1 {
        let surface = self.f.client.surface.clone().unwrap();
        let manager = self.f.client.insets.clone().unwrap();
        let inset = manager.get_keyboard_inset(&surface, &self.f.queue.handle(), window);
        self.f.sync();
        inset
    }
}

#[test]
fn a_window_that_asked_keeps_its_size_and_hears_what_the_keyboard_covers() {
    let mut t = Typist::new();
    let tall = t.f.client.size.1;
    t.inform(1);
    assert_eq!(t.f.client.covered, [(1, 0)]);
    assert_eq!(t.next(), (vec![], tall));
    t.drag(&[MIDDLE]);
    t.enable();
    assert_eq!(t.next(), (vec![(1, COVERED)], tall));
    assert_eq!(t.next(), (vec![], tall));
    // The caret under the keys does not move it.
    let window = t.f.server.active.clone().unwrap();
    Room::change(&window, |room| room.caret = Some(f64::from(tall)));
    assert_eq!(Room::of(&window).yields(), None);
    t.f.server.dismiss_keyboard();
    assert_eq!(t.next(), (vec![(1, 0)], tall));
    // It hears of it again when it comes back with its keyboard.
    t.f.server.toggle_keyboard();
    assert_eq!(t.next(), (vec![(1, COVERED)], tall));
    t.f.input.shade.open(t.f.start);
    t.focus_plan();
    assert_eq!(t.next(), (vec![(1, 0)], tall));
    t.f.input.shade = Default::default();
    t.focus_plan();
    assert_eq!(t.next(), (vec![(1, COVERED)], tall));
}

#[test]
fn a_window_may_ask_and_give_up_while_the_keyboard_is_there() {
    let mut t = Typist::new();
    let tall = t.f.client.size.1;
    t.drag(&[MIDDLE]);
    t.enable();
    assert_eq!(t.next(), (vec![], tall - COVERED as i32));
    let inset = t.inform(1);
    assert_eq!(t.f.client.covered, [(1, 0), (1, COVERED)]);
    assert_eq!(t.next(), (vec![], tall));
    inset.destroy();
    t.f.sync();
    assert_eq!(t.next(), (vec![], tall - COVERED as i32));
}

#[test]
fn only_the_window_that_is_typed_into_hears_of_the_keyboard() {
    let mut t = Typist::new();
    t.inform(1);
    let first = t.f.client.surface.clone();
    let q = t.f.queue.handle();
    let second = t.f.client.compositor.as_ref().unwrap();
    let second = second.create_surface(&q, ());
    let role = t.f.client.wm.as_ref().unwrap();
    let role = role.get_xdg_surface(&second, &q, ());
    let _top = role.get_toplevel(&q, ());
    t.f.client.surface = Some(second);
    t.inform(2);
    t.f.client.surface = first;
    let windows = t.f.server.xdg.toplevel_surfaces();
    let [first, second] = [0, 1].map(|i| windows[i].wl_surface().clone());
    t.f.server.keyboard_focus(Some(&first));
    t.f.server.toggle_keyboard();
    assert_eq!(t.next().0, [(1, COVERED)]);
    t.f.server.keyboard_focus(Some(&second));
    assert_eq!(t.next().0, [(1, 0)]);
    t.f.server.toggle_keyboard();
    // It is not full screen and ends above the strip with the handle.
    assert_eq!(t.next().0, [(2, COVERED - 24)]);
    // Both have it up now.
    t.f.server.keyboard_focus(Some(&first));
    let mut heard = t.next().0;
    heard.sort();
    assert_eq!(heard, [(1, COVERED), (2, 0)]);
}

#[test]
fn no_bar_of_the_shell_covers_a_window() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let surface = f.client.surface.clone().unwrap();
    let manager = f.client.insets.clone().unwrap();
    manager.set_self_managed(&surface);
    manager.get_system_insets(&surface, &f.queue.handle(), ());
    f.sync();
    assert_eq!(f.client.bars, [(0, 0)]);
}
