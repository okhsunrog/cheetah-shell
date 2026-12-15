//! One output frame with shell and client geometry. The renderer and input router use
//! the same front-to-back order, rounded origins, clip and frozen regions.
mod visibility;
use crate::{
    panel::{Panel, Rect},
    server::{Dialogs, edge_to_edge, window_geometry, window_stack},
    state::ShellState,
};
use smithay::{
    backend::renderer::{
        element::{Kind, surface::WaylandSurfaceRenderElement},
        gles::GlesRenderer,
        utils::{CommitCounter, RendererSurfaceStateUserData},
    },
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

impl Node<WlSurface> {
    pub fn element(
        &self,
        renderer: &mut GlesRenderer,
        coords: Coordinates,
        omitted: &mut Vec<WlSurface>,
    ) -> Option<WaylandSurfaceRenderElement<GlesRenderer>> {
        if !self.visible {
            return None;
        }
        let location = coords.origin.to_f64() + self.bounds.loc.to_f64().to_physical(coords.scale);
        let element = smithay::wayland::compositor::with_states(&self.surface, |states| {
            match WaylandSurfaceRenderElement::from_surface(
                renderer,
                &self.surface,
                states,
                location,
                1.,
                Kind::Unspecified,
            ) {
                Ok(element) => element,
                Err(error) => {
                    tracing::warn!(%error, "surface import failed");
                    None
                }
            }
        });
        if element.is_none() {
            omitted.push(self.surface.clone());
        }
        element
    }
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
}

pub struct Window<S = WlSurface> {
    pub root: S,
    pub card: Rect,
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
    keyboard: KeyboardInteractivity,
    coords: Coordinates,
    nodes: Vec<Node<S>>,
    trees: Vec<S>,
}

impl LayerTree<WlSurface> {
    pub fn elements<'a>(
        &'a self,
        renderer: &'a mut GlesRenderer,
        omitted: &'a mut Vec<WlSurface>,
    ) -> impl Iterator<Item = WaylandSurfaceRenderElement<GlesRenderer>> + 'a {
        self.nodes
            .iter()
            .filter_map(move |node| node.element(renderer, self.coords, omitted))
    }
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
    pub above: Vec<LayerTree<S>>,
    pub below: Vec<LayerTree<S>>,
    pub windows: Vec<Window<S>>,
    access: Access<S>,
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
        self.shell == other.shell
            && layers(&self.above, &other.above)
            && layers(&self.below, &other.below)
            && self.windows.len() == other.windows.len()
            && self.windows.iter().zip(&other.windows).all(|(a, b)| {
                a.root == b.root
                    && a.card == b.card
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

    pub fn upper_layer_hit(&self, point: PixelPoint) -> bool {
        matches!(self.access, Access::Desktop(_)) && self.layer_at(point).is_some()
    }

    fn layer_at(&self, point: PixelPoint) -> Option<(Coordinates, &Node<S>)> {
        self.above.iter().find_map(|layer| {
            let local = layer.coords.local(point);
            layer
                .nodes
                .iter()
                .find(|node| node.accepts(local))
                .map(|hit| (layer.coords, hit))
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
                if let Some((coords, node)) = self.layer_at(point) {
                    return Some((coords, Some(node)));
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
        (self.above.is_empty()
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
            above: Vec::new(),
            below: Vec::new(),
            windows: vec![Window {
                modal: None,
                root: root.clone(),
                card: Rectangle::from_size(panel.output_size),
                placement,
                nodes,
                trees: vec![root.clone()],
            }],
            access: Access::Lock(root.clone()),
        };
        frame.classify(Rectangle::from_size(panel.output_size));
        frame
    }

    fn blocked() -> Self {
        Self {
            shell: None,
            above: Vec::new(),
            below: Vec::new(),
            windows: Vec::new(),
            access: Access::Blocked,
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
        input: &ShellState,
        layout: crate::layout::ShellFrame,
        dialogs: &Dialogs,
        layers: &[crate::server::layers::Placement],
    ) -> Self {
        let panel = layout.panel;
        let mut scene = Self::blocked();
        scene.shell = Some(layout);
        if input.covered {
            return scene;
        }
        if !input.shade.engaged() {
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
                    keyboard: layer.keyboard,
                    coords,
                    nodes,
                    trees,
                });
            }
        }
        let layout = scene.shell.as_ref().unwrap();
        for placement in &layout.placements {
            let Some(index) = input.wm.index(placement.task) else {
                continue;
            };
            let task = &input.wm.tasks()[index];
            let Some(root) = task.surface() else { continue };
            let bounds = window_geometry(root);
            if bounds.is_empty() {
                continue;
            }
            let card = placement.bounds;
            let available = panel.client_area(edge_to_edge(root)).size;
            let placement = Placement::fit(card, input.wm.lift.scale(), available, bounds.size);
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
            if layout.view == crate::wm::View::Application(task.id)
                && !input.shade.engaged()
                && !input.drawer.engaged()
            {
                scene.access = Access::Desktop(Some(root.clone()));
            }
            scene.windows.push(Window {
                modal,
                root: root.clone(),
                card,
                placement,
                nodes,
                trees,
            });
        }
        scene.classify(Rectangle::from_size(panel.output_size));
        scene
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
