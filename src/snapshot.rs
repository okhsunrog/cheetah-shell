//! One output frame with shell and client geometry. The renderer and input router use
//! the same front-to-back order, rounded origins, clip and frozen regions.
pub mod inspect;
mod visibility;
use crate::{
    panel::{Panel, Rect},
    server::{Dialogs, Room, window_geometry, window_stack},
    state::ShellState,
};
use smithay::{
    backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData},
    desktop::PopupManager,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Physical, Point, Rectangle, Size},
    wayland::compositor::{
        RegionAttributes, SurfaceAttributes, SurfaceData, TraversalAction,
        with_surface_tree_downward,
    },
    wayland::shell::wlr_layer::{KeyboardInteractivity, Layer},
};

type LogicalPoint = Point<f64, Logical>;
type PixelPoint = Point<f64, Physical>;

#[derive(Default, PartialEq)]
struct Content {
    damage: CommitCounter,
    source: Rectangle<f64, Logical>,
    scale: i32,
    transform: smithay::utils::Transform,
}

pub struct Node<S> {
    content: Content,
    pub version: u64,
    generation: u64,
    pub visible: bool,
    opaque: bool,
    pub surface: S,
    pub bounds: Rectangle<i32, Logical>,
    region: Option<RegionAttributes>,
}

impl<S> Node<S> {
    fn accepts(&self, point: LogicalPoint) -> bool {
        self.bounds.to_f64().contains(point)
            && self.region.as_ref().is_none_or(|region| {
                region.contains((point - self.bounds.loc.to_f64()).to_i32_floor())
            })
    }
}

fn append_tree(nodes: &mut Vec<Node<WlSurface>>, surface: &WlSurface, origin: Point<i32, Logical>) {
    let view = |states: &SurfaceData| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()?
            .lock()
            .unwrap()
            .view()
    };
    with_surface_tree_downward(
        surface,
        origin,
        |_, states, parent| match view(states) {
            Some(v) => TraversalAction::DoChildren(*parent + v.offset),
            None => TraversalAction::SkipChildren,
        },
        |surface, states, parent| {
            let Some(state) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let state = state.lock().unwrap();
            if let Some(v) = state.view() {
                let content = Content {
                    damage: state.current_commit(),
                    source: v.src,
                    scale: state.buffer_scale(),
                    transform: state.buffer_transform(),
                };
                let opaque = state.opaque_regions().is_some_and(|regions| {
                    regions
                        .iter()
                        .any(|r| r.contains_rect(Rectangle::from_size(v.dst)))
                });
                drop(state);
                nodes.push(Node {
                    visible: true,
                    opaque,
                    version: crate::presentation::version(states),
                    generation: crate::presentation::generation(states),
                    content,
                    surface: surface.clone(),
                    bounds: Rectangle::new(*parent + v.offset, v.dst),
                    region: states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone(),
                });
            }
        },
        |_, _, _| true,
    );
}

/// Keep this transform for the duration of a touch grab, even if a layer
/// with a different scale appears under the moving contact.
#[derive(Clone, Copy, PartialEq)]
pub struct Coordinates {
    pub origin: Point<i32, Physical>,
    pub scale: f64,
}

impl Coordinates {
    pub fn unscaled() -> Self {
        Self {
            origin: (0, 0).into(),
            scale: 1.,
        }
    }

    pub fn local(self, point: PixelPoint) -> LogicalPoint {
        (point - self.origin.to_f64()).to_logical(self.scale)
    }
}

#[derive(PartialEq)]
pub struct Placement {
    pub coords: Coordinates,
    pub clip: Size<i32, Logical>,
}

impl Placement {
    fn fit(
        card: Rect,
        zoom: f64,
        available: Size<i32, Physical>,
        clip: Size<i32, Logical>,
    ) -> Self {
        let w = f64::from(available.w);
        let h = f64::from(available.h);
        let fit = (w / f64::from(clip.w)).min(h / f64::from(clip.h));
        let offset = (
            (zoom * (w - fit * f64::from(clip.w)) / 2.).round() as i32,
            (zoom * (h - fit * f64::from(clip.h)) / 2.).round() as i32,
        );
        Self {
            coords: Coordinates {
                origin: card.loc + Point::from(offset),
                scale: zoom * fit,
            },
            clip,
        }
    }

    /// A window above the keyboard. One that is taller than its place keeps
    /// its size and moves up until the caret shows.
    fn typing(
        card: Rect,
        available: Size<i32, Physical>,
        clip: Size<i32, Logical>,
        caret: f64,
    ) -> Self {
        const MARGIN: f64 = 12.;
        let scale = f64::from(available.w) / f64::from(clip.w);
        let height = (scale * f64::from(clip.h)).round() as i32;
        let height = height.min(available.h).max(card.size.h);
        let mut placement = Self::fit(card, 1., (available.w, height).into(), clip);
        let scale = placement.coords.scale;
        let below = (caret + MARGIN) * scale - f64::from(card.size.h);
        let up = below.clamp(0., f64::from(height - card.size.h));
        placement.coords.origin.y -= up.round() as i32;
        placement
    }
}

pub struct Window<S = WlSurface> {
    pub root: S,
    pub task: Option<crate::wm::TaskId>,
    pub card: Rect,
    pub edge_to_edge: bool,
    // Front-to-back node prefix belonging to the active modal subtree.
    modal: Option<(S, usize)>,
    pub placement: Placement,
    pub nodes: Vec<Node<S>>,
    // The top-level and any child roles sharing this task.
    pub trees: Vec<S>,
}

impl<S> Window<S> {
    fn route(&self, point: PixelPoint) -> (LogicalPoint, Option<&Node<S>>) {
        let local = self.placement.coords.local(point);
        let eligible = self
            .modal
            .as_ref()
            .map_or(self.nodes.as_slice(), |(_, n)| &self.nodes[..*n]);
        let hit = Rectangle::from_size(self.placement.clip)
            .to_f64()
            .contains(local)
            .then(|| eligible.iter().find(|node| node.accepts(local)))
            .flatten();
        (local, hit)
    }
}

pub struct LayerTree<S> {
    plane: Layer,
    keyboard: KeyboardInteractivity,
    /// The on-screen keyboard.
    types: bool,
    pub coords: Coordinates,
    pub nodes: Vec<Node<S>>,
    trees: Vec<S>,
}

// Shell content can obscure all clients while their textures remain live.
// Overview and the drawer permit layer input without an interactive app.
enum Access<S> {
    Blocked,
    Desktop(Option<S>),
    Lock(S),
}

pub struct SceneSnapshot<S = WlSurface> {
    pub shell: Option<crate::layout::ShellFrame>,
    pub overlay: Option<crate::scene::Overlay>,
    pub above: Vec<LayerTree<S>>,
    pub below: Vec<LayerTree<S>>,
    pub windows: Vec<Window<S>>,
    access: Access<S>,
    links: Vec<inspect::Link>,
}

impl<S: PartialEq> SceneSnapshot<S> {
    /// Input regions and seat eligibility can change without changing any
    /// pixels. Compare rendered nodes in paint order, including layer planes.
    pub fn same_pixels(&self, other: &Self) -> bool {
        let nodes = |a: &[Node<S>], b: &[Node<S>]| {
            a.iter()
                .filter(|n| n.visible)
                .map(|n| (&n.surface, n.bounds, &n.content))
                .eq(b
                    .iter()
                    .filter(|n| n.visible)
                    .map(|n| (&n.surface, n.bounds, &n.content)))
        };
        let layers = |a: &[LayerTree<S>], b: &[LayerTree<S>]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| a.coords == b.coords && nodes(&a.nodes, &b.nodes))
        };
        self.overlay == other.overlay
            && self.shell == other.shell
            && layers(&self.above, &other.above)
            && layers(&self.below, &other.below)
            && self.windows.len() == other.windows.len()
            && self.windows.iter().zip(&other.windows).all(|(a, b)| {
                a.root == b.root
                    && a.card == b.card
                    && a.edge_to_edge == b.edge_to_edge
                    && a.placement == b.placement
                    && nodes(&a.nodes, &b.nodes)
            })
    }

    pub fn upper_layer_for(&self, surface: &S) -> Option<(&S, KeyboardInteractivity)> {
        if !matches!(self.access, Access::Desktop(_)) {
            return None;
        }
        let layer = self
            .above
            .iter()
            .find(|l| l.nodes.iter().any(|n| &n.surface == surface))?;
        Some((layer.trees.last()?, layer.keyboard))
    }

    pub fn layer_keyboard(
        &self,
        selected: Option<&S>,
        allowed: impl Fn(&S, KeyboardInteractivity) -> bool,
    ) -> Option<&S> {
        if !matches!(self.access, Access::Desktop(_)) {
            return None;
        }
        let mut requested = None;
        for layer in &self.above {
            let Some(root) = layer.trees.last() else {
                continue;
            };
            match layer.keyboard {
                KeyboardInteractivity::Exclusive if allowed(root, layer.keyboard) => {
                    return Some(root);
                }
                KeyboardInteractivity::OnDemand
                    if Some(root) == selected && allowed(root, layer.keyboard) =>
                {
                    requested = Some(root)
                }
                _ => {}
            }
        }
        requested
    }

    /// Where a surface begins in the coordinates of its window.
    pub fn origin(&self, surface: &S) -> Option<LogicalPoint> {
        self.windows
            .iter()
            .flat_map(|w| &w.nodes)
            .chain(self.above.iter().flat_map(|l| &l.nodes))
            .find(|node| &node.surface == surface)
            .map(|node| node.bounds.loc.to_f64())
    }

    pub fn upper_layer_hit(&self, point: PixelPoint) -> bool {
        self.upper_layer_at(point).is_some()
    }

    /// Whether the panel under a finger is the on-screen keyboard.
    pub fn upper_layer_at(&self, point: PixelPoint) -> Option<bool> {
        matches!(self.access, Access::Desktop(_))
            .then(|| self.layer_at(point))
            .flatten()
            .map(|(layer, _)| layer.types)
    }

    fn layer_at(&self, point: PixelPoint) -> Option<(&LayerTree<S>, &Node<S>)> {
        self.above.iter().find_map(|layer| {
            let local = layer.coords.local(point);
            layer
                .nodes
                .iter()
                .find(|node| node.accepts(local))
                .map(|hit| (layer, hit))
        })
    }

    fn target(
        &self,
        root: Option<&S>,
        locked: bool,
        point: PixelPoint,
    ) -> Option<(Coordinates, Option<&Node<S>>)> {
        match (&self.access, locked) {
            (Access::Desktop(_), false) => {
                if let Some((layer, node)) = self.layer_at(point) {
                    return Some((layer.coords, Some(node)));
                }
            }
            (Access::Lock(_), true) => {}
            _ => return None,
        }
        let window = self.active_window(root?)?;
        Some((window.placement.coords, window.route(point).1))
    }

    /// The backend still validates format, opacity, transform and import.
    pub fn scanout_candidate(&self) -> Option<&S> {
        let Access::Desktop(Some(active)) = &self.access else {
            return None;
        };
        let [window] = self.windows.as_slice() else {
            return None;
        };
        let [node] = window.nodes.as_slice() else {
            return None;
        };
        // The primary plane cannot show any lower content. Even a
        // fractional-scale gap must not get zero-copy feedback.
        (self.overlay.is_none()
            && self.above.is_empty()
            && !self.below.iter().flat_map(|l| &l.nodes).any(|n| n.visible)
            && node.visible
            && self
                .shell
                .as_ref()
                .is_none_or(|f| window.card == Rectangle::from_size(f.panel.output_size))
            && &window.root == active
            && &node.surface == active
            && window.trees.len() == 1)
            .then_some(active)
    }

    pub fn modal(&self, active: &S) -> Option<&S> {
        self.active_window(active)?
            .modal
            .as_ref()
            .map(|(surface, _)| surface)
    }

    fn active_window(&self, active: &S) -> Option<&Window<S>> {
        match &self.access {
            Access::Desktop(Some(id)) | Access::Lock(id) if active == id => {}
            _ => return None,
        }
        self.windows.iter().find(|w| &w.root == active)
    }
}

impl SceneSnapshot {
    pub fn lock(surface: Option<&WlSurface>, panel: &Panel) -> Self {
        let Some(root) = surface else {
            return Self::blocked();
        };
        let mut nodes = Vec::new();
        append_tree(&mut nodes, root, (0, 0).into());
        let scale = panel.pixels_per_logical;
        let placement = Placement {
            coords: Coordinates {
                origin: (0, 0).into(),
                scale,
            },
            clip: panel.output_size.to_f64().to_logical(scale).to_i32_ceil(),
        };
        let mut frame = Self {
            shell: None,
            overlay: None,
            above: Vec::new(),
            below: Vec::new(),
            windows: vec![Window {
                modal: None,
                root: root.clone(),
                task: None,
                card: Rectangle::from_size(panel.output_size),
                edge_to_edge: false,
                placement,
                nodes,
                trees: vec![root.clone()],
            }],
            access: Access::Lock(root.clone()),
            links: Vec::new(),
        };
        frame.classify(Rectangle::from_size(panel.output_size));
        frame
    }

    fn blocked() -> Self {
        Self {
            shell: None,
            overlay: None,
            above: Vec::new(),
            below: Vec::new(),
            windows: Vec::new(),
            access: Access::Blocked,
            links: Vec::new(),
        }
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node<WlSurface>> {
        self.windows
            .iter()
            .flat_map(|w| &w.nodes)
            .chain(self.above.iter().chain(&self.below).flat_map(|l| &l.nodes))
            .filter(|node| node.visible)
    }

    /// No submission will carry this update. Don't let a later unrelated
    /// flip report its presentation. Frame requests can still make progress.
    pub fn skip_frame(&self) -> bool {
        let mut pending = false;
        for node in self.nodes() {
            smithay::wayland::compositor::with_states(&node.surface, |states| {
                if crate::presentation::version(states) != node.version
                    || crate::presentation::generation(states) != node.generation
                {
                    return;
                }
                drop(crate::presentation::take(states, node.version));
                pending |= !states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty();
            });
        }
        pending
    }

    pub fn send_callbacks(&self, elapsed: std::time::Duration) {
        for node in self.nodes() {
            smithay::wayland::compositor::with_states(&node.surface, |states| {
                if crate::presentation::version(states) != node.version
                    || crate::presentation::generation(states) != node.generation
                {
                    return;
                }
                for callback in states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .drain(..)
                {
                    callback.done(elapsed.as_millis() as u32);
                }
            });
        }
    }

    /// Called only after output acceptance. A rejected submission leaves
    /// feedback on its surface, eligible for a retry of the same commit.
    pub fn feedback(
        &self,
        output: &smithay::output::Output,
        omitted: &[WlSurface],
    ) -> crate::presentation::Batch {
        let mut feedback = Vec::new();
        for node in self.nodes() {
            if let Some(callback) =
                smithay::wayland::compositor::with_states(&node.surface, |states| {
                    crate::presentation::take(states, node.version)
                })
                && !omitted.contains(&node.surface)
            {
                feedback.push(callback);
            }
        }
        (output.clone(), feedback)
    }

    pub fn build(
        layout: crate::layout::ShellFrame,
        dialogs: &Dialogs,
        layers: &[crate::server::layers::Placement],
    ) -> Self {
        let panel = layout.panel;
        let mut scene = Self::blocked();
        let policy = layout.policy;
        scene.shell = Some(layout);
        if policy.view().is_none() {
            return scene;
        }
        if policy.accepts_layers() {
            scene.access = Access::Desktop(None);
        }
        let scale = panel.pixels_per_logical;
        for layer in layers {
            let plane = layer.plane;
            let coords = Coordinates {
                origin: layer.origin.to_physical_precise_round(scale),
                scale,
            };
            let mut nodes = Vec::new();
            let mut trees = Vec::new();
            let root = &layer.root;
            for (popup, pos) in PopupManager::popups_for_surface(root) {
                append_tree(&mut nodes, popup.wl_surface(), pos - popup.geometry().loc);
                trees.push(popup.wl_surface().clone());
            }
            append_tree(&mut nodes, root, (0, 0).into());
            trees.push(root.clone());
            if !nodes.is_empty() {
                let stack = match plane {
                    Layer::Overlay | Layer::Top => &mut scene.above,
                    _ => &mut scene.below,
                };
                stack.push(LayerTree {
                    plane,
                    keyboard: layer.keyboard,
                    types: layer.types,
                    coords,
                    nodes,
                    trees,
                });
            }
        }
        let layout = scene.shell.as_ref().unwrap();
        for placement in &layout.placements {
            let crate::wm::Content::Window(_, root) = &placement.content else {
                continue;
            };
            let task = placement.task;
            let bounds = window_geometry(root);
            if bounds.is_empty() {
                continue;
            }
            let card = placement.bounds;
            let room = Room::of(root);
            let edge_to_edge = room.edge_to_edge;
            let available = panel.client_area(edge_to_edge).size;
            let mut placement = Placement::fit(card, layout.card_scale, available, bounds.size);
            if let Some(caret) = room.yields() {
                placement = Placement::typing(card, available, bounds.size, caret);
            }
            let mut trees = Vec::new();
            let mut nodes = Vec::new();
            let mut modal = None;
            for (window, origin) in window_stack(root, dialogs) {
                for (popup, pos) in PopupManager::popups_for_surface(&window) {
                    let offset = origin + window_geometry(&window).loc + pos - popup.geometry().loc;
                    append_tree(&mut nodes, popup.wl_surface(), offset);
                    trees.push(popup.wl_surface().clone());
                }
                append_tree(&mut nodes, &window, origin);
                if dialogs.modal(root) == Some(&window) {
                    modal = Some((window.clone(), nodes.len()));
                }
                trees.push(window);
            }
            if policy.permits_task(task) {
                scene.access = Access::Desktop(Some(root.clone()));
            }
            scene.windows.push(Window {
                modal,
                root: root.clone(),
                task: Some(task),
                card,
                edge_to_edge,
                placement,
                nodes,
                trees,
            });
        }
        scene.classify(Rectangle::from_size(panel.output_size));
        scene
    }

    /// Diagnostic projections may inspect live input but never change the
    /// window tree, transforms, access or display policy of the sampled frame.
    pub fn inspect_with(mut self, input: &ShellState) -> Self {
        if input.playground.is_some()
            && self
                .shell
                .as_ref()
                .is_some_and(|f| f.policy.view().is_some())
        {
            self.links = self.collect_links();
            // The input map itself becomes visible when diagnostics are
            // enabled. A client can change it without changing its buffer.
            self.overlay = input.diagnostic_overlay(&self);
        }
        self
    }

    pub fn input_at(
        &self,
        root: Option<&WlSurface>,
        locked: bool,
        point: PixelPoint,
    ) -> Option<(Coordinates, Option<(WlSurface, LogicalPoint)>)> {
        let (coords, hit) = self.target(root, locked, point)?;
        // Check liveness after picking. Never click through a destroyed popup.
        let focus = hit
            .filter(|node| {
                node.surface.is_alive()
                    && smithay::wayland::compositor::with_states(&node.surface, |data| {
                        crate::presentation::generation(data) == node.generation
                    })
            })
            .map(|node| (node.surface.clone(), node.bounds.loc.to_f64()));
        Some((coords, focus))
    }
}

#[cfg(test)]
mod tests;
