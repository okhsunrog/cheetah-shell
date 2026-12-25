use super::*;
use smithay::{
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    utils::{Clock, Monotonic},
    wayland::presentation::Refresh,
};
use wayland_client::protocol::{
    wl_region::WlRegion, wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation, wp_presentation_feedback as feedback,
};

pub(super) type Manager = WpPresentation;
delegate_noop!(Client: ignore WpPresentation);
delegate_noop!(Client: ignore WlSubcompositor);
delegate_noop!(Client: ignore WlSubsurface);
delegate_noop!(Client: ignore WlRegion);

impl Dispatch<feedback::WpPresentationFeedback, u32> for Client {
    fn event(
        s: &mut Self,
        _: &feedback::WpPresentationFeedback,
        ev: feedback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            feedback::Event::Presented { .. } => s.presented.push((*id, true)),
            feedback::Event::Discarded => s.presented.push((*id, false)),
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u32> for Client {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.callbacks.push(*id);
    }
}

impl Fixture {
    pub(super) fn publish_visibility(&mut self) {
        self.input
            .sample_visibility(self.server.asked(), Instant::now());
        self.server.publish_visibility(&self.input.apps.visibility);
        self.sync();
    }

    fn ask(&self, surface: &wl_surface::WlSurface, id: u32) {
        let q = self.queue.handle();
        self.client
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, &q, id);
        surface.frame(&q, id);
    }

    fn show(&mut self) -> Rc<SceneSnapshot> {
        self.sync();
        let id = self.submit();
        assert!(self.server.frames.borrow_mut().complete(id));
        self.server.frames.borrow().shown().unwrap().clone()
    }

    /// The changes. A configure for another reason repeats the state.
    fn suspensions(&self) -> Vec<bool> {
        let mut states = self.client.suspended.clone();
        states.dedup();
        states.into_iter().skip_while(|hidden| !hidden).collect()
    }

    /// Navigates and lets the result reach the screen.
    fn go(&mut self, to: impl FnOnce(&mut crate::gesture::Lift)) {
        to(&mut self.input.wm.lift);
        self.publish_visibility();
        let id = self.compose(false);
        assert!(self.server.frames.borrow_mut().complete(id));
        self.publish_visibility();
    }

    fn feedback(&self, frame: &SceneSnapshot) -> crate::presentation::Batch {
        frame.feedback(self.server.output.as_ref().unwrap(), &[])
    }
}

#[test]
fn suspend_waits_for_occlusion_but_resume_precedes_layout() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    f.show();
    f.publish_visibility();
    f.client.suspended.clear();
    f.input.wm.lift.rest_at_home();
    let pending = f.compose(false);
    f.publish_visibility();
    assert!(
        f.suspensions().is_empty(),
        "a pending cover does not occlude the shown client"
    );
    f.server.frames.borrow_mut().reject(pending);
    f.publish_visibility();
    assert!(f.suspensions().is_empty());
    let home = f.compose(false);
    assert!(f.server.frames.borrow_mut().complete(home));
    f.publish_visibility();
    f.publish_visibility();
    assert_eq!(f.suspensions(), [true]);
    assert_eq!(f.server.layout.timeout(f.start), None);
    f.input.wm.lift.open_app(0, f.start);
    f.publish_visibility();
    f.publish_visibility();
    assert_eq!(f.suspensions(), [true, false]);
    assert_eq!(f.server.layout.timeout(f.start), None);
    f.input.toggle_screen_power();
    f.publish_visibility();
    assert_eq!(f.suspensions(), [true, false, true]);
}

#[test]
fn the_application_in_use_goes_on_under_the_shade() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    f.show();
    f.publish_visibility();
    f.client.suspended.clear();
    for position in [1., 0.] {
        f.input.shade.position = position;
        f.show();
        f.publish_visibility();
    }
    assert!(f.suspensions().is_empty());
    f.input.toggle_screen_power();
    f.publish_visibility();
    assert_eq!(f.suspensions(), [true]);
}

#[test]
fn an_android_application_starts_again_when_it_is_chosen_not_when_its_card_passes() {
    for (role, cards) in [
        (Role::Desktop, &[true, false][..]),
        (Role::Android, &[true][..]),
    ] {
        let mut f = Fixture::with_role(role);
        f.map_fullscreen();
        f.show();
        f.publish_visibility();
        f.client.suspended.clear();
        let now = f.start;
        let overview = |lift: &mut crate::gesture::Lift| {
            lift.center_card(0, now);
            lift.progress = 1.;
        };
        // It keeps running while the user looks around from it.
        f.go(overview);
        assert!(f.suspensions().is_empty());
        f.go(crate::gesture::Lift::rest_at_home);
        assert_eq!(f.suspensions(), [true]);
        f.go(overview);
        assert_eq!(f.suspensions(), cards);
        f.input.wm.lift.open_app(0, now);
        f.publish_visibility();
        assert_eq!(f.suspensions(), [true, false]);
    }
}

#[test]
fn a_window_that_asks_for_the_front_is_not_hidden_first() {
    for role in [Role::Desktop, Role::Android] {
        let mut f = Fixture::with_role(role);
        f.map_fullscreen();
        f.server.sync_tasks(&mut f.input.wm, false);
        f.input.wm.lift.rest_at_home();
        f.client.suspended.clear();
        let surface = f.client.surface.clone().unwrap();
        let token = f.server.activation.create_external_token(None).0.clone();
        let manager = f.client.activation.clone().unwrap();
        manager.activate(token.to_string(), &surface);
        f.sync();
        f.publish_visibility();
        assert!(f.suspensions().is_empty());
        // Nothing came of it.
        f.server.take_activation(&f.input.wm, Some(&token)).unwrap();
        f.publish_visibility();
        assert_eq!(f.suspensions(), [true]);
    }
}

fn present(batch: crate::presentation::Batch) {
    crate::presentation::presented(
        batch,
        Clock::<Monotonic>::new().now(),
        Refresh::fixed(Duration::from_millis(16)),
        7,
        Kind::empty(),
    );
}

#[test]
fn rejected_frame_keeps_feedback_and_a_later_commit_has_its_own_receipt() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let root = f.client.surface.clone().unwrap();
    f.ask(&root, 1);
    root.commit();
    f.sync();
    let rejected = f.submit();
    f.server.frames.borrow_mut().reject(rejected);
    f.sync();
    assert!(f.client.presented.is_empty());
    let first = f.show();
    let pending = f.feedback(&first);
    assert_eq!(pending.1.len(), 1);
    first.send_callbacks(Duration::from_millis(1));
    f.ask(&root, 2);
    root.commit();
    f.sync();
    assert!(f.feedback(&first).1.is_empty());
    first.send_callbacks(Duration::from_millis(2));
    present(pending);
    f.sync();
    assert_eq!(f.client.presented, [(1, true)]);
    assert_eq!(f.client.callbacks, [1]);
    let second = f.show();
    assert!(first.same_pixels(&second));
    assert!(second.skip_frame());
    second.send_callbacks(Duration::from_millis(3));
    f.sync();
    assert_eq!(f.client.presented, [(1, true), (2, false)]);
    assert_eq!(f.client.callbacks, [1, 2]);
}

#[test]
fn superseded_and_unimportable_commits_are_discarded() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let root = f.client.surface.clone().unwrap();
    f.ask(&root, 1);
    root.commit();
    f.sync();
    root.commit();
    let next = f.show();
    assert_eq!(f.client.presented, [(1, false)]);
    assert!(f.feedback(&next).1.is_empty());
    f.ask(&root, 2);
    root.commit();
    let frame = f.show();
    let failed = &frame.windows[0].root;
    let batch = frame.feedback(
        f.server.output.as_ref().unwrap(),
        std::slice::from_ref(failed),
    );
    assert!(batch.1.is_empty());
    f.sync();
    assert_eq!(f.client.presented, [(1, false), (2, false)]);
}

#[test]
fn synchronized_subsurface_keeps_callbacks_until_visible_and_routes_input_independently() {
    let mut f = Fixture::new();
    f.input.playground = Some(crate::input::Playground::new(f.start));
    f.map_fullscreen();
    let root = f.client.surface.clone().unwrap();
    let (w, h) = f.client.size;
    f.client
        .role
        .as_ref()
        .unwrap()
        .set_window_geometry(0, 0, w, h);
    let initial = f.show();
    let q = f.queue.handle();
    let compositor = f.client.compositor.as_ref().unwrap();
    let child = compositor.create_surface(&q, ());
    let sub = f
        .client
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &root, &q, ());
    let view = f
        .client
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&child, &q, ());
    view.set_destination(60, 40);
    let opaque = compositor.create_region(&q, ());
    opaque.add(0, 0, 60, 40);
    child.set_opaque_region(Some(&opaque));
    let buffer =
        f.client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &q, ());
    child.attach(Some(&buffer), 0, 0);
    sub.set_position(w + 100, 0);
    f.ask(&child, 7);
    child.commit();
    let before = f.show();
    assert!(initial.same_pixels(&before));
    root.commit();
    let hidden = f.show();
    assert!(initial.same_pixels(&hidden));
    assert_eq!(hidden.nodes().count(), 1);
    assert!(f.feedback(&hidden).1.is_empty());
    hidden.send_callbacks(Duration::ZERO);
    f.sync();
    assert!(f.client.callbacks.is_empty());
    sub.set_position(30, 40);
    root.commit();
    let shown = f.show();
    assert_eq!(shown.nodes().count(), 2);
    let links = shown.describe_surfaces();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0]["parent"], links[1]["id"]);
    assert_eq!(links[0]["root"], links[1]["id"]);
    assert_eq!(links[1]["parent"], serde_json::Value::Null);
    assert_eq!(links[1]["role"], "xdg_toplevel");
    assert_eq!(links[0]["logical"], serde_json::json!([30, 40, 60, 40]));
    assert_eq!(links[0]["input"], serde_json::Value::Null);
    assert_eq!(links[0]["visible"], true);
    assert_eq!(hidden.describe_surfaces()[0]["visible"], false);
    assert!(!initial.same_pixels(&shown));
    shown.send_callbacks(Duration::from_millis(16));
    present(f.feedback(&shown));
    f.sync();
    assert_eq!(f.client.callbacks, [7]);
    assert_eq!(f.client.presented, [(7, true)]);
    let pos = [50. / f64::from(w), 60. / f64::from(h)];
    let slot = Some(0).into();
    f.send(17, Touch::Down(slot, pos));
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down{surface,..}) if surface==&child)
    );
    f.send(20, Touch::Up(slot));
    let empty = f.client.compositor.as_ref().unwrap().create_region(&q, ());
    child.set_input_region(Some(&empty));
    child.commit();
    root.commit();
    let transparent = f.show();
    assert!(transparent.same_pixels(&shown));
    let now = transparent.describe_surfaces();
    assert_eq!(now[0]["id"], links[0]["id"]);
    assert_eq!(now[0]["input"], serde_json::json!([]));
    assert_ne!(now[0]["version"], links[0]["version"]);
    assert_eq!(shown.describe_surfaces(), links);
    f.client.touch.clear();
    f.send(21, Touch::Down(slot, pos));
    assert!(
        matches!(f.client.touch.first(),Some(wl_touch::Event::Down{surface,..}) if surface==&root)
    );
}

#[test]
fn opaque_region_changes_without_reattaching_do_not_hide_exposed_content() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let root = f.client.surface.clone().unwrap();
    let (w, h) = f.client.size;
    let q = f.queue.handle();
    let compositor = f.client.compositor.as_ref().unwrap();
    let child = compositor.create_surface(&q, ());
    let _sub = f
        .client
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &root, &q, ());
    let view = f
        .client
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&child, &q, ());
    view.set_destination(w, h);
    // Exercise client-provided opacity on a format with an alpha channel.
    let buffer =
        f.client
            .buffers
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(0, 0, 0, 0x7fff_ffff, &q, ());
    child.attach(Some(&buffer), 0, 0);
    let partial = compositor.create_region(&q, ());
    partial.add(-10, 0, w, h);
    child.set_opaque_region(Some(&partial));
    child.commit();
    root.commit();
    let first = f.show();
    assert_eq!(
        first.nodes().count(),
        2,
        "clip both edges of an opaque region"
    );
    let full = f.client.compositor.as_ref().unwrap().create_region(&q, ());
    full.add(0, 0, w, h);
    child.set_opaque_region(Some(&full));
    child.commit();
    f.ask(&root, 10);
    root.commit();
    let hidden = f.show();
    assert_eq!(hidden.nodes().count(), 1);
    hidden.send_callbacks(Duration::ZERO);
    f.sync();
    assert!(f.client.callbacks.is_empty());
    child.set_opaque_region(None);
    child.commit();
    root.commit();
    let exposed = f.show();
    assert_eq!(exposed.nodes().count(), 2);
    assert!(!hidden.same_pixels(&exposed));
    exposed.send_callbacks(Duration::from_millis(32));
    f.sync();
    assert_eq!(f.client.callbacks, [10]);
    assert_eq!(f.client.presented, [(10, false)]);
}

#[test]
fn an_input_only_commit_changes_pixels_only_if_the_hit_map_is_painted() {
    use crate::input::{Playground, diagnostics::Mode};
    let mut f = Fixture::new();
    f.input.playground = Some(Playground::new(f.start));
    f.map_fullscreen();
    let root = f.client.surface.clone().unwrap();
    let region = f
        .client
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&f.queue.handle(), ());
    for mode in [Mode::Off, Mode::Surfaces, Mode::Hit, Mode::Damage] {
        f.input.playground.as_mut().unwrap().overlay = mode;
        root.set_input_region(None);
        root.commit();
        let live = f.show();
        root.set_input_region(Some(&region));
        root.commit();
        let empty = f.show();
        assert_eq!(live.same_pixels(&empty), mode != Mode::Hit);
        root.commit();
        assert!(empty.same_pixels(&f.show()));
    }
}

#[test]
fn power_menu_blocks_direct_scanout_until_dismissed() {
    use crate::scene::Plan;
    let mut f = Fixture::new();
    f.map_fullscreen();
    let plain = f.show();
    assert!(Plan::build(&plain).unwrap().direct(&plain).is_some());
    f.input.show_power_menu(f.start);
    let scene = f.show();
    let frame = scene.shell.as_ref().unwrap();
    assert!(frame.immersive && frame.layers.power().is_some());
    assert!(scene.scanout_candidate().is_none());
    assert!(Plan::build(&scene).unwrap().direct(&scene).is_none());
    assert!(
        f.input
            .focus_plan(f.server.dialogs(), None)
            .keyboard
            .is_none()
    );
    f.input.close_power_menu();
    let plain = f.show();
    assert!(Plan::build(&plain).unwrap().direct(&plain).is_some());
    assert!(
        f.input
            .focus_plan(f.server.dialogs(), None)
            .keyboard
            .is_some()
    );
}

#[test]
fn volume_and_power_share_the_display_but_never_a_press() {
    use crate::{input::ShellEvent, scene::Plan};
    let mut f = Fixture::new();
    f.map_fullscreen();
    f.input.show_power_menu(f.start);
    let before = f.show();
    let cells = before.shell.as_ref().unwrap().layers.power().unwrap().1;
    f.input.show_volume();
    let scene = f.show();
    let frame = scene.shell.as_ref().unwrap();
    assert_eq!(cells, frame.layers.power().unwrap().1);
    let r = frame.layers.volume().unwrap();
    assert!(Plan::build(&scene).unwrap().direct(&scene).is_none());
    let center = |r: crate::panel::Rect| {
        [
            (r.loc.x + r.size.w / 2) as f64 / 1440.,
            (r.loc.y + r.size.h / 2) as f64 / 3120.,
        ]
    };
    let slot = Some(0).into();
    f.send(1, Touch::Down(slot, center(r)));
    f.send(2, Touch::Up(slot));
    assert!(matches!(
        f.input.router.events.as_slice(),
        [ShellEvent::VolumeTo(_)]
    ));
    f.input.router.events.clear();
    f.send(3, Touch::Down(slot, center(cells[1])));
    f.send(4, Touch::Up(slot));
    assert!(matches!(
        f.input.router.events.as_slice(),
        [ShellEvent::Power(crate::power_menu::Choice::Shutdown(
            crate::power_menu::ShutdownKind::Restart
        ))]
    ));
    assert!(f.client.touch.is_empty());
    f.input.close_power_menu();
    let after = f.show();
    assert_eq!(after.shell.as_ref().unwrap().layers.volume(), Some(r));
    assert!(Plan::build(&after).unwrap().direct(&after).is_none());
}

#[test]
fn displayed_menu_and_live_revocation_guard_both_sides_of_a_flip() {
    use crate::input::ShellEvent;
    let mut f = Fixture::new();
    f.map_fullscreen();
    f.show();
    f.input.show_power_menu(f.start);
    let pending = f.submit();
    let slot = Some(0).into();
    let tap = |f: &mut Fixture, t| {
        f.send(t, Touch::Down(slot, [0.5, 0.5]));
        f.send(t + 1, Touch::Up(slot));
    };
    tap(&mut f, 1);
    assert!(f.client.touch.is_empty() && f.input.router.events.is_empty());
    assert!(f.server.frames.borrow_mut().complete(pending));
    tap(&mut f, 3);
    assert!(matches!(
        f.input.router.events.as_slice(),
        [ShellEvent::Power(_)]
    ));
    f.input.router.events.clear();
    f.input.close_power_menu();
    let rejected = f.submit();
    f.server.frames.borrow_mut().reject(rejected);
    tap(&mut f, 5);
    assert!(f.client.touch.is_empty() && f.input.router.events.is_empty());
    f.show();
    tap(&mut f, 7);
    assert!(!f.client.touch.is_empty());
}

#[test]
fn a_new_paint_step_blocks_primary_plane_even_with_a_single_root() {
    use crate::scene::{Paint, Plan};
    let mut f = Fixture::new();
    f.map_fullscreen();
    let scene = f.show();
    let mut plan = Plan::build(&scene).unwrap();
    assert!(plan.direct(&scene).is_some());
    plan.steps
        .push(Paint::Solid(plan.panel.app, [0., 0., 0., 0.1]));
    assert!(scene.scanout_candidate().is_some() && plan.direct(&scene).is_none());
}
