use crate::{
    gesture::Lift,
    panel::{Panel, Rect},
};
use anyhow::Result;
use smithay::{
    backend::renderer::{
        Color32F, Frame, Renderer,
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

/// Draw mapped cards and shell chrome. Return the visible trees for frame callbacks.
pub fn draw(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: Size<i32, Physical>,
    surfaces: &[WlSurface],
    bar: &GlesTexture,
    lift: &Lift,
    panel: &Panel,
) -> Result<Vec<usize>> {
    let damage = Rectangle::from_size(size);
    let mut elements = Vec::new();
    let mut visible = Vec::new();
    for (index, surface) in surfaces.iter().enumerate() {
        let zoom = lift.scale();
        let center = lift.center_x(index);
        if zoom < 0.001 || center + zoom / 2. <= 0. || center - zoom / 2. >= 1. {
            continue;
        }
        let bounds = bbox_from_surface_tree(surface, (0, 0));
        if !bounds.is_empty() {
            visible.push(index);
            let scale = Scale {
                x: zoom * panel.app.size.w as f64 / bounds.size.w as f64,
                y: zoom * panel.app.size.h as f64 / bounds.size.h as f64,
            };
            let loc = (
                panel.app.loc.x as f64 + (center - zoom / 2.) * panel.app.size.w as f64,
                panel.app.loc.y as f64 + (1. - zoom) * panel.app.size.h as f64 / 2.,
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
    draw_render_elements(&mut frame, 1., &elements, &[panel.app])?;
    frame.draw_solid(
        panel.status,
        &[Rectangle::from_size(panel.status.size)],
        Color32F::new(0.06, 0.10, 0.13, 1.),
    )?;
    let mut strip = |x: i32, y: i32, w: i32, h: i32, dst: Rect| -> Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        let scale = crate::panel::DEVICE_SCALE;
        let src = Rectangle::new(
            (
                x as f64 * scale,
                crate::shell_ui::HEIGHT as f64 - (y + h) as f64 * scale,
            )
                .into(),
            (w as f64 * scale, h as f64 * scale).into(),
        );
        Frame::render_texture_from_to(
            &mut frame,
            bar,
            src,
            dst,
            &[Rectangle::from_size(dst.size)],
            &[],
            Transform::Flipped180,
            1.,
        )?;
        Ok(())
    };
    strip(0, 0, 78, 32, panel.clock)?;
    strip(90, 0, 102, 32, panel.indicators)?;
    strip(0, 32, 180, 32, panel.handle)?;
    // The nested output has no physical hole, so show the panel occlusion.
    strip(0, 64, 32, 32, panel.camera)?;
    let _sync = frame.finish()?;
    Ok(visible)
}
