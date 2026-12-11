use crate::gesture::Lift;
use anyhow::Result;
use smithay::{
    backend::renderer::{
        Color32F, Frame, Renderer, Texture,
        element::{
            Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            utils::{Relocate, RelocateRenderElement, RescaleRenderElement},
        },
        gles::{GlesRenderer, GlesTarget, GlesTexture},
        utils::draw_render_elements,
    },
    desktop::utils::bbox_from_surface_tree,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Physical, Rectangle, Scale, Size, Transform},
};

/// Composite a client tree and the cached Slint layer into the supplied output.
/// Returns whether client content contributed to the frame.
pub fn draw(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: Size<i32, Physical>,
    surface: Option<&WlSurface>,
    bar: &GlesTexture,
    lift: &Lift,
) -> Result<bool> {
    let damage = Rectangle::from_size(size);
    let mut elements = Vec::new();
    if let Some(surface) = surface {
        let bounds = bbox_from_surface_tree(surface, (0, 0));
        if !bounds.is_empty() {
            let zoom = lift.scale();
            let scale = Scale {
                x: zoom * size.w as f64 / bounds.size.w as f64,
                y: zoom * size.h as f64 / bounds.size.h as f64,
            };
            let loc = (
                (1. - zoom) * size.w as f64 / 2.,
                (1. - zoom) * size.h as f64 / 2.,
            );
            let tree: Vec<WaylandSurfaceRenderElement<_>> = render_elements_from_surface_tree(
                renderer,
                surface,
                (-bounds.loc.x, -bounds.loc.y),
                1.,
                1.,
                Kind::Unspecified,
            );
            elements.extend(tree.into_iter().map(|elem| {
                let scaled = RescaleRenderElement::from_element(elem, (0, 0).into(), scale);
                RelocateRenderElement::from_element(
                    scaled,
                    (loc.0.round() as i32, loc.1.round() as i32),
                    Relocate::Relative,
                )
            }));
        }
    }
    let mut frame = renderer.render(target, size, Transform::Flipped180)?;
    frame.clear(
        Color32F::new(13. / 255., 23. / 255., 31. / 255., 1.),
        &[damage],
    )?;
    draw_render_elements(&mut frame, 1., &elements, &[damage])?;
    let bar_size: Size<i32, Physical> = (bar.size().w, bar.size().h).into();
    frame.render_texture_at(
        bar,
        ((size.w - bar_size.w) / 2, size.h - bar_size.h - 2).into(),
        1,
        1.,
        Transform::Flipped180,
        &[Rectangle::from_size(bar_size)],
        &[],
        1.,
    )?;
    let _sync = frame.finish()?;
    Ok(!elements.is_empty())
}
