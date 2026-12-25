use super::*;
use crate::sheet::Sheet;
#[test]
fn fullscreen_top_edge_and_content_have_the_same_owner_for_touch_and_mouse() {
    for (y, client) in [(0.001, false), (0.025, true)] {
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        input.height_dp = 800.;
        input.simulated_fullscreen = true;
        input.viewport = [0., 0.05, 1., 0.95];
        let now = Instant::now();
        let p = input.content(0.5, y);
        input.down(p, now);
        assert_eq!(
            matches!(input.router.contact, Some(Contact::Client)),
            client
        );
        input.cancel(now);
        input.router.client_events.clear();
        input.touch(Touch::Down(Some(0).into(), [0.5, y]), 1000, now);
        if client {
            assert!(matches!(
                input.router.client_events.as_slice(),
                [ClientEvent::TouchDown(_, _, 1)]
            ));
            assert!(input.router.contact.is_none());
        } else {
            assert!(matches!(input.router.contact, Some(Contact::Shade { .. })));
            assert!(matches!(
                input.router.client_events.as_slice(),
                [ClientEvent::Leave]
            ));
        }
    }
}

#[test]
fn fullscreen_search_receives_taps_below_the_shade_gesture() {
    use crate::panel::{Panel, Rotation};
    let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.height_dp = f64::from(panel.app.size.h) / panel.pixels_per_logical;
    input.viewport = [
        0.,
        f64::from(panel.app.loc.y) / 3120.,
        1.,
        f64::from(panel.app.size.h) / 3120.,
    ];
    let search = input.content(1048. / 1440., 73. / 3120.);
    assert!(search[1] < 0.);
    assert!(input.top_shade_edge(search, None) && !input.over_app(search));
    input.simulated_fullscreen = true;
    assert!(input.over_app(search) && !input.top_shade_edge(search, None));
    assert!(input.top_shade_edge(input.content(0.5, 12. / 3120.), None));
    input.down(search, Instant::now());
    assert!(matches!(input.router.contact, Some(Contact::Client)));
    assert_eq!(input.shade.position, 0.);
}

#[test]
fn hidden_side_status_strip_is_part_of_the_fullscreen_client() {
    for left in [true, false] {
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        input.side_status = true;
        input.height_dp = 411.;
        input.viewport = [if left { 0.05 } else { 0. }, 0., 0.95, 1.];
        let p = input.content(if left { 0.02 } else { 0.98 }, 0.5);
        assert!(!input.over_app(p));
        input.simulated_fullscreen = true;
        assert!(input.over_app(p));
        input.down(p, Instant::now());
        assert!(matches!(input.router.contact, Some(Contact::Client)));
    }
}

#[test]
fn home_routes_the_bottom_edge_to_overview_and_the_workspace_to_all_apps() {
    let t = Instant::now();
    let mut input = ShellState::new(false);
    input.height_dp = 850.;
    input.handle_top = 0.96;
    input.handle_x = [0.35, 0.65];
    input.down([0.19, 0.98], t);
    input.motion([0.20, 0.55], t + Duration::from_millis(320));
    input.up(t + Duration::from_millis(330));
    input.wm.lift.animate(t + Duration::from_secs(1));
    assert!(input.wm.lift.is_empty() && input.wm.lift.in_overview());
    assert_eq!(input.wm.lift.progress, 1.);
    assert_eq!(input.drawer.position, 0.);

    input.down([0.5, 0.4], t + Duration::from_secs(1));
    input.up(t + Duration::from_millis(1050));
    input.wm.lift.animate(t + Duration::from_secs(2));
    assert!(input.wm.lift.home_visible());
    input.down([0.5, 0.78], t + Duration::from_secs(2));
    input.router.pointer = [0.5, 0.24];
    input.motion(input.router.pointer, t + Duration::from_millis(2300));
    input.up(t + Duration::from_millis(2310));
    input.drawer.tick(t + Duration::from_secs(3));
    assert_eq!(input.drawer.position, 1.);
}

#[test]
fn bottom_strip_returns_from_sheets_to_home_even_over_overview() {
    for height in [380., 850.] {
        for shade in [true, false] {
            for (dx, dy, cancel, home) in [
                (0., 0., false, false),
                (0., 20., false, false),
                (0., 90., true, false),
                (0.25, 50., false, false),
                (0., 90., false, true),
            ] {
                let mut input = ShellState::new(false);
                input.height_dp = height;
                input.handle_top = 1. - 34. / height;
                input.handle_x = [0.30, 0.70];
                input.wm.lift.reconcile(2, 0.);
                let t = Instant::now();
                input.wm.lift.center_card(0, t);
                input.drawer.open(t);
                if shade {
                    input.shade.open(t);
                }
                let t = t + Duration::from_secs(1);
                input.wm.lift.animate(t);
                input.drawer.tick(t);
                input.shade.tick(t);
                input.down([0.1, 0.98], t);
                input.router.pointer = [0.1 + dx, 0.98 - dy / height];
                input.motion(input.router.pointer, t);
                if cancel {
                    input.cancel(t);
                } else {
                    input.up(t);
                }
                let t = t + Duration::from_secs(1);
                input.wm.lift.animate(t);
                input.drawer.tick(t);
                input.shade.tick(t);
                assert_eq!(input.wm.lift.home_visible(), home);
                assert_eq!(input.drawer.position, if home { 0. } else { 1. });
                assert_eq!(input.shade.position, if shade && !home { 1. } else { 0. });
                assert!(input.router.events.is_empty());
            }
        }
    }
}

#[test]
fn tapping_the_handle_dismisses_only_the_shade() {
    let t = Instant::now();
    let mut input = ShellState::new(false);
    input.height_dp = 850.;
    input.handle_top = 0.96;
    input.handle_x = [0.3, 0.7];
    input.wm.lift.reconcile(1, 0.);
    input.shade.open(t);
    let t = t + Duration::from_secs(1);
    input.shade.tick(t);
    input.router.pointer = [0.5, 0.98];
    input.down(input.router.pointer, t);
    input.up(t);
    input.shade.tick(t + Duration::from_secs(1));
    assert_eq!(input.shade.position, 0.);
    assert_eq!(input.wm.lift.active_index(), Some(0));
}

#[test]
fn overview_routes_by_start_point_even_when_the_drag_crosses_the_shelf() {
    for count in [0, 2] {
        for height in [380., 850.] {
            for (offset, travel, home, drawer) in [
                (10., 110., true, 0.),
                (32., 20., false, 0.),
                (40., 260., false, 1.),
                (height * 0.215, 260., false, 1.),
            ] {
                let mut input = ShellState::new(false);
                input.height_dp = height;
                input.handle_top = 1. - 34. / height;
                input.wm.lift.reconcile(count, 0.);
                let now = Instant::now();
                input.down([0.5, 0.99], now);
                input.motion([0.5, 0.7], now + Duration::from_millis(300));
                input.up(now + Duration::from_millis(350));
                let t = now + Duration::from_secs(1);
                input.wm.lift.animate(t);
                assert!(input.wm.lift.in_overview());
                input.down([0.2, 1. - offset / height], t);
                input.router.pointer = [0.2, 1. - (offset + travel) / height];
                input.motion(input.router.pointer, t + Duration::from_millis(200));
                if home {
                    assert!(input.wm.lift.progress > 1.);
                }
                input.up(t + Duration::from_millis(210));
                input.wm.lift.animate(t + Duration::from_secs(1));
                input.drawer.tick(t + Duration::from_secs(1));
                assert_eq!(input.wm.lift.home_visible(), home);
                assert_eq!(input.drawer.position, drawer);
                assert!(input.wm.lift.close_request.is_none());
            }
        }
    }
}

#[test]
fn side_bar_tap_opens_shade_and_an_inward_swipe_sends_back() {
    let now = Instant::now();
    for (start, end) in [(-0.02, 0.3), (1.02, 0.7)] {
        let mut input = ShellState::new(false);
        input.side_status = true;
        input.height_dp = 411.;
        input.wm.lift.reconcile(1, 0.);
        input.router.pointer = [start, 0.5];
        input.down(input.router.pointer, now);
        input.up(now);
        input.shade.tick(now + Duration::from_secs(1));
        assert_eq!(input.shade.position, 1.);
        input.shade = Sheet::default();
        input.down(input.router.pointer, now);
        input.router.pointer = [end, 0.51];
        input.motion(input.router.pointer, now);
        input.up(now);
        assert!(matches!(
            input.router.client_events.as_slice(),
            [ClientEvent::Back(_)]
        ));
    }
}
#[test]
fn a_tap_beside_the_handle_reaches_the_app_but_a_bottom_swipe_does_not() {
    let now = Instant::now();
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.handle_top = 0.96;
    input.handle_x = [0.35, 0.65];
    input.router.pointer = [0.91, 0.98];
    input.down(input.router.pointer, now);
    input.up(now);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [
            ClientEvent::Leave,
            ClientEvent::Motion([0.91, 0.98]),
            ClientEvent::Button(ButtonState::Pressed),
            ClientEvent::Button(ButtonState::Released)
        ]
    ));

    input.router.client_events.clear();
    input.down(input.router.pointer, now);
    input.router.pointer = [0.90, 0.68];
    input.motion(input.router.pointer, now);
    input.up(now);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::Leave]
    ));
}

#[test]
fn pressing_in_content_immediately_delivers_motion_and_button_and_cancel_releases_it() {
    let now = Instant::now();
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.router.pointer = [0.9, 0.8];
    input.down(input.router.pointer, now);
    input.motion([0.8, 0.7], now);
    input.cancel(now);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [
            ClientEvent::Motion([0.9, 0.8]),
            ClientEvent::Button(ButtonState::Pressed),
            ClientEvent::Motion([0.8, 0.7]),
            ClientEvent::Leave,
            ClientEvent::Button(ButtonState::Released)
        ]
    ));
}

#[test]
fn wake_screen_policy_applies_at_start_and_after_power_cycles() {
    for enabled in [false, true] {
        let mut input = ShellState::new(enabled);
        assert_eq!(input.covered(), enabled);
        for next in [enabled, !enabled] {
            input.uncover(); // Swipe completed.
            input.wake_screen = next;
            assert!(!input.covered());
            input.toggle_screen_power();
            assert!(input.dark() && input.covered());
            input.toggle_screen_power();
            assert!(!input.dark());
            assert_eq!(input.covered(), next);
        }
    }
}

#[test]
fn a_pin_keeps_the_cover_until_it_is_confirmed() {
    for wake_screen in [false, true] {
        let mut input = ShellState::new(wake_screen);
        input.pin = crate::pin::Pin::set_for_test();
        input.uncover();
        input.cover();
        assert!(input.covered());
        // The swipe brings the keys, again and again.
        for _ in 0..2 {
            input.uncover();
            assert!(input.covered() && input.pin.open());
        }
        // Darkness puts them away. Light does not open, whatever the wake
        // screen is set to.
        for _ in 0..2 {
            input.toggle_screen_power();
            assert!(input.dark() && input.covered() && !input.pin.open());
            input.toggle_screen_power();
            assert!(!input.dark() && input.covered() && !input.pin.open());
        }
        input.uncover();
        input.open();
        assert!(!input.covered() && !input.pin.open());
    }
}

#[test]
fn logind_opens_a_dark_display_for_its_next_wake_and_closes_a_lit_one() {
    let mut input = ShellState::new(false);
    input.cover();
    assert!(!input.covered(), "nothing to close it with");
    input.pin = crate::pin::Pin::set_for_test();
    input.toggle_screen_power();
    input.open();
    assert!(input.dark() && !input.covered());
    input.cover();
    assert!(input.dark() && input.covered());
    input.open();
    input.toggle_screen_power();
    assert!(!input.dark() && !input.covered());
    input.cover();
    assert!(input.covered());
}

#[test]
fn changing_the_pin_covers_the_desktop_and_only_a_cancel_returns_to_it() {
    use crate::pin::{Change, Key};
    let mut input = ShellState::new(false);
    input.pin = crate::pin::Pin::set_for_test();
    input.uncover();
    input.open();
    input.pin.change(Change::Remove);
    assert!(input.covered());
    // Neither a swipe nor logind takes the keys for an unlocking.
    input.uncover();
    input.open();
    assert!(input.covered() && input.pin.changing());
    input.pin.press(Key::Cancel, Instant::now());
    assert!(!input.covered());
    // The power key during a change ends at the cover, not on the desktop.
    input.pin.change(Change::Set);
    input.toggle_screen_power();
    input.toggle_screen_power();
    assert!(input.covered() && !input.pin.changing());
}

#[test]
fn a_pull_down_on_home_brings_the_shade_from_anywhere() {
    let now = Instant::now();
    let later = now + Duration::from_millis(400);
    let pull = |to: [f64; 2]| {
        let mut input = ShellState::new(false);
        input.down([0.5, 0.4], now);
        for step in 1..=4 {
            let t = f64::from(step) / 4.;
            let p = [0.5 + (to[0] - 0.5) * t, 0.4 + (to[1] - 0.4) * t];
            input.router.pointer = p;
            input.motion(p, now);
        }
        input
    };
    let mut input = pull([0.5, 0.95]);
    assert!((input.shade.position - 0.55).abs() < 1e-9);
    assert_eq!(input.drawer.position, 0.);
    input.up(later);
    input.shade.tick(later + Duration::from_secs(1));
    assert_eq!(input.shade.position, 1.);
    // Up is the drawer, as before, and sideways neither of them.
    let input = pull([0.5, 0.1]);
    assert!(input.drawer.position > 0. && input.shade.position == 0.);
    let input = pull([0.9, 0.42]);
    assert!(input.drawer.position == 0. && input.shade.position == 0.);
}

#[test]
fn power_cannot_unlock_an_external_locker() {
    let mut input = ShellState::new(false);
    input.lock = crate::server::LockView::sealed();
    input.toggle_screen_power();
    input.toggle_screen_power();
    assert!(input.lock.held() && !input.covered() && !input.dark());
}

#[test]
fn cover_consumes_taps_and_rejects_short_or_sideways_swipes() {
    let mut input = ShellState::new(false);
    input.height_dp = 800.;
    input.light.width = 400.;
    input.wake_screen = true;
    input.toggle_screen_power();
    input.toggle_screen_power();
    let now = Instant::now();
    for end in [[0.5, 0.9], [0.5, 0.83], [1., 0.72]] {
        input.down([0.5, 0.9], now);
        input.router.pointer = end;
        input.up(now);
        assert!(
            input.covered()
                && input.router.client_events.is_empty()
                && input.router.events.is_empty()
        );
    }
    input.down([0.5, 0.9], now);
    input.router.pointer = [0.5, 0.55];
    input.up(now);
    assert!(!input.covered());
}

#[test]
fn a_held_power_key_opens_the_menu_and_a_short_press_still_toggles() {
    use crate::power_menu::HOLD;
    let mut input = ShellState::new(false);
    let t = Instant::now();
    input.power_key(true, t);
    input.poll_power_key(t + HOLD / 2);
    assert!(input.overlays.power.is_none() && !input.router.power_toggle);
    input.power_key(false, t + HOLD / 2);
    assert!(input.router.power_toggle && input.overlays.power.is_none());

    input.router.power_toggle = false;
    input.power_key(true, t);
    input.poll_power_key(t + HOLD);
    assert!(input.overlays.power.is_some());
    input.power_key(false, t + 2 * HOLD);
    assert!(!input.router.power_toggle);

    // With the menu open the key still turns the display off, and waking
    // it later acts on the press, without a menu.
    input.power_key(true, t);
    input.power_key(false, t + HOLD / 4);
    assert!(input.router.power_toggle);
    input.toggle_screen_power();
    assert!(input.dark() && input.overlays.power.is_none());
    input.router.power_toggle = false;
    input.power_key(true, t);
    assert!(input.router.power_toggle);
    input.poll_power_key(t + HOLD);
    assert!(input.overlays.power.is_none());
}

#[test]
fn power_menu_is_modal_and_only_a_lift_on_the_pressed_row_chooses() {
    use crate::power_menu::{Choice, Menu, cells_dp};
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.height_dp = 850.;
    input.light.width = 411.;
    let now = Instant::now();
    input.show_power_menu(now);
    input.router.client_events.clear();
    let [x, y] = cells_dp(411., 850.)[1];
    let row = [(x + 60.) / 411., (y + 30.) / 850.];
    let outside = [0.3, 0.5];
    let press = |input: &mut ShellState, down: [f64; 2], up: [f64; 2]| {
        input.router.pointer = down;
        input.down(down, now);
        let contact = matches!(input.router.contact, Some(Contact::Power(_)));
        input.router.pointer = up;
        input.motion(up, now);
        input.up(now);
        contact
    };

    assert!(press(&mut input, row, row));
    assert!(matches!(
        input.router.events.as_slice(),
        [ShellEvent::Power(Choice::Shutdown(
            crate::power_menu::ShutdownKind::Restart
        ))]
    ));
    assert!(input.overlays.power.is_some());
    // The application below never hears about any of it.
    assert!(input.router.client_events.is_empty());

    input.router.events.clear();
    assert!(press(&mut input, row, outside));
    assert!(input.router.events.is_empty() && input.overlays.power.is_some());

    // A request on its way to logind blocks every press and Escape.
    input.overlays.power = Some(Menu::Busy);
    assert!(!press(&mut input, row, row) && !press(&mut input, outside, outside));
    input.escape(now);
    assert!(input.router.events.is_empty() && input.overlays.power.is_some());

    input.overlays.power = Some(Menu::Ready);
    assert!(press(&mut input, outside, row));
    assert!(input.router.events.is_empty() && input.overlays.power.is_none());

    input.show_power_menu(now);
    input.escape(now);
    assert!(input.overlays.power.is_none());
    for (dark, locked) in [(true, false), (false, true)] {
        let mut input = ShellState::new(false);
        if dark {
            input.toggle_screen_power();
        }
        if locked {
            input.lock = crate::server::LockView::sealed();
        }
        input.show_power_menu(now);
        assert!(input.overlays.power.is_none());
    }
}

/// A field of Settings has the focus.
fn typing(t: Instant) -> ShellState {
    let mut input = ShellState::new(false);
    input.height_dp = 850.;
    input.handle_top = 0.96;
    input.handle_x = [0.35, 0.65];
    input.show_settings(t);
    input.wm.lift.animate(t + Duration::from_secs(2));
    input.editing = true;
    input
}

#[test]
fn a_still_finger_on_the_handle_asks_for_the_keyboard_once() {
    use crate::osk::Request;
    let t = Instant::now();
    let mut input = typing(t);
    let slot = Some(0).into();
    input.touch(Touch::Down(slot, [0.5, 0.98]), 0, t);
    assert_eq!(input.hold_wait(t), Some(Duration::from_millis(450)));
    let held = t + Duration::from_millis(449);
    input.poll_handle(held);
    assert_eq!(input.keyboard_request, None);
    input.poll_handle(held + Duration::from_millis(1));
    assert_eq!(input.keyboard_request.take(), Some(Request::Toggle));
    assert_eq!(input.hold_wait(held), None);
    // The same finger can no longer go home.
    let end = t + Duration::from_millis(700);
    input.touch(Touch::Motion(slot, [0.5, 0.4]), 600_000, end);
    input.touch(Touch::Up(slot), 700_000, end);
    input.poll_handle(end);
    input.wm.lift.animate(end + Duration::from_secs(1));
    assert!(input.settings_active());
    assert_eq!((input.wm.lift.progress, input.keyboard_request), (0., None));
}

#[test]
fn a_short_press_or_a_swipe_from_the_handle_leaves_the_keyboard_alone() {
    for swipe in [true, false] {
        let t = Instant::now();
        let mut input = typing(t);
        let slot = Some(0).into();
        input.touch(Touch::Down(slot, [0.5, 0.98]), 0, t);
        let next = t + Duration::from_millis(200);
        if swipe {
            input.touch(Touch::Motion(slot, [0.5, 0.7]), 200_000, next);
        } else {
            input.touch(Touch::Up(slot), 200_000, next);
        }
        input.poll_handle(t + Duration::from_millis(500));
        assert_eq!(input.keyboard_request, None);
        assert_eq!(input.wm.lift.progress > 0., swipe);
        assert_eq!(input.hold_wait(t).is_some(), swipe);
    }
}

#[test]
fn a_held_handle_searches_the_drawer_and_does_nothing_at_home() {
    for drawer in [true, false] {
        let t = Instant::now();
        let mut input = typing(t);
        input.editing = false;
        if drawer {
            input.drawer.open(t);
            input.drawer.tick(t + Duration::from_secs(1));
        }
        input.touch(Touch::Down(Some(0).into(), [0.5, 0.98]), 0, t);
        input.router.events.clear();
        input.poll_handle(t + Duration::from_millis(500));
        assert_eq!(input.keyboard_request, None);
        assert_eq!(
            matches!(input.router.events.as_slice(), [ShellEvent::Search]),
            drawer
        );
        // Lifting the finger is not a swipe.
        input.touch(Touch::Up(Some(0).into()), 600_000, t);
        input.drawer.tick(t + Duration::from_secs(2));
        assert_eq!(input.drawer.position, if drawer { 1. } else { 0. });
    }
}

#[test]
fn escape_closes_the_keyboard_before_the_page_under_it() {
    let t = Instant::now();
    let mut input = typing(t);
    input.editing = false;
    input.keyboard_up = true;
    let escape = 9u32.into();
    input.forward_key(escape, KeyState::Pressed, 1);
    assert!(input.router.events.is_empty());
    assert_eq!(
        input.keyboard_request.take(),
        Some(crate::osk::Request::Dismiss)
    );
    input.keyboard_up = false;
    input.forward_key(escape, KeyState::Pressed, 2);
    assert!(matches!(
        input.router.events.as_slice(),
        [ShellEvent::SettingsBack]
    ));
}

/// A finger on the keyboard, as if there were one, at the edge of the display.
fn on_key(input: &mut ShellState, sample: Touch, ms: u32, t: Instant) {
    let now = t + Duration::from_millis(ms.into());
    input
        .router
        .route(sample, router::Recipient::Keyboard, ms, now);
}

#[test]
fn a_key_at_the_edge_waits_until_it_cannot_be_back() {
    let slot = Some(0).into();
    let t = Instant::now();
    let edge = [0.02, 0.8];
    // Lifted before the delay.
    let mut input = ShellState::new(false);
    on_key(&mut input, Touch::Down(slot, edge), 10, t);
    on_key(&mut input, Touch::Frame, 10, t);
    assert!(
        !input
            .router
            .client_events
            .iter()
            .any(|e| matches!(e, ClientEvent::TouchDown(..)))
    );
    input.router.client_events.clear();
    on_key(&mut input, Touch::Up(slot), 50, t);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [
            ClientEvent::TouchDown(_, [0.02, 0.8], 10),
            ClientEvent::TouchUp(_, 50)
        ]
    ));
    assert!(!input.router.touching());

    // Held for the second letter of the key.
    let mut input = ShellState::new(false);
    on_key(&mut input, Touch::Down(slot, edge), 10, t);
    input.router.poll_key(t + Duration::from_millis(60));
    assert!(input.router.client_events.is_empty());
    input.router.poll_key(t + Duration::from_millis(90));
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::TouchDown(_, _, 10), ClientEvent::TouchFrame]
    ));
    assert_eq!(input.router.key_timeout(t), None);

    // The middle of the keyboard has no delay.
    let mut input = ShellState::new(false);
    on_key(&mut input, Touch::Down(slot, [0.5, 0.8]), 10, t);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::TouchDown(..)]
    ));
}

#[test]
fn back_from_a_key_at_the_edge_types_nothing() {
    let slot = Some(0).into();
    let t = Instant::now();
    for back in [true, false] {
        let mut input = ShellState::new(false);
        on_key(&mut input, Touch::Down(slot, [0.02, 0.8]), 10, t);
        on_key(&mut input, Touch::Motion(slot, [0.3, 0.8]), 40, t);
        if !back {
            on_key(&mut input, Touch::Motion(slot, [0.04, 0.8]), 60, t);
        }
        input.router.poll_key(t + Duration::from_millis(500));
        on_key(&mut input, Touch::Up(slot), 600, t);
        if back {
            assert!(matches!(
                input.router.client_events.as_slice(),
                [ClientEvent::Back(600)]
            ));
        } else {
            assert!(input.router.client_events.is_empty());
        }
        assert!(!input.router.touching());
    }
    // Down the edge of the keys is no gesture.
    let mut input = ShellState::new(false);
    on_key(&mut input, Touch::Down(slot, [0.02, 0.8]), 10, t);
    on_key(&mut input, Touch::Motion(slot, [0.02, 0.9]), 40, t);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::TouchDown(..), ClientEvent::TouchMotion(..)]
    ));
}

#[test]
fn a_tap_beside_the_handle_works_the_keyboard_but_a_swipe_goes_home() {
    use crate::osk::Request;
    let t = Instant::now();
    for swipe in [false, true] {
        let mut input = typing(t);
        let contact = Contact::Navigation {
            tap_at: None,
            keys: Some(Request::Turn),
        };
        input.wm.lift.down(0.15, 0.98, input.height_dp, t);
        input.router.contact = Some(contact);
        input.router.pointer = [0.15, if swipe { 0.5 } else { 0.98 }];
        input.motion(input.router.pointer, t);
        input.up(t + Duration::from_millis(80));
        let asked = input.keyboard_request.take() == Some(Request::Turn);
        assert_eq!(asked, !swipe);
    }
}

#[test]
fn the_first_touch_of_a_dimmed_display_only_lights_it() {
    let now = Instant::now();
    let (first, second) = (Some(0).into(), Some(1).into());
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.height_dp = 800.;
    input.dimmed = true;
    input.touch(Touch::Down(first, [0.5, 0.5]), 1000, now);
    assert!(!input.dimmed && input.router.activity && input.router.held());
    // The next finger does not wait for the first one, nor for a frame.
    input.touch(Touch::Down(second, [0.4, 0.5]), 2000, now);
    input.touch(Touch::Motion(first, [0.5, 0.2]), 3000, now);
    input.touch(Touch::Up(first), 4000, now);
    input.touch(Touch::Up(second), 5000, now);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::TouchDown(a, _, 2), ClientEvent::TouchUp(b, 5)] if *a == second && *b == second
    ));
    assert!(!input.router.held());
    // The same finger once more is an ordinary one.
    input.router.client_events.clear();
    input.touch(Touch::Down(first, [0.5, 0.5]), 6000, now);
    assert!(matches!(
        input.router.client_events.as_slice(),
        [ClientEvent::TouchDown(..)]
    ));
}

#[test]
fn a_finger_that_lit_the_display_is_forgotten_when_it_goes_dark() {
    let now = Instant::now();
    let slot = Some(0).into();
    let mut input = ShellState::new(false);
    input.wm.lift.reconcile(1, 0.);
    input.height_dp = 800.;
    input.dimmed = true;
    input.touch(Touch::Down(slot, [0.5, 0.5]), 1000, now);
    input.cancel(now);
    input.toggle_screen_power();
    input.touch(Touch::Up(slot), 2000, now);
    input.toggle_screen_power();
    assert!(!input.router.held());
    input.router.client_events.clear();
    input.touch(Touch::Down(slot, [0.5, 0.5]), 3000, now);
    input.touch(Touch::Up(slot), 4000, now);
    assert_eq!(input.router.client_events.len(), 2);
}

#[test]
fn whoever_comes_back_at_once_after_a_timeout_need_not_unlock() {
    const S: fn(u64) -> Duration = Duration::from_secs;
    let pin = || {
        let mut input = ShellState::new(true);
        input.pin = crate::pin::Pin::set_for_test();
        input.open();
        assert!(!input.covered());
        input
    };
    let mut input = pin();
    input.time_out(S(100));
    assert!(input.dark() && !input.covered());
    assert_eq!(input.return_timeout(S(102)), Some(S(3)));
    input.close_late(S(104));
    input.toggle_screen_power();
    assert!(!input.dark() && !input.covered());
    assert_eq!(input.return_timeout(S(104)), None);

    // Late, with or without the event loop's timer.
    let mut input = pin();
    input.time_out(S(100));
    input.close_late(S(105));
    assert!(input.dark() && input.covered());
    input.toggle_screen_power();
    assert!(!input.dark() && input.covered());

    // The power key closes at once.
    let mut input = pin();
    input.toggle_screen_power();
    assert!(input.dark() && input.covered());

    // A cover that times out stays one, and so does a session that logind
    // closes in the dark.
    let mut input = pin();
    input.cover();
    input.time_out(S(100));
    input.toggle_screen_power();
    assert!(input.covered());
    let mut input = pin();
    input.time_out(S(100));
    input.cover();
    input.toggle_screen_power();
    assert!(input.covered());
}

#[test]
fn media_keys_never_reach_a_window() {
    for dark in [false, true] {
        let mut input = ShellState::new(false);
        input.wm.lift.reconcile(1, 0.);
        if dark {
            input.toggle_screen_power();
        }
        for state in [KeyState::Pressed, KeyState::Released] {
            assert!(input.media_key(172u32.into(), state));
            assert!(!input.media_key(36u32.into(), state));
        }
        use crate::media::{Command, Order};
        assert_eq!(input.media_orders, [Order::Key(Command::Toggle)]);
        assert!(input.router.client_events.is_empty());
    }
}

#[test]
fn the_line_of_a_player_goes_along_with_the_finger_or_lets_the_shade_go() {
    use crate::media::{Can, Order};
    let t = Instant::now();
    let part = |x: f64| (x * 400. - 60.) / 280.;
    for (to, order, open) in [
        ([0.5, 0.5], Some(Order::Line(part(0.5))), true),
        ([0.8, 0.51], Some(Order::Line(part(0.8))), true),
        ([0.99, 0.6], Some(Order::Line(1.)), true),
        ([0.52, 0.1], None, false),
    ] {
        let mut input = ShellState::new(false);
        input.height_dp = 800.;
        input.light.width = 400.;
        input.router.back.extent = crate::gesture::back::Extent {
            width: 400.,
            height: 800.,
        };
        input.media.shown = true;
        input.media.can = Can {
            seek: true,
            ..Default::default()
        };
        input.media.line = smithay::utils::Rectangle::new((60., 380.).into(), (280., 40.).into());
        input.shade.open(t);
        let t = t + Duration::from_secs(1);
        input.shade.tick(t);
        input.down([0.5, 0.5], t);
        assert_eq!(input.media.held, None);
        input.router.pointer = to;
        input.motion(to, t + Duration::from_millis(300));
        let slides = to[0] > 0.6;
        assert_eq!(input.media.held.is_some(), slides);
        input.up(t + Duration::from_millis(310));
        assert_eq!(input.media.held, None);
        assert_eq!(input.media_orders.first().copied(), order);
        input.shade.tick(t + Duration::from_secs(2));
        assert_eq!(input.shade.position == 1., open);
    }
}

#[test]
fn a_card_that_changes_takes_the_tap_below_it_away() {
    let t = Instant::now();
    let mut input = ShellState::new(false);
    input.height_dp = 800.;
    input.light.width = 400.;
    input.shade.open(t);
    let t = t + Duration::from_secs(1);
    input.shade.tick(t);
    input.router.pointer = [0.5, 0.7];
    input.down(input.router.pointer, t);
    input.media_changed(t);
    input.up(t);
    assert!(input.router.events.is_empty());
    assert_eq!(input.shade.position, 1.);
}

#[test]
fn power_and_volume_down_ask_for_a_picture_and_leave_the_rest_alone() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let volume = |input: &mut ShellState| {
        let events = input.router.events.drain(..);
        events
            .filter(|e| matches!(e, ShellEvent::Volume(-1)))
            .count()
    };
    for volume_first in [false, true] {
        for covered in [false, true] {
            let mut input = ShellState::new(covered);
            if volume_first {
                input.volume_key(-1, true, t);
                input.power_key(true, t + ms(90));
            } else {
                input.power_key(true, t);
                input.volume_key(-1, true, t + ms(90));
            }
            input.poll_power_key(t + ms(700));
            input.volume_key(-1, false, t + ms(800));
            input.power_key(false, t + ms(820));
            assert_eq!(input.screenshot, !covered);
            assert!(!input.router.power_toggle && input.overlays.power.is_none());
            assert!(input.router.volume_key.is_none());
            assert_eq!(volume(&mut input), 0);
        }
    }
    // Volume down is held, and the power key means itself.
    let mut input = ShellState::new(false);
    input.volume_key(-1, true, t);
    input.power_key(true, t + ms(400));
    assert_eq!(volume(&mut input), 1);
    input.volume_key(-1, false, t + ms(420));
    input.power_key(false, t + ms(450));
    assert!(input.router.power_toggle && !input.screenshot);
    // In the dark both do what they always do, at once.
    let mut input = ShellState::new(false);
    input.toggle_screen_power();
    input.volume_key(-1, true, t);
    assert_eq!(volume(&mut input), 1);
    input.power_key(true, t + ms(50));
    assert!(input.router.power_toggle && !input.screenshot);
}
