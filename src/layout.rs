//! Geometry and paint parameters sampled once per submitted shell frame.
//! Coordinates in rectangles are physical pixels in the oriented output.
use crate::osk::Request;
use crate::{
    input::Light,
    panel::{Panel, Rect, rect},
    recents::Overlay,
    shell_ui::Atlas,
    state::ShellState,
    wm::TaskId,
};
use std::time::Instant;

#[derive(Clone, PartialEq)]
pub struct CardPlacement {
    pub task: TaskId,
    pub content:
        crate::wm::Content<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    pub bounds: Rect,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Launch {
    pub card: Rect,
    pub alpha: f32,
    pub corner: f32,
    pub badge: f32,
}

/// The buttons of the on-screen keyboard beside the gesture handle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Keys {
    /// The strip under the keyboard and the handle in it. Without them the
    /// button calls the keyboard.
    pub strip: Option<(Rect, Rect)>,
    pub button: Rect,
    /// Goes on to the next layout.
    pub turn: Option<Rect>,
}

impl Keys {
    /// Logical. gesture-bar.slint has the sprites.
    const SIZE: [f64; 2] = [44., 24.];
    /// Clear of the round corners of the display.
    const INSET: f64 = 30.;

    fn new(s: &ShellState, panel: &Panel, scale: f64) -> Option<Self> {
        let px = |dp: f64| (dp * scale).round() as i32;
        let app = panel.app;
        let bottom = app.loc.y + app.size.h;
        let [w, h] = Self::SIZE.map(px);
        let left = app.loc.x + px(Self::INSET);
        let right = app.loc.x + app.size.w - px(Self::INSET) - w;
        if s.keyboard_up {
            let top = bottom - px(crate::gesture::NAVIGATION_HEIGHT_DP);
            let strip = rect(app.loc.x, top, app.size.w, panel.output_size.h - top);
            let middle = (top + bottom - h) / 2;
            return Some(Self {
                strip: Some((strip, panel.handle)),
                button: rect(left, middle, w, h),
                turn: s.keyboard_layouts.then(|| rect(right, middle, w, h)),
            });
        }
        let resting = s.wm.lift.active_index().is_some()
            && s.opening.is_none()
            && !s.shade.engaged()
            && !s.drawer.engaged();
        (s.keyboard_offered && resting && !panel.handle.is_empty()).then(|| Self {
            strip: None,
            button: rect(right, bottom - h, w, h),
            turn: None,
        })
    }

    /// Each with its place in the atlas and what a tap on it does.
    pub fn buttons(self, scale: f64) -> impl Iterator<Item = (Rect, Rect, Request)> {
        let px = move |dp: f64| (dp * scale).round() as i32;
        let toggle = if self.strip.is_some() { 244. } else { 292. };
        [
            Some((toggle, 1., self.button, Request::Toggle)),
            self.turn.map(|turn| (292., 27., turn, Request::Turn)),
        ]
        .into_iter()
        .flatten()
        .map(move |(x, y, place, request)| {
            let source = rect(px(x), px(y), place.size.w, place.size.h);
            (source, place, request)
        })
    }

    /// A finger needs more than the picture.
    fn hit(
        self,
        p: smithay::utils::Point<f64, smithay::utils::Physical>,
        scale: f64,
    ) -> Option<Request> {
        let around = 14. * scale;
        self.buttons(scale).find_map(|(_, place, request)| {
            let x = f64::from(place.loc.x);
            (x - around..x + f64::from(place.size.w) + around)
                .contains(&p.x)
                .then_some(request)
        })
    }
}

#[derive(PartialEq)]
pub struct ShellFrame {
    pub panel: Panel,
    pub work: Rect,
    pub atlas: Atlas,
    pub revision: u64,
    pub list_offset: i32,
    pub list_inset: i32,
    pub policy: crate::policy::Policy,
    pub cards: Overlay,
    pub placements: Vec<CardPlacement>,
    pub card_scale: f64,
    pub settings: Option<Rect>,
    pub settings_active: bool,
    pub cover: Option<Rect>,
    pub pad: Option<crate::pin::Grid>,
    pub media: Option<crate::media::Buttons>,
    /// The line of the player on the open shade, and the model it belongs to.
    pub media_line: Option<crate::media::Model>,
    pub opening: Option<Launch>,
    pub empty: bool,
    pub progress: f64,
    pub workspace: f64,
    pub drawer: Rect,
    pub raised: i32,
    pub drawer_position: f64,
    pub shade: Rect,
    pub shade_position: f64,
    pub preview: bool,
    pub sliding: bool,
    pub brightness: f64,
    pub settings_light: Option<f64>,
    pub shade_light: i32,
    pub layers: crate::system::Stack,
    pub notices: crate::notifications::Revision,
    pub list: crate::notifications::list::Shown,
    pub immersive: bool,
    pub keys: Option<Keys>,
    /// White over everything, of a picture that was taken.
    pub flash: f32,
}

impl ShellFrame {
    pub fn new(
        s: &ShellState,
        panel: Panel,
        a: Atlas,
        revision: u64,
        list_offset: i32,
        list_inset: i32,
        fullscreen: bool,
    ) -> Self {
        let immersive =
            fullscreen && s.opening.is_none() && s.shade.position == 0. && s.drawer.position == 0.;
        let work = panel.app;
        let shown = (!immersive || s.keyboard_up) && !s.covered();
        let keys = shown.then(|| Keys::new(s, &panel, a.scale)).flatten();
        let panel = if immersive { panel.fullscreen() } else { panel };
        let app = panel.app;
        let px = |dp: f64| (dp * a.scale).round() as i32;
        let lift = &s.wm.lift;
        let workspace = lift.workspace_opacity();
        let shelf = f64::from(a.shelf()) * workspace;
        let shown = (shelf + (f64::from(a.ph) - shelf) * s.drawer.position).round() as i32;
        let raised = a.raised(lift, s.drawer.position);
        let drawer = rect(app.loc.x, app.loc.y + a.ph - shown - raised, a.pw, shown);
        let shade_position = if s.preview() { 0. } else { s.shade.position };
        let shade = rect(
            app.loc.x,
            app.loc.y,
            app.size.w,
            (shade_position * f64::from(app.size.h)).round() as i32,
        );
        let cover = s.covered().then(|| {
            let mut dst = app;
            dst.loc.y -= px(s.pull * 0.52);
            dst
        });
        let pad = cover
            .filter(|_| s.pin.open())
            .map(|dst| crate::pin::Grid::new(dst, (a.pw, a.ph), a.scale));
        let media = cover
            .filter(|_| !s.pin.open() && !s.finger.adding())
            .and_then(|dst| crate::media::Buttons::new(&s.media, dst, (a.pw, a.ph), a.scale));
        let layers = crate::system::Stack::sample(s, app, work, a.scale);
        let mut settings = None;
        let mut placements = Vec::new();
        for (index, task) in s.wm.tasks().iter().enumerate() {
            if s.card_visible(index) {
                let bounds = crate::recents::bounds(lift, &panel, index, task.surface());
                if matches!(task.content, crate::wm::Content::Settings) {
                    settings = Some(bounds);
                }
                placements.push(CardPlacement {
                    task: task.id,
                    content: task.content.clone(),
                    bounds,
                });
            }
        }
        let opening = s.opening.as_ref().map(|opening| {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(opening.start).as_secs_f64();
            let remaining =
                cheetah_look::sheet_remaining(elapsed / cheetah_look::LAUNCH_EXPAND.as_secs_f64());
            let fade = opening.revealed_at().map_or(0., |t| {
                (now.saturating_duration_since(t).as_secs_f64()
                    / cheetah_look::LAUNCH_FADE.as_secs_f64())
                .min(1.)
            });
            let side = opening.size_dp * a.scale;
            let axis = |length: i32, origin: f64| {
                let full = f64::from(length);
                let size = (full + (side - full) * remaining).round() as i32;
                let start = (full * origin - side / 2.).clamp(0., (full - side).max(0.));
                ((start * remaining).round() as i32, size)
            };
            let (x, w) = axis(a.pw, opening.origin[0]);
            let (y, h) = axis(a.ph, opening.origin[1]);
            let pulse = 1.5 * (elapsed.min(cheetah_look::LAUNCH_EXPAND.as_secs_f64()) * 5.).sin();
            Launch {
                card: rect(app.loc.x + x, app.loc.y + y, w, h),
                alpha: (1. - fade * fade * (3. - 2. * fade)) as f32,
                corner: (a.scale * 24. * remaining.sqrt()) as f32,
                badge: ((side * 0.5 * remaining + (38. + pulse) * a.scale * (1. - remaining))
                    * (1. + 0.16 * fade)) as f32,
            }
        });
        let list = if shade.size.h > 0 && cover.is_none() {
            s.list.sample(shade.size.h, s.motion_time(Instant::now()))
        } else {
            Default::default()
        };
        Self {
            panel,
            work,
            atlas: a,
            revision,
            list_offset,
            list_inset,
            policy: s.policy(),
            cards: s.cards,
            placements,
            card_scale: lift.scale(),
            settings,
            settings_active: s.settings_active(),
            cover,
            pad,
            media,
            media_line: Some(s.media).filter(|m| m.shown && m.can.seek && shade_position == 1.),
            opening,
            empty: lift.is_empty(),
            progress: lift.progress,
            workspace,
            drawer,
            raised,
            drawer_position: s.drawer.position,
            shade,
            shade_position,
            preview: s.preview(),
            sliding: s.sliding(),
            brightness: s.light.value,
            settings_light: s.light.settings_y,
            shade_light: px(Light::shade_y(s.height_dp)),
            layers,
            notices: if shade_position > 0. {
                s.notices.revision
            } else {
                Default::default()
            },
            list,
            immersive,
            keys,
            flash: s.flash.white(),
        }
    }

    /// The cards of the open shade: where the atlas has them, and the output.
    pub fn notice_cards(&self) -> impl Iterator<Item = (Rect, Rect, f32)> + '_ {
        let strip = self.atlas.strip().loc;
        self.list.sprites.iter().map(move |s| {
            let (mut src, mut dst) = (s.source, s.dest);
            src.loc += strip;
            dst.loc += self.panel.app.loc;
            (src, dst, s.alpha)
        })
    }

    pub fn pixel(&self, p: [f64; 2]) -> smithay::utils::Point<f64, smithay::utils::Physical> {
        (
            f64::from(self.work.loc.x) + p[0] * f64::from(self.work.size.w),
            f64::from(self.work.loc.y) + p[1] * f64::from(self.work.size.h),
        )
            .into()
    }
    /// At the height of the gesture handle.
    pub fn keys_hit(&self, p: [f64; 2]) -> Option<Request> {
        self.keys?.hit(self.pixel(p), self.atlas.scale)
    }
    pub fn drawer_top(&self) -> f64 {
        f64::from(self.drawer.loc.y - self.work.loc.y) / f64::from(self.work.size.h)
    }
    pub fn system_hit(&self, p: [f64; 2]) -> Option<crate::system::Hit> {
        self.layers.hit(self.pixel(p), self.atlas.scale)
    }
    pub fn card_at(&self, p: [f64; 2]) -> Option<TaskId> {
        let pixel = self.pixel(p);
        self.placements
            .iter()
            .find(|c| c.bounds.to_f64().contains(pixel))
            .map(|c| c.task)
    }
}

impl ShellState {
    /// Use the same visibility rule for layout waits and frame construction.
    pub fn card_visible(&self, index: usize) -> bool {
        let lift = &self.wm.lift;
        let zoom = lift.scale();
        let center = lift.center_x(index);
        !self.covered()
            && (self.preview() || self.shade.position < 1.)
            && self.drawer.position < 1.
            && zoom >= 0.001
            && center + zoom / 2. > 0.
            && center - zoom / 2. < 1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::Rotation;
    use smithay::utils::Rectangle;

    #[test]
    fn the_button_of_the_keyboard_keeps_clear_of_the_handle_and_the_corners() {
        for (size, rotation) in [
            ((1440, 3120), Rotation::Upright),
            ((3120, 1440), Rotation::Right),
            ((3120, 1440), Rotation::Left),
        ] {
            let panel = Panel::new(size.into(), rotation, true);
            let atlas = Atlas::new(&panel);
            let mut shell = ShellState::new(false);
            shell.configure_geometry(&panel, atlas);
            let frame = |shell: &ShellState| ShellFrame::new(shell, panel, atlas, 0, 0, 0, false);
            assert_eq!(frame(&shell).keys, None);
            shell.wm.lift.reconcile(1, 0.);
            shell.keyboard_offered = true;
            let call = frame(&shell).keys.unwrap();
            assert_eq!(call.strip, None);
            shell.keyboard_up = true;
            shell.keyboard_layouts = true;
            let hide = frame(&shell).keys.unwrap();
            let (strip, handle) = hide.strip.unwrap();
            assert!(strip.contains_rect(hide.button) && strip.contains_rect(handle));
            assert_eq!(strip.loc.y + strip.size.h, panel.output_size.h);
            for (source, place, _) in [call, hide].iter().flat_map(|k| k.buttons(atlas.scale)) {
                assert!(!place.overlaps(handle));
                assert!(panel.app.contains_rect(place));
                assert!(
                    Rectangle::from_size((atlas.width, atlas.top).into()).contains_rect(source)
                );
            }
            assert_eq!(hide.buttons(atlas.scale).count(), 2);
            let at = |rect: Rect| {
                let [x, y] = [rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2];
                hide.hit((f64::from(x), f64::from(y)).into(), atlas.scale)
            };
            assert_eq!(at(hide.button), Some(Request::Toggle));
            assert_eq!(at(hide.turn.unwrap()), Some(Request::Turn));
            assert_eq!(at(handle), None);
        }
    }
}
