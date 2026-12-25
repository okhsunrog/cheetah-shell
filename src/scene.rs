//! Compile one sampled layout to back-to-front paint commands.
//! No GL context, window manager, Wayland request or Slint object is needed.
use crate::{
    layout::{Launch, ShellFrame},
    panel::{Panel, Rect, rect},
    snapshot::{SceneSnapshot, Window},
    wm::View,
};
use smithay::utils::Rectangle;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Clip {
    Output,
    Work,
    Background,
}

#[derive(Clone, Copy)]
pub struct Sprite {
    pub source: Rect,
    pub dest: Rect,
    pub alpha: f32,
    pub clip: Clip,
    pub opaque: Option<Rect>,
}

/// Premultiplied RGBA groups in physical output coordinates.
#[derive(PartialEq)]
pub enum Overlay {
    Regions(std::collections::BTreeMap<[u8; 4], Vec<Rect>>),
    Damage,
}

pub enum Paint {
    Sprite(Sprite),
    Solid(Rect, [f32; 4]),
    Backdrop(f32),
    Mask {
        bounds: Rect,
        radius: i32,
        strips: Vec<Rect>,
        alpha: f32,
    },
    LowerLayers,
    Windows,
    UpperLayers,
    Opening(Launch),
    Handle {
        bounds: Rect,
        sample: Option<Rect>,
    },
    Frost(Glass),
}

/// Frosted glass. A renderer that cannot blur paints the tint.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "phone"), allow(dead_code))]
pub struct Glass {
    pub pane: Pane,
    pub bounds: Rect,
    /// Of the corners. The lower ones are square if `foot`.
    pub radius: i32,
    pub foot: bool,
    pub tint: [f32; 4],
    /// How many of the plan's first steps one sees through it.
    pub below: usize,
    /// If not, what is below is no longer drawn, and the glass keeps the
    /// picture it had.
    pub live: bool,
}

/// Each has a blurred picture of its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Drawer,
    Shade,
    Banner,
}

impl Glass {
    /// The glass without the bands that its corners round, and those bands.
    pub fn bands(&self) -> (Rect, [Rect; 2]) {
        let Rectangle { loc, size } = self.bounds;
        let r = self.radius.min(size.h / 2).max(0);
        let low = if self.foot { 0 } else { r };
        (
            rect(loc.x, loc.y + r, size.w, size.h - r - low),
            [
                rect(loc.x, loc.y, size.w, r),
                rect(loc.x, loc.y + size.h - low, size.w, low),
            ],
        )
    }

    /// The glass as rows of rectangles, for a renderer that has no corners.
    pub fn rows(&self) -> Vec<Rect> {
        let (middle, bands) = self.bands();
        let mut rows = vec![middle];
        for (band, down) in bands.into_iter().zip([false, true]) {
            let r = band.size.h;
            for i in 0..r {
                let y = f64::from(if down { i } else { r - 1 - i }) + 0.5;
                let inset = (f64::from(r) - (f64::from(r * r) - y * y).sqrt()).round() as i32;
                rows.push(rect(
                    band.loc.x + inset,
                    band.loc.y + i,
                    band.size.w - 2 * inset,
                    1,
                ));
            }
        }
        rows
    }
}

/// The background of squeekboard's dark style goes on below it.
const STRIP: [f32; 4] = [0., 0., 0., 1.];

/// Tints: `Theme.surface` in look/theme.slint, and what the drawer and the
/// banner were painted with before they became glass.
const SHADE: [f32; 4] = [21. / 255., 37. / 255., 44. / 255., 1.];
const DRAWER: [f32; 4] = [25. / 255., 52. / 255., 56. / 255., 1.];
const BANNER: [f32; 4] = [35. / 255., 57. / 255., 64. / 255., 1.];

/// The only shell configurations which permit a partial repaint.
#[derive(Clone, Copy)]
pub enum Reuse {
    None,
    Stationary,
    Translating { shown: i32, opaque: Option<Rect> },
}

pub struct Plan {
    pub panel: Panel,
    pub clear: [f32; 4],
    pub reuse: Reuse,
    pub backdrop: Option<Rect>,
    /// Which wallpaper that is.
    pub wallpaper: u32,
    pub steps: Vec<Paint>,
}

/// The KMS backend accepts only a root checked against both the actual
/// paint commands and the frozen Wayland surface trees.
pub struct DirectScanout<'a>(
    &'a smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
);

impl DirectScanout<'_> {
    pub fn root(&self) -> &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
        self.0
    }
}

impl Plan {
    pub fn direct<'a>(&self, snapshot: &'a SceneSnapshot) -> Option<DirectScanout<'a>> {
        let shell = snapshot.shell.as_ref()?;
        if !shell.immersive || !self.client_only() {
            return None;
        }
        snapshot.scanout_candidate().map(DirectScanout)
    }

    /// A primary-plane-only submission cannot reproduce shell drawing.
    /// The snapshot independently validates the visible Wayland trees.
    fn client_only(&self) -> bool {
        self.backdrop.is_none()
            && matches!(
                self.steps.as_slice(),
                [Paint::LowerLayers, Paint::Windows, Paint::UpperLayers]
            )
    }

    pub fn build<S>(scene: &SceneSnapshot<S>) -> Option<Self> {
        scene.shell.as_ref().map(|layout| {
            Self::desktop(
                layout,
                &scene.windows,
                !scene.below.is_empty() || !scene.above.is_empty(),
            )
        })
    }

    /// The raster cache and the renderer consume the same texture references.
    pub fn sources(&self) -> impl Iterator<Item = Rect> + '_ {
        self.backdrop
            .into_iter()
            .chain(self.steps.iter().filter_map(|step| {
                if let Paint::Sprite(s) = step {
                    Some(s.source)
                } else {
                    None
                }
            }))
    }

    pub fn desktop<S>(layout: &ShellFrame, windows: &[Window<S>], layers: bool) -> Self {
        let p = layout.panel;
        let a = layout.atlas;
        let mut plan = Self {
            panel: p,
            clear: [13. / 255., 23. / 255., 31. / 255., 1.],
            reuse: Reuse::None,
            backdrop: None,
            wallpaper: a.wallpaper,
            steps: Vec::with_capacity(24),
        };
        let home = (layout.progress - 1.).clamp(0., 1.);
        let blur = (layout.progress * 6.).min(1.) * (1. - home * home * (3. - 2. * home));
        let corner = (16. * a.scale).round() as i32 + 2;
        let opaque = rect(0, corner, a.pw, (a.ph - 2 * corner).max(0));
        if layout.cover.is_none()
            && !layers
            && !layout.sliding
            && layout.layers.is_empty()
            && layout.opening.is_none()
            && layout.shade_position == 0.
            && layout.flash == 0.
        {
            if !layout.settings_active
                && matches!(layout.policy.view(), Some(View::Application(_)))
                && layout.progress == 0.
                && layout.drawer_position == 0.
            {
                plan.reuse = Reuse::Stationary;
            } else if layout.empty && home == 1. {
                // Leave both corner bands of the wallpaper under the rounded sheet.
                let mut covered = opaque;
                covered.loc += layout.drawer.loc;
                plan.reuse = Reuse::Translating {
                    shown: layout.drawer.size.h,
                    opaque: (!covered.is_empty()).then_some(covered),
                };
            }
        }
        use crate::policy::Plane;
        let mut wallpaper = 0;
        for plane in layout.policy.planes() {
            match plane {
                Plane::Background => {
                    plan.background(layout, home, blur);
                    wallpaper = plan.steps.len();
                }
                Plane::LowerLayers => plan.steps.push(Paint::LowerLayers),
                Plane::Applications => plan.steps.push(Paint::Windows),
                Plane::Settings => plan.settings(layout),
                Plane::Cards => plan.cards(layout, blur),
                Plane::Drawer => {
                    if layout.drawer.size.h > 0 {
                        let dst = layout.drawer;
                        let mut bounds = dst;
                        bounds.size.h += layout.raised;
                        // Not the cards: they move, and a picture of the
                        // wallpaper serves the whole gesture.
                        plan.steps.push(Paint::Frost(Glass {
                            pane: Pane::Drawer,
                            bounds,
                            radius: (16. * a.scale).round() as i32,
                            foot: true,
                            tint: DRAWER,
                            below: wallpaper,
                            live: true,
                        }));
                        plan.sprite(rect(0, a.top, a.pw, dst.size.h), dst, 1., Clip::Output);
                        if layout.raised > 0 {
                            let src = rect(0, (294. * a.scale).round() as i32, a.pw, layout.raised);
                            let raised =
                                rect(dst.loc.x, dst.loc.y + dst.size.h, a.pw, layout.raised);
                            plan.sprite(src, raised, 1., Clip::Output);
                        }
                    }
                }
                Plane::UpperLayers => plan.steps.push(Paint::UpperLayers),
                Plane::Opening => plan.opening(layout),
                Plane::Shade => plan.shade(layout),
                Plane::Status => plan.status(layout),
                Plane::Navigation => plan.handle(layout, windows.iter().any(|w| w.edge_to_edge)),
                Plane::Cover => {
                    if let Some(dst) = layout.cover {
                        plan.clear = [0.063, 0.137, 0.173, 1.];
                        if a.photo {
                            plan.sprite(a.wallpaper_place(), dst, 1., Clip::Output);
                        }
                        plan.sprite(
                            rect(a.shade_x, a.shade_y, a.pw, a.ph),
                            dst,
                            1.,
                            Clip::Output,
                        );
                    }
                }
                Plane::System => plan.overlays(layout),
            }
        }
        if layout.flash > 0. {
            let output = Rectangle::from_size(p.output_size);
            plan.steps.push(Paint::Solid(output, [layout.flash; 4]));
        }
        plan
    }

    fn blit(&mut self, source: Rect, dest: Rect, alpha: f32, clip: Clip, opaque: Option<Rect>) {
        if source.is_empty() || dest.is_empty() || alpha <= 0. {
            return;
        }
        self.steps.push(Paint::Sprite(Sprite {
            source,
            dest,
            alpha,
            clip,
            opaque,
        }));
    }

    fn sprite(&mut self, src: Rect, dst: Rect, alpha: f32, clip: Clip) {
        self.blit(src, dst, alpha, clip, None);
    }

    fn background(&mut self, f: &ShellFrame, home: f64, blur: f64) {
        let a = f.atlas;
        let app = self.panel.app;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        let wallpaper = a.wallpaper_place();
        if home > 0. && blur < 1. {
            self.blit(
                wallpaper,
                app,
                f.workspace as f32,
                Clip::Background,
                Some(Rectangle::from_size(app.size)),
            );
        }
        if blur > 0. {
            self.backdrop = Some(wallpaper);
            self.steps.push(Paint::Backdrop(blur as f32));
        }
        if f.empty && home < 1. {
            let (src, dst) = a.empty_overview_label(self.panel);
            self.sprite(src, dst, (1. - home) as f32, Clip::Background);
        }
        if home > 0. {
            // The four dp gutter below the app buttons keeps filtered
            // sampling away from the adjacent sheet.
            for (y, height, dy) in [(96., 112., px(18.)), (208., 80., a.pins_top())] {
                let src = rect(0, px(y), a.pw, px(y + height) - px(y));
                let dst = rect(app.loc.x, app.loc.y + dy, a.pw, src.size.h);
                self.sprite(src, dst, home as f32, Clip::Background);
            }
        }
    }

    fn settings(&mut self, f: &ShellFrame) {
        let a = f.atlas;
        let Some(card) = f.settings.filter(|_| a.settings_open) else {
            return;
        };
        let edge = |n: i32| (n as f64 * card.size.h as f64 / a.ph as f64).round() as i32;
        for (start, end, offset) in a.list.slices(a.ph, f.list_offset, a.overscan()) {
            let src = rect(
                a.settings_x,
                a.settings_y + start + offset,
                a.pw,
                end - start,
            );
            let dst = rect(
                card.loc.x,
                card.loc.y + edge(start),
                card.size.w,
                edge(end) - edge(start),
            );
            self.sprite(src, dst, 1., Clip::Work);
        }
        if let Some(y) = f.settings_light {
            self.light(
                f,
                card,
                (y * a.scale).round() as i32,
                (a.list.top, a.list.bottom),
                Clip::Work,
            );
        }
    }

    fn cards(&mut self, layout: &ShellFrame, blur: f64) {
        let panel = self.panel;
        let a = layout.atlas;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        // A saved task never reuses a client buffer, title or screenshot.
        for placement in &layout.placements {
            let crate::wm::Content::Reopen(item) = placement.content else {
                continue;
            };
            let card = placement.bounds;
            let Some(clipped) = card.intersection(panel.app) else {
                continue;
            };
            self.steps
                .push(Paint::Solid(clipped, [0.075, 0.159, 0.18, 1.]));
            let x = match item.reason {
                crate::wm::Recovery::PreviousSession => 216.,
                crate::wm::Recovery::UnexpectedExit => 460.,
            };
            let w = px(236.).min(card.size.w);
            let h = px(50.).min(card.size.h);
            let dst = rect(
                card.loc.x + (card.size.w - w) / 2,
                card.loc.y + (card.size.h - h) / 2,
                w,
                h,
            );
            self.sprite(
                rect(px(x), px(473.), px(236.), px(50.)),
                dst,
                1.,
                Clip::Work,
            );
        }
        // Mask the perimeter of every card, including saved and built-in tasks.
        if blur > 0. && layout.shade_position < 1. && layout.drawer_position < 1. {
            for card in layout.placements.iter().map(|p| p.bounds) {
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
                self.steps.push(Paint::Mask {
                    bounds: rect(x, y, w, h),
                    radius,
                    strips,
                    alpha: blur as f32,
                });
            }
        }
        if layout.cards.selected.is_some() {
            self.steps.push(Paint::Solid(panel.app, [0., 0., 0., 0.38]));
        }
        for &(src, dst) in layout.cards.sprites.iter().flatten() {
            let alpha = (1. - (layout.progress - 1.).abs() * 3.).clamp(0., 1.) as f32;
            self.sprite(src, dst, alpha, Clip::Work);
        }
    }

    fn opening(&mut self, f: &ShellFrame) {
        let a = f.atlas;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        if let Some(launch) = f.opening {
            self.steps.push(Paint::Opening(launch));
            let card = launch.card;
            let icon = (launch.badge * 1.48).round() as i32;
            let dst = rect(
                card.loc.x + (card.size.w - icon) / 2,
                card.loc.y + (card.size.h - icon) / 2,
                icon,
                icon,
            );
            self.sprite(
                rect(px(196.), px(1.), px(42.), px(42.)),
                dst,
                launch.alpha,
                Clip::Output,
            );
        }
    }
    fn shade(&mut self, f: &ShellFrame) {
        let p = self.panel;
        let a = f.atlas;
        if !p.status.is_empty() {
            self.steps
                .push(Paint::Solid(p.status, [0.06, 0.10, 0.13, 1.]));
        }
        let shown = f.shade.size.h;
        if shown > 0 {
            self.steps.push(Paint::Frost(Glass {
                pane: Pane::Shade,
                bounds: f.shade,
                radius: 0,
                foot: true,
                tint: SHADE,
                below: self.steps.len(),
                live: f.shade_position < 1.,
            }));
            self.sprite(
                rect(a.shade_x, a.shade_y, a.pw, shown),
                f.shade,
                1.,
                Clip::Output,
            );
            for (src, dst, alpha) in f.notice_cards() {
                self.sprite(src, dst, alpha, Clip::Output);
            }
        }
        if shown > 0 || f.preview {
            self.light(
                f,
                p.app,
                f.shade_light,
                (0, if f.preview { a.ph } else { shown }),
                Clip::Output,
            );
        }
    }
    fn status(&mut self, f: &ShellFrame) {
        let p = self.panel;
        let a = f.atlas;
        if !f.immersive {
            let mut strip = |x: i32, y: i32, w: i32, h: i32, dst: Rect| {
                let px = |d: i32| (f64::from(d) * a.scale).round() as i32;
                self.sprite(
                    rect(px(x), px(y), px(x + w) - px(x), px(y + h) - px(y)),
                    dst,
                    1.,
                    Clip::Output,
                )
            };
            if p.side_status {
                strip(0, 0, 40, 40, p.clock);
                strip(90, 0, 40, 64, p.indicators);
            } else {
                strip(0, 0, 78, 32, p.clock);
                strip(90, 0, 102, 32, p.indicators);
            }
            strip(0, 64, 32, 32, p.camera);
            // Bluetooth, beside the other indicators.
            let dp = |d: f64| (d * a.scale).round() as i32;
            let (spot, side) = (p.indicators.loc, dp(16.));
            let at = if p.side_status {
                (spot.x + (p.indicators.size.w - side) / 2, spot.y - dp(22.))
            } else {
                (spot.x - dp(18.), spot.y + dp(8.))
            };
            strip(38, 68, 16, 16, rect(at.0, at.1, side, side));
            let ([x, y, w, h], at) = p.marks();
            strip(x, y, w, h, at);
        }
    }
    fn handle(&mut self, f: &ShellFrame, edge_to_edge: bool) {
        let p = self.panel;
        let shown = f.shade.size.h;
        let mut bounds = p.handle;
        if let Some(keys) = f.keys {
            if let Some((strip, handle)) = keys.strip {
                self.steps.push(Paint::Solid(strip, STRIP));
                bounds = handle;
            }
            for (source, place, _) in keys.buttons(f.atlas.scale) {
                self.sprite(source, place, 1., Clip::Output);
            }
        }
        if !bounds.is_empty() {
            let adaptive = edge_to_edge
                && f.keys.is_none_or(|k| k.strip.is_none())
                && shown < p.app.size.h
                && f.workspace == 0.
                && f.drawer_position == 0.;
            let sample = adaptive.then(|| {
                rect(
                    bounds.loc.x,
                    bounds.loc.y + bounds.size.h / 2,
                    bounds.size.w,
                    1,
                )
            });
            self.steps.push(Paint::Handle { bounds, sample });
        }
    }

    /// The two ends and divider are slices of one cached control texture.
    fn light(&mut self, f: &ShellFrame, card: Rect, y: i32, clip: (i32, i32), layer: Clip) {
        let a = f.atlas;
        let value = f.brightness;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        let (top, bottom) = (y.max(clip.0), (y + px(60.)).min(clip.1));
        if bottom <= top {
            return;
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
            self.sprite(src, dst, 1., layer);
        }
    }

    fn overlays(&mut self, f: &ShellFrame) {
        let a = f.atlas;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        let base = a.pw.max(px(240.));
        use crate::system::Layer;
        for layer in f.layers.iter() {
            let (x, dst) = match layer {
                Layer::Back {
                    source,
                    dest,
                    alpha,
                    ..
                } => {
                    self.sprite(source, dest, alpha, Clip::Output);
                    continue;
                }
                Layer::Banner(_, dst) => (70., dst),
                Layer::Volume(dst) => (2., dst),
                Layer::Power(_, cells) => {
                    self.steps.push(Paint::Solid(
                        Rectangle::from_size(self.panel.output_size),
                        [0., 0., 0., 0.55],
                    ));
                    for (src, dst) in crate::power_menu::sources(&a).into_iter().zip(cells) {
                        self.sprite(src, dst, 1., Clip::Output);
                    }
                    continue;
                }
            };
            if let Layer::Banner(..) = layer {
                self.steps.push(Paint::Frost(Glass {
                    pane: Pane::Banner,
                    bounds: dst,
                    radius: px(21.),
                    foot: false,
                    tint: BANNER,
                    below: self.steps.len(),
                    live: true,
                }));
            }
            self.sprite(
                rect(base + px(x), px(298.), dst.size.w, dst.size.h),
                dst,
                1.,
                Clip::Output,
            );
        }
    }

    #[cfg(feature = "phone")]
    /// Whether windows are among the first `end` steps.
    pub fn shows_clients(&self, end: usize) -> bool {
        self.steps[..end].iter().any(|step| {
            matches!(
                step,
                Paint::LowerLayers | Paint::Windows | Paint::UpperLayers
            )
        })
    }

    #[cfg(feature = "phone")]
    /// Changes whenever the first `end` steps paint something else, given the
    /// same textures and windows.
    pub fn fingerprint(&self, end: usize) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        let area = |r: Rect| (r.loc.x, r.loc.y, r.size.w, r.size.h);
        for (index, step) in self.steps[..end].iter().enumerate() {
            index.hash(&mut hash);
            match step {
                Paint::Sprite(s) => {
                    (0, area(s.source), area(s.dest), s.alpha.to_bits()).hash(&mut hash);
                }
                Paint::Solid(dst, rgba) => (1, area(*dst), rgba.map(f32::to_bits)).hash(&mut hash),
                Paint::Backdrop(alpha) => (2, alpha.to_bits()).hash(&mut hash),
                Paint::Mask {
                    bounds,
                    radius,
                    alpha,
                    ..
                } => (3, area(*bounds), radius, alpha.to_bits()).hash(&mut hash),
                Paint::LowerLayers => 4.hash(&mut hash),
                Paint::Windows => 5.hash(&mut hash),
                Paint::UpperLayers => 6.hash(&mut hash),
                Paint::Opening(launch) => {
                    let look = [launch.alpha, launch.corner, launch.badge].map(f32::to_bits);
                    (7, area(launch.card), look).hash(&mut hash);
                }
                Paint::Handle { bounds, .. } => (8, area(*bounds)).hash(&mut hash),
                Paint::Frost(glass) => (9, area(glass.bounds)).hash(&mut hash),
            }
        }
        hash.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{panel::Rotation, shell_ui::Atlas, state::ShellState};

    #[test]
    fn cover_has_no_sampling_path_to_the_desktop() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let a = Atlas::new(&p);
        let mut shell = ShellState::new(true);
        shell.configure_geometry(&p, a);
        let f = ShellFrame::new(&shell, p, a, 0, 0, 0, false);
        let plan = Plan::desktop::<()>(&f, &[], true);
        assert!(matches!(plan.steps.as_slice(), [Paint::Sprite(_)]));
        assert_eq!(
            plan.sources().collect::<Vec<_>>(),
            [rect(a.shade_x, a.shade_y, a.pw, a.ph)]
        );
        assert!(plan.backdrop.is_none());
        assert!(matches!(plan.reuse, Reuse::None));
    }

    #[test]
    fn a_flash_lies_over_everything_and_leaves_nothing_behind() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let a = Atlas::new(&p);
        let mut shell = ShellState::new(false);
        shell.configure_geometry(&p, a);
        shell.wm.lift.reconcile(1, 0.);
        let plan = |shell: &ShellState| {
            let f = ShellFrame::new(shell, p, a, 0, 0, 0, true);
            Plan::desktop::<()>(&f, &[], false)
        };
        assert!(plan(&shell).client_only());
        let now = std::time::Instant::now();
        shell.flash.start(now);
        let lit = plan(&shell);
        assert!(!lit.client_only() && matches!(lit.reuse, Reuse::None));
        assert!(matches!(lit.steps.last(), Some(Paint::Solid(r, _)) if r.size == p.output_size));
        shell.flash.tick(now + std::time::Duration::from_secs(1));
        assert!(plan(&shell).client_only());
    }

    #[test]
    fn power_menu_dims_the_whole_output_below_its_three_rows() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let a = Atlas::new(&p);
        for covered in [false, true] {
            let mut shell = ShellState::new(covered);
            shell.configure_geometry(&p, a);
            shell.show_power_menu(std::time::Instant::now());
            let f = ShellFrame::new(&shell, p, a, 0, 0, 0, false);
            let plan = Plan::desktop::<()>(&f, &[], false);
            assert!(matches!(plan.reuse, Reuse::None));
            let dim = plan
                .steps
                .iter()
                .position(|s| matches!(s, Paint::Solid(r, _) if r.size == p.output_size))
                .unwrap();
            let rows: Vec<_> = plan.steps[dim + 1..]
                .iter()
                .map(|s| match s {
                    Paint::Sprite(s) => (s.source, s.dest),
                    _ => panic!("only the menu is above the dimmed scene"),
                })
                .collect();
            let expected: Vec<_> = crate::power_menu::sources(&a)
                .into_iter()
                .zip(f.layers.power().unwrap().1)
                .collect();
            assert_eq!(rows, expected);
        }
    }

    #[test]
    fn shell_layers_draw_in_hit_priority_order() {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let a = Atlas::new(&p);
        let mut shell = ShellState::new(false);
        shell.configure_geometry(&p, a);
        shell.shade.position = 0.5;
        let f = ShellFrame::new(&shell, p, a, 0, 0, 0, false);
        let plan = Plan::desktop::<()>(&f, &[], true);
        let order: Vec<_> = plan
            .steps
            .iter()
            .filter_map(|step| {
                Some(match step {
                    Paint::LowerLayers => "below",
                    Paint::Windows => "windows",
                    Paint::Sprite(s) if s.dest == f.drawer => "drawer",
                    Paint::UpperLayers => "above",
                    Paint::Sprite(s) if s.dest == f.shade => "shade",
                    Paint::Handle { .. } => "handle",
                    _ => return None,
                })
            })
            .collect();
        assert_eq!(
            order,
            ["below", "windows", "drawer", "above", "shade", "handle"]
        );
        assert!(matches!(plan.reuse, Reuse::None));
    }
}
