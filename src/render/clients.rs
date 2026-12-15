//! Import the selected nodes. Do not rediscover topology during a draw.
use crate::snapshot::{Coordinates, LayerTree, Node, SceneSnapshot};
use smithay::{
    backend::renderer::{
        Color32F, Frame, Renderer,
        element::{
            Kind,
            surface::WaylandSurfaceRenderElement,
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
        },
        gles::{GlesRenderer, GlesTarget},
        sync::SyncPoint,
        utils::draw_render_elements,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Physical, Rectangle, Size, Transform},
};

type Surface = WaylandSurfaceRenderElement<GlesRenderer>;
pub(super) type Card = RelocateRenderElement<RescaleRenderElement<CropRenderElement<Surface>>>;

pub(super) struct Clients {
    pub windows: Vec<Card>,
    pub above: Vec<Surface>,
    pub below: Vec<Surface>,
}

impl Clients {
    pub fn import(
        renderer: &mut GlesRenderer,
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
    fn element(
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

impl LayerTree<WlSurface> {
    fn elements<'a>(
        &'a self,
        renderer: &'a mut GlesRenderer,
        omitted: &'a mut Vec<WlSurface>,
    ) -> impl Iterator<Item = WaylandSurfaceRenderElement<GlesRenderer>> + 'a {
        self.nodes
            .iter()
            .filter_map(move |node| node.element(renderer, self.coords, omitted))
    }
}

pub(super) fn protected(
    snapshot: &crate::snapshot::SceneSnapshot,
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    mode: Size<i32, Physical>,
    transform: Transform,
    scale: f64,
    omitted: &mut Vec<WlSurface>,
) -> anyhow::Result<SyncPoint> {
    let mut elements = Vec::new();
    for window in &snapshot.windows {
        elements.extend(
            window
                .nodes
                .iter()
                .filter_map(|node| node.element(renderer, window.placement.coords, omitted)),
        );
    }
    let damage = [Rectangle::from_size(transform.transform_size(mode))];
    let mut frame = renderer.render(target, mode, transform)?;
    super::clear_target(&mut frame, Color32F::BLACK)?;
    draw_render_elements(&mut frame, scale, &elements, &damage)?;
    Ok(frame.finish()?)
}
