//! Resolve a press against the displayed scene before starting any interaction.
//! Both pointer and touch use this priority order. A stale hit must not fall
//! through to an application underneath the old surface.
use super::{ShellState, recognition};

pub(super) enum CardBinding {
    Automatic,
    Displayed(Option<usize>),
}

pub(super) enum Target {
    Blocked,
    Audio {
        mute: bool,
    },
    Cover,
    Banner(i32),
    DismissOpening,
    SideBar,
    HomeEdge {
        shade: bool,
        position: f64,
    },
    Light,
    Shade(f64),
    Card {
        hit: Option<crate::recents::CardHit>,
        modal: bool,
        index: Option<usize>,
    },
    Launcher {
        position: f64,
        top: f64,
    },
    SettingsEdge,
    Settings,
    Client,
    Layer,
    Navigation {
        tap: bool,
        binding: CardBinding,
    },
}

impl ShellState {
    pub(super) fn press_target(&self, p: [f64; 2]) -> Target {
        if self.dark || self.router.contact.is_some() {
            return Target::Blocked;
        }
        let shown = self.shown();
        let frame = shown.as_ref().and_then(|s| s.shell.as_ref());
        if (self.frames.is_some() && frame.is_none())
            || frame.is_some_and(|f| f.cover.is_some() && !self.covered)
        {
            return Target::Blocked;
        }
        if self.audio_hit(p) {
            return if self.volume_until.is_some() {
                Target::Audio {
                    mute: p[1] * self.height_dp - self.volume_top() >= 124.,
                }
            } else {
                Target::Blocked
            };
        }
        if self.covered {
            return Target::Cover;
        }
        if self.banner_hit(p) {
            let id = frame
                .and_then(|f| f.banner)
                .map_or(self.banner, |(id, _)| id);
            return if id == self.banner {
                Target::Banner(id)
            } else {
                Target::Blocked
            };
        }
        if self.opening.as_ref().is_some_and(|o| o.waiting()) {
            return Target::DismissOpening;
        }
        let side_bar = self.side_status && !frame.map_or(self.immersive, |f| f.immersive);
        let shade_pos = frame.map_or(self.shade.position, |f| f.shade_position);
        let drawer_pos = frame.map_or(self.drawer.position, |f| f.drawer_position);
        let overlay = frame.map_or(&self.cards, |f| &f.cards);
        let overview = frame.map_or(self.wm.lift.in_overview(), |f| {
            f.view == crate::wm::View::Overview
        });
        let home = frame.map_or(self.wm.lift.home_visible(), |f| {
            f.view == crate::wm::View::Home
        });
        let travel = 1. - self.wm.lift.sheet_fraction();
        let top = frame.map_or(travel * (1. - drawer_pos), |f| f.drawer_top());
        if frame.is_some_and(|f| {
            f.opening.is_some() || f.view != self.wm.view() || f.immersive != self.immersive
        }) {
            return Target::Blocked;
        }
        if (shade_pos == 0. && self.shade.engaged()) || (drawer_pos == 0. && self.drawer.engaged())
        {
            return Target::Blocked;
        }
        let hit = overlay.hit(p);
        let modal = overlay.selected.is_some();
        let bottom = p[1] >= self.handle_top;
        if side_bar && !(0. ..=1.).contains(&p[0]) {
            return Target::SideBar;
        }
        // Upper layers are painted above the drawer and card controls.
        // Status, the shade and the navigation handle remain on top.
        if shade_pos == 0.
            && !self.shade.engaged()
            && !self.on_handle(p)
            && !self.top_shade_edge(p)
            && let (Some(shown), Some(frame)) = (&shown, frame)
            && shown.upper_layer_hit(frame.pixel(p))
        {
            return Target::Layer;
        }
        if bottom && (drawer_pos > 0. || shade_pos > 0.) {
            let shade = shade_pos > 0.;
            return Target::HomeEdge {
                shade,
                position: if shade { shade_pos } else { drawer_pos },
            };
        }
        if self.hit_light(p, frame)
            && frame.is_none_or(|f| {
                f.settings_light == self.light.settings_y
                    && (f.shade_position >= 0.99) == (self.shade.position >= 0.99)
            })
        {
            return Target::Light;
        }
        if self.top_shade_edge(p) || shade_pos > 0. {
            return Target::Shade(shade_pos);
        }
        if overview && !bottom && (modal || hit.is_some()) {
            let index = hit.and_then(|h| self.wm.index(h.task()));
            if !modal && index.is_none() {
                return Target::Blocked;
            }
            return Target::Card { hit, modal, index };
        }
        if drawer_pos > 0.
            || (!bottom && (home || (overview && (p[1] >= top || self.wm.lift.below_cards(p[1])))))
        {
            return Target::Launcher {
                position: drawer_pos,
                top,
            };
        }
        let client = self.over_app(p);
        if !bottom {
            if client {
                return Target::Client;
            }
            if self.settings_active() {
                return if recognition::at_edge(p) {
                    Target::SettingsEdge
                } else {
                    Target::Settings
                };
            }
        }
        let card = frame.and_then(|f| f.card_at(p));
        let index = card.and_then(|id| self.wm.index(id));
        if card.is_some() && index.is_none() {
            return Target::Blocked;
        }
        Target::Navigation {
            tap: client && !self.on_handle(p),
            binding: if frame.is_some() && overview {
                CardBinding::Displayed(index)
            } else {
                CardBinding::Automatic
            },
        }
    }
}
