use crate::{
    panel::{Panel, Rect},
    shell_ui::ShellUi,
};
use anyhow::Result;
use smithay::{
    backend::renderer::{
        Color32F, Frame, Offscreen, Renderer, Texture,
        element::{
            Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
        },
        gles::{
            GlesRenderer, GlesTarget, GlesTexProgram, GlesTexture, Uniform, UniformName,
            UniformType, ffi,
        },
        utils::draw_render_elements,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Rectangle, Transform},
};

// The drawer translates a cached Slint texture over a stationary home screen.
// Keep the visible height for each recent KMS submission so buffer age tells
// us which portion of the acquired scanout buffer already has the right pixels.
#[derive(Clone, Copy, PartialEq)]
struct DrawerFrame {
    signature: (Panel, u64, Transform),
    shown: i32,
}
pub struct Scene {
    pub transform: Transform,
    pub age: usize,
    pub dialogs: crate::server::Dialogs,
    pub damage: Vec<Rect>,
    tracker: Option<smithay::backend::renderer::damage::OutputDamageTracker>,
    previous: Option<(Panel, u64, Transform)>,
    pub output: Option<smithay::output::Output>,
    drawer_history: std::collections::VecDeque<DrawerFrame>,
    program: GlesTexProgram,
    opening_program: GlesTexProgram,
    samples: GlesTexture,
}

impl Scene {
    pub fn new(renderer: &mut GlesRenderer) -> Result<Self> {
        let program = renderer.compile_custom_texture_shader(
            include_str!("handle.frag"),
            &[
                UniformName::new("dimensions", UniformType::_2f),
                UniformName::new("adaptive", UniformType::_1f),
            ],
        )?;
        let opening_program = renderer.compile_custom_texture_shader(
            include_str!("opening.frag"),
            &[
                UniformName::new("dimensions", UniformType::_2f),
                UniformName::new("corner", UniformType::_1f),
                UniformName::new("badge", UniformType::_1f),
            ],
        )?;
        let samples =
            renderer.create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, (1, 1).into())?;
        Ok(Self {
            output: None,
            program,
            opening_program,
            age: 0,
            dialogs: Default::default(),
            damage: vec![],
            drawer_history: Default::default(),
            tracker: None,
            previous: None,
            samples,
            transform: Transform::Flipped180,
        })
    }
    pub fn invalidate(&mut self) {
        self.previous = None;
        self.drawer_history.clear();
    }
    /// Draw mapped cards and shell chrome. Return the visible trees for frame callbacks.
    pub fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        surfaces: &[WlSurface],
        ui: &ShellUi,
        input: &crate::Input,
        panel: &Panel,
    ) -> Result<(Vec<usize>, smithay::backend::renderer::sync::SyncPoint)> {
        let size = panel.output_size;
        let width = panel.handle.size.w.max(1);
        let row = crate::panel::rect(
            panel.handle.loc.x,
            panel.handle.loc.y + panel.handle.size.h / 2,
            width,
            1,
        );
        let sample = self.transform.invert().transform_rect_in(row, &size);
        let sample_size = (sample.size.w, sample.size.h).into();
        if self.samples.size() != sample_size {
            self.samples = renderer
                .create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, sample_size)?;
        }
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
            let bounds = crate::server::window_geometry(surface);
            if !bounds.is_empty() {
                visible.push(index);
                let fit = crate::server::WindowFit::new(
                    panel,
                    crate::server::edge_to_edge(surface),
                    bounds.size,
                );
                let scale = zoom * fit.scale;
                let loc = (
                    panel.app.loc.x as f64
                        + (center - zoom / 2.) * panel.app.size.w as f64
                        + zoom * fit.offset.0,
                    panel.app.loc.y as f64
                        + ((1. - zoom) / 2. + lift.card_offset(index)) * panel.app.size.h as f64
                        + zoom * fit.offset.1,
                );
                let mut tree: Vec<WaylandSurfaceRenderElement<_>> = Vec::new();
                for (window, origin) in crate::server::window_stack(surface, &self.dialogs) {
                    for (popup, pos) in smithay::desktop::PopupManager::popups_for_surface(&window)
                    {
                        let offset = origin + crate::server::window_geometry(&window).loc + pos
                            - popup.geometry().loc;
                        tree.extend(render_elements_from_surface_tree::<
                            _,
                            WaylandSurfaceRenderElement<_>,
                        >(
                            renderer,
                            popup.wl_surface(),
                            (offset.x, offset.y),
                            1.,
                            1.,
                            Kind::Unspecified,
                        ));
                    }
                    tree.extend(render_elements_from_surface_tree::<
                        _,
                        WaylandSurfaceRenderElement<_>,
                    >(
                        renderer,
                        &window,
                        (origin.x, origin.y),
                        1.,
                        1.,
                        Kind::Unspecified,
                    ));
                }
                elements.extend(tree.into_iter().filter_map(|elem| {
                    let elem = CropRenderElement::from_element(
                        elem,
                        1.,
                        Rectangle::from_size(bounds.size.to_physical(1)),
                    )?;
                    let scaled = RescaleRenderElement::from_element(elem, (0, 0).into(), scale);
                    Some(RelocateRenderElement::from_element(
                        scaled,
                        (loc.0.round() as i32, loc.1.round() as i32),
                        Relocate::Relative,
                    ))
                }));
            }
        }
        use smithay::wayland::shell::wlr_layer::Layer;
        let (below, above) = self
            .output
            .as_ref()
            .map(|o| {
                (
                    crate::layers::render(renderer, o, &[Layer::Bottom, Layer::Background]),
                    crate::layers::render(renderer, o, &[Layer::Overlay, Layer::Top]),
                )
            })
            .unwrap_or_default();
        // A moving shell sheet, visible layer surface or changed atlas invalidates
        // the composed chrome. For an unobscured stationary app, reuse the KMS
        // buffer's preserved contents and Smithay's per-surface damage history.
        let stationary = !input.settings_active()
            && input.opening.is_none()
            && lift.active_index().is_some()
            && lift.progress == 0.
            && shade == 0.
            && input.drawer.position == 0.
            && below.is_empty()
            && above.is_empty();
        let signature = (*panel, ui.revision, self.transform);
        let px = |dp: f64| (dp * a.scale).round() as i32;
        let workspace = lift.workspace_opacity();
        let home = (lift.progress - 1.).clamp(0., 1.);
        let shelf = f64::from(a.shelf()) * workspace;
        let shown = (shelf + (f64::from(a.ph) - shelf) * input.drawer.position).round() as i32;
        let preserve = stationary && self.previous == Some(signature);
        self.previous = stationary.then_some(signature);
        if !preserve || self.tracker.is_none() {
            self.tracker = Some(
                smithay::backend::renderer::damage::OutputDamageTracker::new(
                    self.transform.invert().transform_size(size),
                    1.,
                    self.transform.invert(),
                ),
            );
        }
        let (changed, _) = self
            .tracker
            .as_mut()
            .unwrap()
            .damage_output(if preserve { self.age } else { 0 }, &elements)?;
        self.damage = if preserve {
            changed.cloned().unwrap_or_default()
        } else {
            vec![damage]
        };
        let drawer_only = input.opening.is_none()
            && lift.is_empty()
            && home == 1.
            && below.is_empty()
            && above.is_empty()
            && shade == 0.;
        let sheet =
            crate::panel::rect(panel.app.loc.x, panel.app.loc.y + a.ph - shown, a.pw, shown);
        if drawer_only {
            if let Some(old) = self
                .age
                .checked_sub(1)
                .and_then(|i| self.drawer_history.get(i))
                && let Some(last) = self.drawer_history.front()
                && last.signature == signature
                && old.signature == signature
            {
                self.damage.clear();
                if old.shown != shown || last.shown != shown {
                    let h = old.shown.max(last.shown).max(shown);
                    self.damage.push(crate::panel::rect(
                        panel.app.loc.x,
                        panel.app.loc.y + a.ph - h,
                        a.pw,
                        h,
                    ));
                }
            }
            self.drawer_history.truncate(3);
            self.drawer_history
                .push_front(DrawerFrame { signature, shown });
        } else {
            self.drawer_history.clear();
        }
        if !panel.handle.is_empty()
            && self.damage.iter().any(|r| r.overlaps(panel.handle))
            && !self.damage.iter().any(|r| r.contains_rect(panel.handle))
        {
            self.damage = Rectangle::subtract_rects_many_in_place(
                std::mem::take(&mut self.damage),
                [panel.handle],
            );
            self.damage.push(panel.handle);
        }
        let card_damage: Vec<_> = self
            .damage
            .iter()
            .filter_map(|r| r.intersection(panel.app))
            .collect();
        let mut frame = renderer.render(
            target,
            self.transform.invert().transform_size(size),
            self.transform,
        )?;
        frame.clear(
            Color32F::new(13. / 255., 23. / 255., 31. / 255., 1.),
            &if drawer_only {
                Rectangle::subtract_rects_many_in_place(self.damage.clone(), [panel.app])
            } else {
                self.damage.clone()
            },
        )?;
        // Slint clips the drawer to rounded corners. Retain the wallpaper in
        // both corner bands, even when the drawer reaches its upper detent.
        let mut background_damage = self.damage.clone();
        let corner = px(16.) + 2;
        if drawer_only && a.ph > 2 * corner {
            let opaque =
                crate::panel::rect(sheet.loc.x, sheet.loc.y + corner, a.pw, a.ph - 2 * corner);
            background_damage =
                Rectangle::subtract_rects_many_in_place(background_damage, [opaque]);
        }
        if workspace > 0. {
            blit(
                &mut frame,
                ui,
                crate::panel::rect(a.pw.max(px(240.)) + 1, 1, px(286.) - 2, px(292.) - 2),
                panel.app,
                workspace as f32,
                &background_damage,
                &[Rectangle::from_size(panel.app.size)],
            )?;
        }
        if lift.is_empty() && home < 1. {
            let (src, dst) = a.empty_overview_label(*panel);
            blit(
                &mut frame,
                ui,
                src,
                dst,
                (1. - home) as f32,
                &background_damage,
                &[],
            )?;
        }
        if home > 0. {
            for (src_y, height, dst_y) in [(96., 112., px(18.)), (208., 84., a.pins_top())] {
                let src = crate::panel::rect(0, px(src_y), a.pw, px(src_y + height) - px(src_y));
                let dst =
                    crate::panel::rect(panel.app.loc.x, panel.app.loc.y + dst_y, a.pw, src.size.h);
                blit(
                    &mut frame,
                    ui,
                    src,
                    dst,
                    home as f32,
                    &background_damage,
                    &[],
                )?;
            }
        }
        draw_render_elements(&mut frame, panel.pixels_per_logical, &below, &[damage])?;
        draw_render_elements(&mut frame, 1., &elements, &card_damage)?;
        if let Some(index) = input.settings_index
            && a.settings_open
            && shade < 1.
            && input.drawer.position < 1.
        {
            let zoom = lift.scale();
            let source = crate::panel::rect(a.settings_x, a.settings_y, a.pw, a.ph);
            let card = crate::panel::rect(
                panel.app.loc.x
                    + ((lift.center_x(index) - zoom / 2.) * f64::from(a.pw)).round() as i32,
                panel.app.loc.y
                    + (((1. - zoom) / 2. + lift.card_offset(index)) * f64::from(a.ph)).round()
                        as i32,
                (zoom * f64::from(a.pw)).round() as i32,
                (zoom * f64::from(a.ph)).round() as i32,
            );
            blit(&mut frame, ui, source, card, 1., &card_damage, &[])?;
        }
        if input.cards.selected.is_some() {
            frame.draw_solid(
                panel.app,
                &[Rectangle::from_size(panel.app.size)],
                Color32F::new(0., 0., 0., 0.38),
            )?;
        }
        for &(src, dst) in input.cards.sprites.iter().flatten() {
            let alpha = (1. - (lift.progress - 1.).abs() * 3.).clamp(0., 1.) as f32;
            blit(&mut frame, ui, src, dst, alpha, &card_damage, &[])?;
        }
        // The suggestion row is the top of the same sheet as the catalog.
        // Moving this cached texture keeps the live cards underneath it.
        if shown > 0 {
            let src = crate::panel::rect(0, a.top, a.pw, shown);
            let opaque = crate::panel::rect(0, corner, a.pw, (a.ph - 2 * corner).max(0));
            blit(&mut frame, ui, src, sheet, 1., &self.damage, &[opaque])?;
        }
        draw_render_elements(&mut frame, panel.pixels_per_logical, &above, &[damage])?;
        if let Some(opening) = &input.opening {
            let elapsed = opening.start.elapsed().as_secs_f64();
            let remaining =
                cheetah_look::sheet_remaining(elapsed / cheetah_look::LAUNCH_EXPAND.as_secs_f64());
            let fade = opening.reveal.map_or(0., |t| {
                (t.elapsed().as_secs_f64() / cheetah_look::LAUNCH_FADE.as_secs_f64()).min(1.)
            });
            let alpha = (1. - fade * fade * (3. - 2. * fade)) as f32;
            let side = opening.size_dp * a.scale;
            let axis = |length: i32, origin: f64| {
                let full = f64::from(length);
                let size = (full + (side - full) * remaining).round() as i32;
                let start = (full * origin - side / 2.).clamp(0., (full - side).max(0.));
                ((start * remaining).round() as i32, size)
            };
            let (x, w) = axis(a.pw, opening.origin[0]);
            let (y, h) = axis(a.ph, opening.origin[1]);
            let card = crate::panel::rect(panel.app.loc.x + x, panel.app.loc.y + y, w, h);
            let pulse = 1.5 * (elapsed * 5.).sin();
            let badge = (side * 0.5 * remaining + (38. + pulse) * a.scale * (1. - remaining))
                * (1. + 0.16 * fade);
            frame.render_texture_from_to(
                &self.samples,
                Rectangle::from_size(self.samples.size()).to_f64(),
                card,
                &[Rectangle::from_size(card.size)],
                &[],
                Transform::Normal,
                alpha,
                Some(&self.opening_program),
                &[
                    Uniform::new("dimensions", (w as f32, h as f32)),
                    Uniform::new("corner", (a.scale * 24. * remaining.sqrt()) as f32),
                    Uniform::new("badge", badge as f32),
                ],
            )?;
            let icon = (badge * 1.48).round() as i32;
            let dst = crate::panel::rect(
                card.loc.x + (w - icon) / 2,
                card.loc.y + (h - icon) / 2,
                icon,
                icon,
            );
            let src = crate::panel::rect(px(196.), px(1.), px(42.), px(42.));
            blit(&mut frame, ui, src, dst, alpha, &self.damage, &[])?;
        }
        if self.damage.iter().any(|r| r.overlaps(panel.status)) {
            frame.draw_solid(
                panel.status,
                &[Rectangle::from_size(panel.status.size)],
                Color32F::new(0.06, 0.10, 0.13, 1.),
            )?;
        }
        let shown = (shade * panel.app.size.h as f64).round() as i32;
        if shown > 0 {
            let sample = crate::panel::rect(a.shade_x, a.shade_y, a.pw, shown);
            let mut dst = panel.app;
            dst.size.h = shown;
            blit(
                &mut frame,
                ui,
                sample,
                dst,
                1.,
                &self.damage,
                &[Rectangle::from_size(dst.size)],
            )?;
        }
        if self
            .damage
            .iter()
            .any(|r| r.overlaps(panel.status) || r.overlaps(panel.camera))
        {
            let mut strip = |x: i32, y: i32, w: i32, h: i32, dst: Rect| -> Result<()> {
                let px = |v: i32| (v as f64 * a.scale).round() as i32;
                blit(
                    &mut frame,
                    ui,
                    crate::panel::rect(px(x), px(y), px(x + w) - px(x), px(y + h) - px(y)),
                    dst,
                    1.,
                    &self.damage,
                    &[],
                )
            };
            if panel.side_status {
                strip(0, 0, 40, 40, panel.clock)?;
                strip(90, 0, 40, 64, panel.indicators)?;
            } else {
                strip(0, 0, 78, 32, panel.clock)?;
                strip(90, 0, 102, 32, panel.indicators)?;
            }
            // The nested output has no physical hole, so show the panel occlusion.
            strip(0, 64, 32, 32, panel.camera)?;
        }
        if !panel.handle.is_empty() && self.damage.iter().any(|r| r.overlaps(panel.handle)) {
            let adaptive = surfaces
                .iter()
                .enumerate()
                .any(|(i, s)| visible.contains(&i) && crate::server::edge_to_edge(s))
                && shown < panel.app.size.h
                && shelf == 0.
                && input.drawer.position == 0.;
            let handle = panel.handle;
            if adaptive {
                frame.with_context(|gl| unsafe {
                    let mut read_buffer = 0;
                    let mut framebuffer = 0;
                    gl.GetIntegerv(ffi::READ_BUFFER, &mut read_buffer);
                    gl.GetIntegerv(ffi::READ_FRAMEBUFFER_BINDING, &mut framebuffer);
                    gl.ReadBuffer(if framebuffer == 0 {
                        ffi::BACK
                    } else {
                        ffi::COLOR_ATTACHMENT0
                    });
                    let mut previous = 0;
                    gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut previous);
                    gl.BindTexture(ffi::TEXTURE_2D, self.samples.tex_id());
                    gl.CopyTexSubImage2D(
                        ffi::TEXTURE_2D,
                        0,
                        0,
                        0,
                        sample.loc.x,
                        sample.loc.y,
                        sample.size.w,
                        sample.size.h,
                    );
                    gl.BindTexture(ffi::TEXTURE_2D, previous as u32);
                    gl.ReadBuffer(read_buffer as u32);
                })?;
            }
            frame.render_texture_from_to(
                &self.samples,
                Rectangle::from_size(self.samples.size()).to_f64(),
                handle,
                &[Rectangle::from_size(handle.size)],
                &[],
                Transform::Normal,
                1.,
                Some(&self.program),
                &[
                    Uniform::new("dimensions", (width as f32, handle.size.h as f32)),
                    Uniform::new(
                        "adaptive",
                        if !adaptive {
                            0.
                        } else if sample.size.w == 1 {
                            2.
                        } else {
                            1.
                        },
                    ),
                ],
            )?;
        }
        let sync = frame.finish()?;
        Ok((visible, sync))
    }
}

fn blit(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    ui: &ShellUi,
    src: Rect,
    dst: Rect,
    alpha: f32,
    damage: &[Rect],
    opaque: &[Rect],
) -> Result<()> {
    if dst.is_empty() || src.is_empty() {
        return Ok(());
    }
    let local: Vec<_> = damage
        .iter()
        .filter_map(|r| {
            let mut clip = r.intersection(dst)?;
            clip.loc -= dst.loc;
            Some(clip)
        })
        .collect();
    if local.is_empty() {
        return Ok(());
    }
    let src = Rectangle::new(
        (
            src.loc.x as f64,
            (ui.atlas.height - src.loc.y - src.size.h) as f64,
        )
            .into(),
        (src.size.w as f64, src.size.h as f64).into(),
    );
    Frame::render_texture_from_to(
        frame,
        &ui.texture,
        src,
        dst,
        &local,
        opaque,
        Transform::Flipped180,
        alpha,
    )?;
    Ok(())
}
