//! Geometry and paint parameters sampled once per submitted shell frame.
//! Coordinates in rectangles are physical pixels in the oriented output.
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
            .filter(|_| !s.pin.open())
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
