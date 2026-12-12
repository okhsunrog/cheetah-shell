use crate::{
    panel::{Panel, Rect},
    shell_ui::ShellUi,
};
use anyhow::Result;
use smithay::{
    backend::renderer::{
        Bind, Color32F, Frame, Offscreen, Renderer, Texture,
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
    blur_program: GlesTexProgram,
    card_program: GlesTexProgram,
    backdrop: Option<((i32, i32), GlesTexture)>,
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
        let blur_program = renderer.compile_custom_texture_shader(
            include_str!("blur.frag"),
            &["origin", "extent", "sigma"].map(|name| UniformName::new(name, UniformType::_2f)),
        )?;
        let card_program = renderer.compile_custom_texture_shader(
            include_str!("card.frag"),
            &[
                UniformName::new("screen", UniformType::_2f),
                UniformName::new("center", UniformType::_2f),
                UniformName::new("half_size", UniformType::_2f),
                UniformName::new("radius", UniformType::_1f),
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
            blur_program,
            card_program,
            backdrop: None,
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
    // Blur only the static wallpaper. Cache by orientation and physical size,
    // independent of atlas refreshes (clock, task headers, settings, ...).
    fn prepare_backdrop(
        &mut self,
        renderer: &mut GlesRenderer,
        ui: &ShellUi,
        src: Rect,
    ) -> Result<()> {
        let a = ui.atlas;
        let key = (a.pw, a.ph);
        if self.backdrop.as_ref().is_some_and(|(k, _)| *k == key) {
            return Ok(());
        }
        let size = ((a.pw / 12).max(32), (a.ph / 12).max(32));
        let mut texture: GlesTexture =
            renderer.create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, size.into())?;
        let mut target = renderer.bind(&mut texture)?;
        let mut frame = renderer.render(&mut target, size.into(), Transform::Normal)?;
        let y = a.height - src.loc.y - src.size.h;
        let dest = Rectangle::from_size(size.into());
        let norm = |x: i32, y: i32| (x as f32 / a.width as f32, y as f32 / a.height as f32);
        let extent = norm(src.size.w, src.size.h);
        let sigma = (a.pw.min(a.ph) as f32) * 0.075;
        frame.render_texture_from_to(
            &ui.texture,
            Rectangle::new((src.loc.x, y).into(), (src.size.w, src.size.h).into()).to_f64(),
            dest,
            &[dest],
            &[],
            Transform::Flipped180,
            1.,
            Some(&self.blur_program),
            &[
                Uniform::new("origin", norm(src.loc.x, y)),
                Uniform::new("extent", extent),
                Uniform::new(
                    "sigma",
                    (
                        sigma * extent.0 / a.pw as f32,
                        sigma * extent.1 / a.ph as f32,
                    ),
                ),
            ],
        )?;
        let _ = frame.finish()?;
        drop(target);
        self.backdrop = Some((key, texture));
        Ok(())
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
        if input.covered {
            // Never sample client buffers, layer surfaces or Overview while covered.
            self.invalidate();
            let a = ui.atlas;
            self.damage = vec![Rectangle::from_size(size)];
            let mut frame = renderer.render(
                target,
                self.transform.invert().transform_size(size),
                self.transform,
            )?;
            frame.clear(Color32F::new(0.063, 0.137, 0.173, 1.), &self.damage)?;
            let mut dst = panel.app;
            dst.loc.y -= (input.pull * a.scale * 0.52).round() as i32;
            blit(
                &mut frame,
                ui,
                crate::panel::rect(a.shade_x, a.shade_y, a.pw, a.ph),
                dst,
                1.,
                &self.damage,
                &[],
            )?;
            overlays(&mut frame, ui, input, panel, &self.damage)?;
            return Ok((vec![], frame.finish()?));
        }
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
        let shade = if input.preview() {
            0.
        } else {
            input.shade.position
        };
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
                let card = crate::recents::bounds(lift, panel, index, Some(surface));
                let loc = (
                    f64::from(card.loc.x) + zoom * fit.offset.0,
                    f64::from(card.loc.y) + zoom * fit.offset.1,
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
        let stationary = !input.sliding()
            && !input.overlays()
            && !input.settings_active()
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
        let drawer_only = !input.sliding()
            && !input.overlays()
            && input.opening.is_none()
            && lift.is_empty()
            && home == 1.
            && below.is_empty()
            && above.is_empty()
            && shade == 0.;
        let raised = a.raised(lift, input.drawer.position);
        let sheet = crate::panel::rect(
            panel.app.loc.x,
            panel.app.loc.y + a.ph - shown - raised,
            a.pw,
            shown,
        );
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
        let wallpaper = crate::panel::rect(a.pw.max(px(240.)) + 1, 1, px(286.) - 2, px(292.) - 2);
        let blur = (lift.progress * 6.).min(1.) * (1. - home * home * (3. - 2. * home));
        if blur > 0. {
            self.prepare_backdrop(renderer, ui, wallpaper)?;
        }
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
        if home > 0. && blur < 1. {
            blit(
                &mut frame,
                ui,
                wallpaper,
                panel.app,
                workspace as f32,
                &background_damage,
                &[Rectangle::from_size(panel.app.size)],
            )?;
        }
        if blur > 0.
            && let Some((_, tex)) = &self.backdrop
        {
            let area = Rectangle::from_size(panel.app.size);
            frame.render_texture_from_to(
                tex,
                Rectangle::from_size(tex.size()).to_f64(),
                panel.app,
                &[area],
                &[],
                Transform::Normal,
                blur as f32,
                None,
                &[],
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
            // App buttons occupy 80 dp. Keep the remaining 4 dp above the
            // drawer as a gutter so filtered sampling never picks up its edge.
            for (src_y, height, dst_y) in [(96., 112., px(18.)), (208., 80., a.pins_top())] {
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
            let card = crate::recents::bounds(lift, panel, index, None);
            let edge = |n: i32| (n as f64 * card.size.h as f64 / a.ph as f64).round() as i32;
            let header = px(66.).min(a.ph);
            let bottom = (a.ph - px(28.)).max(header);
            let offset = ui.list_offset().clamp(0, a.overscan());
            for (start, end, offset) in [
                (0, header, 0),
                (header, bottom, offset),
                (bottom, a.ph, a.overscan()),
            ] {
                let src = crate::panel::rect(
                    a.settings_x,
                    a.settings_y + start + offset,
                    a.pw,
                    end - start,
                );
                let dst = crate::panel::rect(
                    card.loc.x,
                    card.loc.y + edge(start),
                    card.size.w,
                    edge(end) - edge(start),
                );
                blit(&mut frame, ui, src, dst, 1., &card_damage, &[])?;
            }
            if let Some(y) = input.light.settings_y {
                let y = px(y);
                light_rail(
                    &mut frame,
                    ui,
                    card,
                    y,
                    input.light.value,
                    (header, bottom),
                    &card_damage,
                )?;
            }
        }
        // Mask just the perimeter of each live tree. Sampling the stationary
        // backdrop here avoids an intermediate framebuffer per client.
        if blur > 0.
            && shade < 1.
            && input.drawer.position < 1.
            && let Some((_, tex)) = &self.backdrop
        {
            for index in visible.iter().copied().chain(input.settings_index) {
                let card = crate::recents::bounds(lift, panel, index, surfaces.get(index));
                let (w, h) = (card.size.w, card.size.h);
                let (x, y) = (card.loc.x - panel.app.loc.x, card.loc.y - panel.app.loc.y);
                let radius = px(22. * blur.sqrt()).min(w.min(h) / 3);
                if radius < 2 {
                    continue;
                }
                let pad = radius.min((a.pw as f64 * 0.022) as i32);
                let Some(band) = crate::panel::rect(x - pad, y - pad, w + 2 * pad, h + 2 * pad)
                    .intersection(Rectangle::from_size(panel.app.size))
                else {
                    continue;
                };
                let inside =
                    crate::panel::rect(x + radius, y + radius, w - 2 * radius, h - 2 * radius);
                let strips = Rectangle::subtract_rects_many_in_place(vec![band], [inside]);
                let screen = (a.pw as f32, a.ph as f32);
                let half = (w as f32 * 0.5, h as f32 * 0.5);
                frame.render_texture_from_to(
                    tex,
                    Rectangle::from_size(tex.size()).to_f64(),
                    panel.app,
                    &strips,
                    &[],
                    Transform::Normal,
                    blur as f32,
                    Some(&self.card_program),
                    &[
                        Uniform::new("screen", screen),
                        Uniform::new(
                            "center",
                            (
                                (x as f32 + half.0) / screen.0,
                                (y as f32 + half.1) / screen.1,
                            ),
                        ),
                        Uniform::new("half_size", half),
                        Uniform::new("radius", radius as f32),
                    ],
                )?;
            }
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
            if raised > 0 {
                let src = crate::panel::rect(0, px(294.), a.pw, raised);
                let dst = crate::panel::rect(sheet.loc.x, sheet.loc.y + shown, a.pw, raised);
                blit(&mut frame, ui, src, dst, 1., &self.damage, &[])?;
            }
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
        if shown > 0 || input.preview() {
            let y = px(crate::input::Light::shade_y(input.height_dp));
            light_rail(
                &mut frame,
                ui,
                panel.app,
                y,
                input.light.value,
                (0, if input.preview() { a.ph } else { shown }),
                &self.damage,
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
        overlays(&mut frame, ui, input, panel, &self.damage)?;
        let sync = frame.finish()?;
        Ok((visible, sync))
    }
}

// Slint draws the two ends of the control and the divider once. Moving
// these three clips requires neither a context switch nor a CPU readback.
fn light_rail(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    ui: &ShellUi,
    card: Rect,
    y: i32,
    value: f64,
    clip: (i32, i32),
    damage: &[Rect],
) -> Result<()> {
    let a = ui.atlas;
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let (top, bottom) = (y.max(clip.0), (y + px(60.)).min(clip.1));
    if bottom <= top {
        return Ok(());
    }
    let x = |n: i32| card.loc.x + (n as f64 * card.size.w as f64 / a.pw as f64).round() as i32;
    let v = |n: i32| card.loc.y + (n as f64 * card.size.h as f64 / a.ph as f64).round() as i32;
    let mid = px(32.) + ((a.pw - 2 * px(32.)) as f64 * value).round() as i32;
    let half = px(7.);
    for (l, r, sx, sy) in [
        (px(14.), mid - half, 0, 344.),
        (mid + half, a.pw - px(14.), mid + half - px(14.), 406.),
        (mid - half, mid + half, a.pw - px(22.), 344.),
    ] {
        let src = crate::panel::rect(sx, px(sy) + top - y, r - l, bottom - top);
        let dst = crate::panel::rect(x(l), v(top), x(r) - x(l), v(bottom) - v(top));
        blit(frame, ui, src, dst, 1., damage, &[])?;
    }
    Ok(())
}
fn overlays(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    ui: &ShellUi,
    input: &crate::Input,
    panel: &Panel,
    damage: &[Rect],
) -> Result<()> {
    let a = ui.atlas;
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let base = a.pw.max(px(240.));
    let rect = crate::panel::rect;
    if input.banner != 0 && !input.covered {
        let w = px(input.banner_width());
        let src = rect(base + px(70.), px(298.), w, px(98.));
        let dst = rect(
            panel.app.loc.x + (panel.app.size.w - w) / 2,
            panel.app.loc.y + px(8.),
            w,
            src.size.h,
        );
        blit(frame, ui, src, dst, 1., damage, &[])?;
    }
    if input.volume_until.is_some() {
        let src = rect(base + px(2.), px(298.), px(58.), px(166.));
        let dst = rect(
            panel.app.loc.x + panel.app.size.w - px(70.),
            panel.app.loc.y + px(input.volume_top()),
            src.size.w,
            src.size.h,
        );
        blit(frame, ui, src, dst, 1., damage, &[])?;
    }
    Ok(())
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
    // Slint input and accessibility use a contiguous logical layout.
    // The Settings page has its own texture and a local bottom-left origin.
    let (texture, bottom) = if ui.atlas.settings_open && src.loc.y >= ui.atlas.settings_y {
        let texture = ui
            .settings_texture
            .as_ref()
            .expect("Settings page allocated before composition");
        (
            texture,
            ui.atlas.settings_y + ui.atlas.ph + ui.atlas.overscan(),
        )
    } else {
        (&ui.texture, ui.atlas.height)
    };
    let src = Rectangle::new(
        (src.loc.x as f64, (bottom - src.loc.y - src.size.h) as f64).into(),
        (src.size.w as f64, src.size.h as f64).into(),
    );
    Frame::render_texture_from_to(
        frame,
        texture,
        src,
        dst,
        &local,
        opaque,
        Transform::Flipped180,
        alpha,
    )?;
    Ok(())
}
