//! System panels have a live lifetime and a separate, immutable displayed layout.
//! Only the latter supplies touch targets. The former can revoke a target immediately.
use crate::{
    notifications::{NoticeId, Revision},
    panel::{Rect, rect},
    power_menu::{self, Choice, Menu},
    state::ShellState,
};
use smithay::utils::{Physical, Point};
use std::time::Instant;

/// Independent lifetimes. Z order belongs to the sampled stack below.
/// A volume key is still usable when a modal owns the rest of the seat.
#[derive(Default)]
pub struct Overlays {
    pub power: Option<Menu>,
    pub volume_until: Option<Instant>,
}

pub const VOLUME_RAIL_DP: f64 = 80.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Banner {
    pub id: NoticeId,
    pub revision: Revision,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layer {
    Banner(Banner, Rect),
    Volume(Rect),
    Back {
        source: Rect,
        dest: Rect,
        alpha: f32,
        armed: bool,
    },
    Power(Menu, [Rect; 3]),
}

/// Back to front, once per displayed frame. Empty frames allocate nothing.
#[derive(Debug, Default, PartialEq)]
pub struct Stack(Vec<Layer>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Banner(Banner, bool),
    Volume { mute: bool },
    Power(Menu, Option<Choice>),
}

impl Stack {
    pub fn sample(s: &ShellState, app: Rect, work: Rect, scale: f64) -> Self {
        let px = |dp: f64| (dp * scale).round() as i32;
        let mut stack = Self::default();
        let banner = s.notices.banner.filter(|_| !s.covered()).map(|id| {
            let w = px((s.light.width - 24.).clamp(1., 396.));
            let bounds = rect(
                app.loc.x + (app.size.w - w) / 2,
                app.loc.y + px(8.),
                w,
                px(98.),
            );
            (
                Banner {
                    id,
                    revision: s.notices.revision,
                },
                bounds,
            )
        });
        if let Some((id, bounds)) = banner {
            stack.0.push(Layer::Banner(id, bounds));
        }
        if let Some(indicator) = s.router.back.indicator() {
            // A cached chevron follows the contact. Progress only moves and
            // scales a sprite, so no Slint rerasterization is needed.
            let size = px(30. + 16. * indicator.progress);
            let inset = px(-17. + 26. * indicator.progress - 20. * (1. - indicator.opacity));
            let x = if indicator.right {
                app.size.w - inset - size
            } else {
                inset
            };
            let y = work.loc.y - app.loc.y + (indicator.y * f64::from(work.size.h)).round() as i32
                - size / 2;
            let index = i32::from(indicator.right) + 2 * i32::from(indicator.armed);
            stack.0.push(Layer::Back {
                source: rect(px(f64::from(index) * 52.), px(473.), px(50.), px(50.)),
                dest: rect(
                    app.loc.x + x,
                    app.loc.y + y.clamp(0, (app.size.h - size).max(0)),
                    size,
                    size,
                ),
                alpha: (indicator.opacity * (0.72 + 0.28 * indicator.progress)) as f32,
                armed: indicator.armed,
            });
        }
        if let Some(menu) = s.overlays.power {
            stack
                .0
                .push(Layer::Power(menu, power_menu::cells(app, scale)));
        }
        if s.overlays.volume_until.is_some() {
            stack.0.push(Layer::Volume(rect(
                app.loc.x + app.size.w - px(70.),
                app.loc.y + px(s.volume_top()),
                px(58.),
                px(166.),
            )));
        }
        stack
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ {
        self.0.iter().copied()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn power(&self) -> Option<(Menu, [Rect; 3])> {
        self.iter().rev().find_map(|layer| match layer {
            Layer::Power(menu, cells) => Some((menu, cells)),
            _ => None,
        })
    }

    pub fn volume(&self) -> Option<Rect> {
        self.iter().rev().find_map(|layer| match layer {
            Layer::Volume(r) => Some(r),
            _ => None,
        })
    }

    pub fn hit(&self, pixel: Point<f64, Physical>, scale: f64) -> Option<Hit> {
        self.iter().rev().find_map(|layer| match layer {
            Layer::Back { .. } => None,
            Layer::Power(menu, cells) => {
                // The dimmed area is part of the modal surface.
                let choice = Choice::ALL
                    .into_iter()
                    .zip(cells)
                    .find_map(|(choice, r)| r.to_f64().contains(pixel).then_some(choice));
                Some(Hit::Power(menu, choice))
            }
            Layer::Volume(r) => {
                let delta = (pixel - r.loc.to_f64()).to_logical(scale);
                ((-10. ..70.).contains(&delta.x) && (-6. ..172.).contains(&delta.y)).then_some(
                    Hit::Volume {
                        mute: delta.y >= 124.,
                    },
                )
            }
            Layer::Banner(banner, r) => {
                let delta = (pixel - r.loc.to_f64()).to_logical(scale);
                let width = f64::from(r.size.w) / scale;
                ((0. ..width).contains(&delta.x) && (-8. ..102.).contains(&delta.y))
                    .then_some(Hit::Banner(banner, delta.x >= width - 44. && delta.y < 44.))
            }
        })
    }
}
