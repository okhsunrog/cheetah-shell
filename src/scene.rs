use crate::{
    panel::{Panel, Rect},
    shell_ui::ShellUi,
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
    ui: &ShellUi,
    input: &crate::Input,
    panel: &Panel,
) -> Result<Vec<usize>> {
    let lift = &input.lift;
    let shade = input.shade.position;
    let a = ui.atlas;
    let damage = Rectangle::from_size(size);
    let mut elements = Vec::new();
    let mut visible = Vec::new();
    for (index, surface) in surfaces.iter().enumerate() {
        let zoom = lift.scale();
        let center = lift.center_x(index);
        if shade >= 1.
            || input.drawer.position >= 1.
            || zoom < 0.001
            || center + zoom / 2. <= 0.
            || center - zoom / 2. >= 1.
        {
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
                panel.app.loc.y as f64
                    + ((1. - zoom) / 2. + lift.card_offset(index)) * panel.app.size.h as f64,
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
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let workspace = if surfaces.is_empty() {
        1.
    } else {
        ((lift.progress - 0.55) / 0.45).clamp(0., 1.)
    };
    let home = if surfaces.is_empty() {
        1.
    } else {
        (lift.progress - 1.).clamp(0., 1.)
    };
    if workspace > 0. {
        blit(
            &mut frame,
            &ui.texture,
            a.height,
            crate::panel::rect(a.pw.max(px(240.)) + 1, 1, px(286.) - 2, px(292.) - 2),
            panel.app,
            workspace as f32,
        )?;
    }
    if home > 0. {
        for (src_y, height, dst_y) in [(96., 112., px(18.)), (208., 84., a.pins_top())] {
            let src = crate::panel::rect(0, px(src_y), a.pw, px(src_y + height) - px(src_y));
            let dst =
                crate::panel::rect(panel.app.loc.x, panel.app.loc.y + dst_y, a.pw, src.size.h);
            blit(&mut frame, &ui.texture, a.height, src, dst, home as f32)?;
        }
    }
    draw_render_elements(&mut frame, 1., &elements, &[panel.app])?;
    // The suggestion row is the top of the same sheet as the catalog.
    // Moving this cached texture keeps the live cards underneath it.
    let shelf = f64::from(a.shelf()) * workspace;
    let shown = (shelf + (f64::from(a.ph) - shelf) * input.drawer.position).round() as i32;
    if shown > 0 {
        let src = crate::panel::rect(0, a.top, a.pw, shown);
        let dst = crate::panel::rect(panel.app.loc.x, panel.app.loc.y + a.ph - shown, a.pw, shown);
        blit(&mut frame, &ui.texture, a.height, src, dst, 1.)?;
    }
    frame.draw_solid(
        panel.status,
        &[Rectangle::from_size(panel.status.size)],
        Color32F::new(0.06, 0.10, 0.13, 1.),
    )?;
    let shown = (shade * panel.app.size.h as f64).round() as i32;
    if shown > 0 {
        let sample = crate::panel::rect(a.shade_x, a.shade_y, a.pw, shown);
        let mut dst = panel.app;
        dst.size.h = shown;
        blit(&mut frame, &ui.texture, a.height, sample, dst, 1.)?;
    }
    let mut strip = |x: i32, y: i32, w: i32, h: i32, dst: Rect| -> Result<()> {
        let px = |v: i32| (v as f64 * a.scale).round() as i32;
        blit(
            &mut frame,
            &ui.texture,
            a.height,
            crate::panel::rect(px(x), px(y), px(x + w) - px(x), px(y + h) - px(y)),
            dst,
            1.,
        )
    };
    strip(0, 0, 78, 32, panel.clock)?;
    strip(90, 0, 102, 32, panel.indicators)?;
    strip(0, 32, 180, 32, panel.handle)?;
    // The nested output has no physical hole, so show the panel occlusion.
    strip(0, 64, 32, 32, panel.camera)?;
    let _sync = frame.finish()?;
    Ok(visible)
}

fn blit(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    texture: &GlesTexture,
    height: i32,
    src: Rect,
    dst: Rect,
    alpha: f32,
) -> Result<()> {
    if dst.is_empty() || src.is_empty() {
        return Ok(());
    }
    let src = Rectangle::new(
        (src.loc.x as f64, (height - src.loc.y - src.size.h) as f64).into(),
        (src.size.w as f64, src.size.h as f64).into(),
    );
    Frame::render_texture_from_to(
        frame,
        texture,
        src,
        dst,
        &[Rectangle::from_size(dst.size)],
        &[],
        Transform::Flipped180,
        alpha,
    )?;
    Ok(())
}
