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
        root: 1,
        card,
        placement: Placement::fit(card, 1., card.size, (100, 200).into()),
        nodes: vec![
            Node {
                content: Content::default(),
                surface: 2,
                bounds: Rectangle::new((5, 10).into(), (30, 30).into()),
                region: Some(region),
            },
            Node {
                content: Content::default(),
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
        coords: Coordinates {
            origin: (50, 100).into(),
            scale: 2.5,
        },
        nodes: vec![Node {
            content: Content::default(),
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
        coords: Coordinates::unscaled(),
        nodes: window().nodes,
        trees: vec![3],
    });
    assert_eq!(scene.scanout_candidate(), None);
    scene.above.clear();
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
