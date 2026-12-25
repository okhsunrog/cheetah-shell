use super::*;
use crate::presentation::Presentation;
use smithay::wayland::compositor::RectangleKind;

fn window() -> Window<u32> {
    let card = crate::panel::rect(20, 40, 350, 720);
    let mut region = RegionAttributes::default();
    region
        .rects
        .push((RectangleKind::Add, Rectangle::from_size((30, 30).into())));
    region.rects.push((
        RectangleKind::Subtract,
        Rectangle::new((10, 10).into(), (10, 10).into()),
    ));
    Window {
        task: None,
        edge_to_edge: false,
        modal: None,
        root: 1,
        card,
        placement: Placement::fit(card, 1., card.size, (100, 200).into()),
        nodes: vec![
            Node {
                content: Content::default(),
                version: 1,
                generation: 0,
                visible: true,
                opaque: false,
                surface: 2,
                bounds: Rectangle::new((5, 10).into(), (30, 30).into()),
                region: Some(region),
            },
            Node {
                content: Content::default(),
                version: 1,
                generation: 0,
                visible: true,
                opaque: false,
                surface: 1,
                bounds: Rectangle::new((-5, -10).into(), (120, 220).into()),
                region: None,
            },
        ],
        trees: vec![1],
    }
}

fn scene(interactive: Option<u32>) -> SceneSnapshot<u32> {
    SceneSnapshot {
        links: Vec::new(),
        shell: None,
        overlay: None,
        above: Vec::new(),
        below: Vec::new(),
        windows: vec![window()],
        access: Access::Desktop(interactive),
    }
}

#[test]
fn clip_letterbox_and_subsurface_input_hole() {
    let w = window();
    // 10 physical pixels of vertical letterbox at either end.
    assert_eq!(w.placement.coords.origin, (20, 50).into());
    let pick = |x, y| w.route((x, y).into()).1.map(|node| node.surface);
    assert_eq!(pick(20., 49.), None);
    assert_eq!(pick(20., 50.), Some(1));
    assert_eq!(pick(370., 50.), None);
    assert_eq!(pick(20., 750.), None);
    assert_eq!(pick(55., 102.5), Some(2));
    assert_eq!(pick(90., 137.5), Some(1));
    let (p, hit) = w.route((55., 102.5).into());
    assert_eq!(p - hit.unwrap().bounds.loc.to_f64(), (5., 5.).into());
}

#[test]
fn a_contact_on_the_glass_reaches_the_same_client_point_at_either_resolution() {
    use crate::panel::{Panel, Rotation};
    let route = |mode: (i32, i32), contact: [f64; 2]| {
        let panel = Panel::new(mode.into(), Rotation::Upright, true);
        let app = panel.app;
        let mut shell = ShellState::new(false);
        shell.configure_geometry(&panel, crate::shell_ui::Atlas::new(&panel));
        let [x, y] = shell.content(contact[0], contact[1]);
        let pixel: PixelPoint = (
            x * f64::from(app.size.w) + f64::from(app.loc.x),
            y * f64::from(app.size.h) + f64::from(app.loc.y),
        )
            .into();
        // A maximized client as the server configures and the scene places it.
        let available: Size<i32, Physical> = (app.size.w, panel.client_height(false)).into();
        let client = available
            .to_f64()
            .to_logical(panel.pixels_per_logical)
            .to_i32_round();
        let card = Rectangle::new(app.loc, available);
        let placement = Placement::fit(card, 1., available, client);
        (client, placement.coords.local(pixel))
    };
    for contact in [[0.5, 0.5], [0.08, 0.9], [0.97, 0.06]] {
        let (full_size, full) = route((1440, 3120), contact);
        let (small_size, small) = route((1080, 2340), contact);
        assert_eq!(full_size, (411, 826).into());
        assert_eq!(small_size, full_size);
        // Within half a logical pixel, less than one pixel of either mode.
        assert!((full.x - small.x).abs() < 0.5, "{full:?} {small:?}");
        assert!((full.y - small.y).abs() < 0.5, "{full:?} {small:?}");
    }
}

#[test]
fn animation_uses_the_renderers_rounded_origin() {
    let placement = Placement::fit(
        crate::panel::rect(31, 72, 175, 361),
        0.5,
        (350, 722).into(),
        (100, 200).into(),
    );
    assert_eq!(placement.coords.origin, (31, 78).into());
    assert_eq!(
        placement.coords.local((48.5, 113.).into()),
        (10., 20.).into()
    );
}

#[test]
fn shown_geometry_survives_delayed_flip_but_current_policy_can_revoke_it() {
    let mut output = Presentation::default();
    let first = output.begin(scene(Some(1)));
    assert!(output.shown().is_none());
    assert!(output.complete(first));
    let mut next = scene(Some(1));
    next.windows[0].nodes.remove(0);
    let pending = output.begin(next);
    let hit = |s: &SceneSnapshot<u32>| {
        s.active_window(&1)
            .unwrap()
            .route((55., 102.5).into())
            .1
            .unwrap()
            .surface
    };
    assert!(!output.ready());
    assert_eq!(hit(output.shown().unwrap()), 2);
    // Already switched logical focus. Never send input to the old root or
    // to the unseen replacement even if it occupies the same card index.
    assert!(output.shown().unwrap().active_window(&3).is_none());
    assert!(!output.complete(first));
    assert_eq!(hit(output.shown().unwrap()), 2);
    assert!(output.complete(pending));
    assert_eq!(hit(output.shown().unwrap()), 1);
    // Overview and the shade retain a painted window without client input.
    let card = output.begin(scene(None));
    assert!(output.complete(card));
    let shown = output.shown().unwrap();
    assert_eq!(shown.windows.len(), 1);
    assert!(shown.active_window(&1).is_none());
}

#[test]
fn stale_completion_after_reset_cannot_publish_or_acknowledge_lock() {
    let mut output = Presentation::default();
    let old = output.begin(scene(Some(1)));
    output.invalidate();
    let secure = output.begin(scene(None));
    assert!(!output.complete(old));
    assert!(output.shown_id().is_none());
    assert!(!output.ready());
    assert!(output.complete(secure));
    assert_eq!(output.shown_id(), Some(secure));
    assert!(output.ready());
}

#[test]
fn layer_capture_cannot_redirect_a_contact_or_leak_through_lock() {
    let point = (55., 102.5).into();
    let mut scene = scene(Some(1));
    let (grab, _) = scene.target(Some(&1), false, point).unwrap();
    scene.above.push(LayerTree {
        plane: Layer::Top,
        keyboard: Default::default(),
        types: false,
        coords: Coordinates {
            origin: (50, 100).into(),
            scale: 2.5,
        },
        nodes: vec![Node {
            content: Content::default(),
            version: 1,
            generation: 0,
            visible: true,
            opaque: false,
            surface: 3,
            bounds: Rectangle::from_size((10, 10).into()),
            region: None,
        }],
        trees: vec![3],
    });
    let (layer, hit) = scene.target(Some(&1), false, point).unwrap();
    assert_eq!(hit.unwrap().surface, 3);
    assert_eq!(layer.local(point), (2., 1.).into());
    assert_eq!(grab.local(point), (10., 15.).into());
    assert!(scene.target(Some(&1), true, point).is_none());
    scene.access = Access::Blocked;
    assert!(scene.target(Some(&1), false, point).is_none());
    scene.access = Access::Lock(1);
    scene.above.clear();
    assert!(scene.target(Some(&1), false, point).is_none());
    assert!(scene.target(Some(&1), true, point).is_some());
}

#[test]
fn direct_requires_a_single_interactive_root_without_overlay() {
    let mut scene = scene(Some(1));
    assert_eq!(scene.scanout_candidate(), None); // subsurface
    scene.windows[0].nodes.remove(0);
    assert_eq!(scene.scanout_candidate(), Some(&1));
    scene.windows[0].trees.push(4);
    assert_eq!(scene.scanout_candidate(), None); // popup
    scene.windows[0].trees.pop();
    scene.above.push(LayerTree {
        plane: Layer::Top,
        keyboard: Default::default(),
        types: false,
        coords: Coordinates::unscaled(),
        nodes: window().nodes,
        trees: vec![3],
    });
    assert_eq!(scene.scanout_candidate(), None);
    let mut lower = scene.above.pop().unwrap();
    lower.plane = Layer::Bottom;
    scene.below.push(lower);
    assert_eq!(scene.scanout_candidate(), None);
    for node in &mut scene.below[0].nodes {
        node.visible = false;
    }
    assert_eq!(scene.scanout_candidate(), Some(&1));
    scene.access = Access::Desktop(None);
    assert_eq!(scene.scanout_candidate(), None);
    scene.access = Access::Lock(1);
    assert_eq!(scene.scanout_candidate(), None);
}

#[test]
fn metadata_changes_can_reuse_a_frame_but_visible_damage_cannot() {
    let mut frames = Presentation::default();
    let id = frames.begin(scene(Some(1)));
    assert!(frames.complete(id));
    let mut next = scene(None);
    next.windows[0].nodes[0].region = None;
    assert!(frames.shown().unwrap().same_pixels(&next));
    frames.update_metadata(next);
    assert_eq!(frames.shown_id(), Some(id));
    assert!(frames.shown().unwrap().active_window(&1).is_none());
    let shown = frames.shown().unwrap();
    let mut next = scene(None);
    next.windows[0].nodes[1].content.damage.increment();
    assert!(!shown.same_pixels(&next));
    let mut next = scene(None);
    next.windows[0].nodes[0].content.source.loc.x += 0.5;
    assert!(!shown.same_pixels(&next));
    let mut next = scene(None);
    next.windows[0].placement.coords.scale *= 0.75;
    assert!(!shown.same_pixels(&next));
    let mut next = scene(None);
    next.windows[0].nodes.swap(0, 1);
    assert!(!shown.same_pixels(&next));
}

#[test]
fn shell_only_motion_cannot_be_published_as_input_only_metadata() {
    use crate::{layout::ShellFrame, panel::Rotation, shell_ui::Atlas};
    let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
    let atlas = Atlas::new(&panel);
    let mut shell = ShellState::new(false);
    shell.configure_geometry(&panel, atlas);
    let build = |s: &ShellState| {
        let mut frame = scene(None);
        frame.shell = Some(ShellFrame::new(s, panel, atlas, 3, 0, 0, false));
        frame
    };
    let mut frames = Presentation::default();
    let first = frames.begin(build(&shell));
    assert!(frames.complete(first));
    assert!(frames.shown().unwrap().same_pixels(&build(&shell)));
    let original = frames.shown().unwrap().shell.as_ref().unwrap().drawer_top();
    shell.drawer.position = 0.5;
    let next = build(&shell);
    assert!(!frames.shown().unwrap().same_pixels(&next));
    let pending = frames.begin(next);
    assert_eq!(
        frames.shown().unwrap().shell.as_ref().unwrap().drawer_top(),
        original
    );
    assert!(frames.complete(pending));
    assert!(frames.shown().unwrap().shell.as_ref().unwrap().drawer_top() < original);
}

#[test]
fn opaque_content_can_hide_pixels_without_claiming_input() {
    let mut s = scene(Some(1));
    s.windows[0].placement.coords.scale = 3.491;
    let child = &mut s.windows[0].nodes[0];
    child.bounds = Rectangle::from_size((100, 200).into());
    child.opaque = true;
    child.region = Some(RegionAttributes::default());
    let output = Rectangle::from_size((400, 800).into());
    s.classify(output);
    assert!(s.windows[0].nodes[0].visible);
    assert!(!s.windows[0].nodes[1].visible);
    assert_eq!(
        s.target(Some(&1), false, (60., 150.).into())
            .unwrap()
            .1
            .unwrap()
            .surface,
        1
    );
    s.windows[0].nodes[0].bounds.size.w -= 1;
    s.classify(output);
    assert!(s.windows[0].nodes[1].visible);
}

#[test]
fn subpixel_input_uses_the_pixel_containing_the_point() {
    let w = window();
    let node = &w.nodes[0];
    assert!(node.accepts((14.99, 20.).into()));
    assert!(!node.accepts((15., 20.).into()));
    assert!(node.accepts((34.99, 15.).into()));
}

#[test]
fn a_window_above_the_keyboard_is_never_scaled_and_follows_its_caret() {
    let full = (1000, 2000).into();
    let card = crate::panel::rect(0, 100, 1000, 1200);
    let place = |height: i32, caret: f64| {
        let placement = Placement::typing(card, full, (500, height).into(), caret);
        assert_eq!(placement.coords.scale, 2.);
        placement.coords.origin.y
    };
    // It fits, wherever the caret is.
    assert_eq!((place(600, 0.), place(600, 590.)), (100, 100));
    // It has not made room yet, or cannot.
    assert_eq!(place(1000, 0.), 100);
    assert_eq!(place(1000, 588.), 100);
    assert_eq!(place(1000, 688.), -100);
    assert_eq!(place(1000, 5000.), 100 - 800);
}
