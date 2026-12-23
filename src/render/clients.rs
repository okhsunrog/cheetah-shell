//! Import the selected nodes. Do not rediscover topology during a draw.
use crate::snapshot::{Coordinates, LayerTree, Node, SceneSnapshot};
#[cfg(feature = "phone")]
use smithay::backend::renderer::{
    element::{Element as _, Id},
    utils::CommitCounter,
};
use smithay::{
    backend::renderer::{
        ImportAll, Renderer,
        element::{
            Kind,
            surface::WaylandSurfaceRenderElement,
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::Rectangle,
};

type Surface<R> = WaylandSurfaceRenderElement<R>;
pub(crate) type Card<R> =
    RelocateRenderElement<RescaleRenderElement<CropRenderElement<Surface<R>>>>;

pub(crate) struct Clients<R: Renderer + ImportAll> {
    pub windows: Vec<Card<R>>,
    pub above: Vec<Surface<R>>,
    pub below: Vec<Surface<R>>,
}

impl<R: Renderer + ImportAll> Clients<R>
where
    R::TextureId: Clone + 'static,
{
    /// A number that changes when a client or the shell has painted.
    /// `revision` counts the shell's paints.
    #[cfg(feature = "phone")]
    pub fn content(&self, revision: u64) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        revision.hash(&mut hash);
        let mut add = |id: &Id, commit: CommitCounter| {
            (id, commit.distance(Some(CommitCounter::default()))).hash(&mut hash);
        };
        for e in &self.windows {
            add(e.id(), e.current_commit());
        }
        for e in self.below.iter().chain(&self.above) {
            add(e.id(), e.current_commit());
        }
        hash.finish()
    }

    pub fn import(
        renderer: &mut R,
        snapshot: &SceneSnapshot,
        omitted: &mut Vec<WlSurface>,
    ) -> Self {
        let mut elements = Vec::new();
        for window in &snapshot.windows {
            let placement = &window.placement;
            let clip = Rectangle::from_size(placement.clip.to_physical(1));
            for node in &window.nodes {
                let Some(surface) = node.element(renderer, Coordinates::unscaled(), omitted) else {
                    continue;
                };
                let Some(elem) = CropRenderElement::from_element(surface, 1., clip) else {
                    omitted.push(node.surface.clone());
                    continue;
                };
                let scaled =
                    RescaleRenderElement::from_element(elem, (0, 0).into(), placement.coords.scale);
                elements.push(RelocateRenderElement::from_element(
                    scaled,
                    placement.coords.origin,
                    Relocate::Relative,
                ));
            }
        }
        let mut below = Vec::new();
        let mut above = Vec::new();
        for layer in &snapshot.below {
            below.extend(layer.elements(renderer, omitted));
        }
        for layer in &snapshot.above {
            above.extend(layer.elements(renderer, omitted));
        }
        Self {
            windows: elements,
            above,
            below,
        }
    }
}

impl Node<WlSurface> {
    fn element<R: Renderer + ImportAll>(
        &self,
        renderer: &mut R,
        coords: Coordinates,
        omitted: &mut Vec<WlSurface>,
    ) -> Option<WaylandSurfaceRenderElement<R>>
    where
        R::TextureId: Clone + 'static,
    {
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

impl LayerTree<WlSurface> {
    fn elements<'a, R: Renderer + ImportAll>(
        &'a self,
        renderer: &'a mut R,
        omitted: &'a mut Vec<WlSurface>,
    ) -> impl Iterator<Item = WaylandSurfaceRenderElement<R>> + 'a
    where
        R::TextureId: Clone + 'static,
    {
        self.nodes
            .iter()
            .filter_map(move |node| node.element(renderer, self.coords, omitted))
    }
}

/// The surfaces of the lock screen, and nothing of the shell.
pub(crate) fn protected<R: Renderer + ImportAll>(
    snapshot: &crate::snapshot::SceneSnapshot,
    renderer: &mut R,
    omitted: &mut Vec<WlSurface>,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::new();
    for window in &snapshot.windows {
        elements.extend(
            window
                .nodes
                .iter()
                .filter_map(|node| node.element(renderer, window.placement.coords, omitted)),
        );
    }
    elements
}
