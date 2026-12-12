//! The client part of one output frame. The renderer and input router use
//! the same front-to-back order, rounded origins, clip and frozen regions.
use crate::{
    input::Input,
    panel::{Panel, Rect},
    server::{Dialogs, edge_to_edge, window_geometry, window_stack},
};
use smithay::{
    backend::renderer::{
        element::{Kind, surface::WaylandSurfaceRenderElement},
        gles::GlesRenderer,
        utils::RendererSurfaceStateUserData,
    },
    desktop::{PopupManager, layer_map_for_output},
    output::Output,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Physical, Point, Rectangle, Size},
    wayland::compositor::{
        RegionAttributes, SurfaceAttributes, SurfaceData, TraversalAction,
        with_surface_tree_downward,
    },
    wayland::shell::wlr_layer::Layer,
};

type LogicalPoint = Point<f64, Logical>;
type PixelPoint = Point<f64, Physical>;

pub struct Node<S> {
    pub surface: S,
    pub bounds: Rectangle<i32, Logical>,
    region: Option<RegionAttributes>,
}

impl<S> Node<S> {
    fn accepts(&self, point: LogicalPoint) -> bool {
        self.bounds.to_f64().contains(point)
            && self.region.as_ref().is_none_or(|region| {
                region.contains((point - self.bounds.loc.to_f64()).to_i32_round())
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
            if let Some(v) = view(states) {
                nodes.push(Node {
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
    ) -> Option<WaylandSurfaceRenderElement<GlesRenderer>> {
        let location = coords.origin.to_f64() + self.bounds.loc.to_f64().to_physical(coords.scale);
        smithay::wayland::compositor::with_states(&self.surface, |states| {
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
        })
    }
}

/// Keep this transform for the duration of a touch grab, even if a layer
/// with a different scale appears under the moving contact.
#[derive(Clone, Copy)]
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
    pub placement: Placement,
    pub nodes: Vec<Node<S>>,
    // Roots for Smithay's tree-based callback and presentation APIs.
    pub trees: Vec<S>,
}

impl<S> Window<S> {
    fn route(&self, point: PixelPoint) -> (LogicalPoint, Option<&Node<S>>) {
        let local = self.placement.coords.local(point);
        let hit = Rectangle::from_size(self.placement.clip)
            .to_f64()
            .contains(local)
            .then(|| self.nodes.iter().find(|node| node.accepts(local)))
            .flatten();
        (local, hit)
    }
}

pub struct LayerTree<S> {
    coords: Coordinates,
    nodes: Vec<Node<S>>,
    trees: Vec<S>,
}

impl LayerTree<WlSurface> {
    pub fn elements<'a>(
        &'a self,
        renderer: &'a mut GlesRenderer,
    ) -> impl Iterator<Item = WaylandSurfaceRenderElement<GlesRenderer>> + 'a {
        self.nodes
            .iter()
            .filter_map(move |node| node.element(renderer, self.coords))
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
    pub above: Vec<LayerTree<S>>,
    pub below: Vec<LayerTree<S>>,
    pub windows: Vec<Window<S>>,
    access: Access<S>,
}

impl<S: PartialEq> SceneSnapshot<S> {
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
    #[cfg(any(feature = "phone", test))]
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
            && &window.root == active
            && &node.surface == active
            && window.trees.len() == 1)
            .then_some(active)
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
        Self {
            above: Vec::new(),
            below: Vec::new(),
            windows: vec![Window {
                root: root.clone(),
                card: Rectangle::from_size(panel.output_size),
                placement,
                nodes,
                trees: vec![root.clone()],
            }],
            access: Access::Lock(root.clone()),
        }
    }

    fn blocked() -> Self {
        Self {
            above: Vec::new(),
            below: Vec::new(),
            windows: Vec::new(),
            access: Access::Blocked,
        }
    }

    pub fn trees(&self) -> impl Iterator<Item = &WlSurface> {
        self.windows
            .iter()
            .flat_map(|w| &w.trees)
            .chain(self.above.iter().chain(&self.below).flat_map(|l| &l.trees))
    }

    pub fn build(
        input: &Input,
        panel: &Panel,
        surfaces: &[WlSurface],
        dialogs: &Dialogs,
        output: &Output,
    ) -> Self {
        let lift = &input.lift;
        let zoom = lift.scale();
        let shade = if input.preview() {
            0.
        } else {
            input.shade.position
        };
        let mut scene = Self::blocked();
        if input.covered {
            return scene;
        }
        if input.shade.position == 0. {
            scene.access = Access::Desktop(None);
        }
        let map = layer_map_for_output(output);
        let scale = panel.pixels_per_logical;
        for plane in [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background] {
            for layer in map.layers_on(plane).rev() {
                let Some(geo) = map.layer_geometry(layer) else {
                    continue;
                };
                let coords = Coordinates {
                    origin: geo.loc.to_physical_precise_round(scale),
                    scale,
                };
                let mut nodes = Vec::new();
                let mut trees = Vec::new();
                let root = layer.wl_surface();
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
                        coords,
                        nodes,
                        trees,
                    });
                }
            }
        }
        if shade >= 1. || input.drawer.position >= 1. || zoom < 0.001 {
            return scene;
        }
        for (index, root) in surfaces.iter().enumerate() {
            let center = lift.center_x(index);
            if center + zoom / 2. <= 0. || center - zoom / 2. >= 1. {
                continue;
            }
            let bounds = window_geometry(root);
            if bounds.is_empty() {
                continue;
            }
            let card = crate::recents::bounds(lift, panel, index, Some(root));
            let available = (panel.app.size.w, panel.client_height(edge_to_edge(root))).into();
            let placement = Placement::fit(card, zoom, available, bounds.size);
            let mut trees = Vec::new();
            let mut nodes = Vec::new();
            for (window, origin) in window_stack(root, dialogs) {
                for (popup, pos) in PopupManager::popups_for_surface(&window) {
                    let offset = origin + window_geometry(&window).loc + pos - popup.geometry().loc;
                    append_tree(&mut nodes, popup.wl_surface(), offset);
                    trees.push(popup.wl_surface().clone());
                }
                append_tree(&mut nodes, &window, origin);
                trees.push(window);
            }
            if lift.active_index() == Some(index)
                && input.shade.position == 0.
                && input.drawer.position == 0.
            {
                scene.access = Access::Desktop(Some(root.clone()));
            }
            scene.windows.push(Window {
                root: root.clone(),
                card,
                placement,
                nodes,
                trees,
            });
        }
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
            .filter(|node| node.surface.is_alive())
            .map(|node| (node.surface.clone(), node.bounds.loc.to_f64()));
        Some((coords, focus))
    }
}

#[cfg(test)]
mod tests;
