//! Resolve a press against the displayed scene before starting any interaction.
//! Both pointer and touch use this priority order. A stale hit must not fall
//! through to an application underneath the old surface.
use super::ShellState;
use std::time::Instant;

pub(super) enum CardBinding {
    Automatic,
    Displayed(Option<usize>),
}

pub(super) enum Target {
    Blocked,
    /// A row of the power menu, or the dimmed scene around it.
    Power(Option<crate::power_menu::Choice>),
    Audio {
        mute: bool,
    },
    Cover,
    Pad(crate::pin::Key),
    /// A button of the player on the cover.
    Media(crate::media::Press),
    Banner(crate::system::Banner, bool),
    DismissOpening,
    SideBar,
    HomeEdge {
        shade: bool,
        position: f64,
        /// The button of the on-screen keyboard under the finger.
        keys: Option<crate::osk::Request>,
    },
    Light,
    /// The line of the player on the shade, and whose it is.
    Seek(u64),
    Shade(f64),
    Notices(
        Option<crate::notifications::list::Spot>,
        crate::notifications::Revision,
    ),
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
    Layer {
        keyboard: bool,
    },
    Navigation {
        tap: bool,
        keys: Option<crate::osk::Request>,
        binding: CardBinding,
    },
}

impl Target {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Power(Some(_)) => "power-choice",
            Self::Power(None) => "power-menu",
            Self::Audio { mute: true } => "mute",
            Self::Audio { mute: false } => "volume",
            Self::Cover => "cover",
            Self::Pad(_) => "pin-key",
            Self::Media(_) => "media-key",
            Self::Banner(..) => "banner",
            Self::DismissOpening => "dismiss-opening",
            Self::SideBar => "side-bar",
            Self::HomeEdge { .. } => "home-edge",
            Self::Light => "brightness",
            Self::Seek(_) => "media-line",
            Self::Shade(_) => "shade",
            Self::Notices(..) => "notices",
            Self::Card { modal: true, .. } => "card-menu",
            Self::Card { .. } => "card",
            Self::Launcher { .. } => "launcher",
            Self::SettingsEdge => "settings-edge",
            Self::Settings => "settings",
            Self::Client => "client",
            Self::Layer { keyboard: true } => "keyboard",
            Self::Layer { .. } => "layer",
            Self::Navigation { tap: true, .. } => "navigation-tap",
            Self::Navigation { .. } => "navigation",
        }
    }
}

impl ShellState {
    fn cover_target(&self, p: [f64; 2], frame: Option<&crate::layout::ShellFrame>) -> Target {
        let key = frame.and_then(|f| f.pad.as_ref()?.hit(f.pixel(p)));
        match key.filter(|_| self.pin.open()) {
            Some(key) => Target::Pad(key),
            None => match self.media_hit(p, frame) {
                Some(press) => Target::Media(press),
                None => Target::Cover,
            },
        }
    }

    pub(super) fn press_target(&self, p: [f64; 2]) -> Target {
        self.press_target_in(p, self.shown().as_deref())
    }
    pub(super) fn press_target_in(
        &self,
        p: [f64; 2],
        shown: Option<&crate::snapshot::SceneSnapshot>,
    ) -> Target {
        if self.dark() || self.router.contact.is_some() {
            return Target::Blocked;
        }
        let frame = shown.and_then(|s| s.shell.as_ref());
        if (self.frames.is_some() && frame.is_none())
            || frame.is_some_and(|f| f.cover.is_some() && !self.covered())
        {
            return Target::Blocked;
        }
        use crate::{
            policy::{Plane, Scope},
            power_menu::Menu,
            system::Hit,
            wm::View,
        };
        let live = self.policy();
        let displayed = frame.map_or(live, |f| f.policy);
        let shade = frame.map_or(self.shade.position, |f| f.shade_position);
        let drawer = frame.map_or(self.drawer.position, |f| f.drawer_position);
        let cards = frame.map_or(&self.cards, |f| &f.cards);
        let overview = displayed.view() == Some(View::Overview)
            || (frame.is_none() && self.wm.lift.in_overview());
        let home = displayed.view() == Some(View::Home);
        let bottom = p[1] >= self.handle_top;
        let keys = frame.filter(|_| bottom).and_then(|f| f.keys_hit(p));
        // No window shows in the strip under the keyboard.
        let strip = bottom && frame.is_some_and(|f| f.keys.is_some_and(|k| k.strip.is_some()));
        let light = || {
            self.hit_light(p, frame)
                && frame.is_none_or(|f| {
                    f.settings_light == self.light.settings_y
                        && (f.shade_position >= 0.99) == (self.shade.position >= 0.99)
                })
        };
        let line = || {
            let media = frame.map_or(Some(self.media), |f| f.media_line)?;
            let point = (p[0] * self.light.width, p[1] * self.height_dp);
            (self.media.shown
                && self.media.can.seek
                && media.turn == self.media.turn
                && self.shade.position >= 0.99
                && media.line.contains(point))
            .then_some(media.turn)
        };
        let shade_target = || {
            let (x, y) = self.list.point(p);
            if shade < 0.99 || !self.list.contains(x, y) {
                return Target::Shade(shade);
            }
            match frame {
                Some(f) => Target::Notices(f.list.hit(x, y), f.notices),
                None => {
                    let shown = self.list.sample(i32::MAX, Instant::now());
                    Target::Notices(shown.hit(x, y), self.notices.revision)
                }
            }
        };
        let navigation = || {
            let card = frame.and_then(|f| f.card_at(p));
            let index = card.and_then(|id| self.wm.index(id));
            if card.is_some() && index.is_none() {
                return Target::Blocked;
            }
            Target::Navigation {
                tap: self.over_app_in(p, shown) && !self.on_handle(p) && !strip,
                keys,
                binding: if frame.is_some() && overview {
                    CardBinding::Displayed(index)
                } else {
                    CardBinding::Automatic
                },
            }
        };
        for plane in displayed.planes().iter().rev() {
            match plane {
                Plane::System => {
                    match (live.scope(), self.system_hit(p, frame)) {
                        (Scope::Dark | Scope::Lock, _) => return Target::Blocked,
                        (_, Some(Hit::Volume { mute })) => {
                            return if self.overlays.volume_until.is_some() {
                                Target::Audio { mute }
                            } else {
                                Target::Blocked
                            };
                        }
                        (Scope::Power(Menu::Ready), Some(Hit::Power(Menu::Ready, choice))) => {
                            return Target::Power(choice);
                        }
                        (Scope::Power(_), _) | (_, Some(Hit::Power(..))) => return Target::Blocked,
                        (Scope::Cover, _) => return self.cover_target(p, frame),
                        (_, Some(Hit::Banner(banner, close))) => {
                            return if self.notices.contains(banner) {
                                Target::Banner(banner, close)
                            } else {
                                Target::Blocked
                            };
                        }
                        (_, None) => {}
                    }
                    // A newer state may revoke an old target but cannot lend
                    // its geometry to a frame that hasn't been displayed.
                    if self.opening.as_ref().is_some_and(|o| o.waiting()) {
                        return Target::DismissOpening;
                    }
                    if frame.is_some_and(|f| {
                        f.opening.is_some()
                            || displayed.view() != live.view()
                            || f.cards.selected != self.cards.selected
                    }) || (shade == 0. && self.shade.engaged())
                        || (drawer == 0. && self.drawer.engaged())
                    {
                        return Target::Blocked;
                    }
                }
                Plane::Cover => return self.cover_target(p, frame),
                Plane::Navigation => {
                    if bottom && (drawer > 0. || shade > 0.) {
                        return Target::HomeEdge {
                            shade: shade > 0.,
                            position: if shade > 0. { shade } else { drawer },
                            keys,
                        };
                    }
                    if self.on_handle(p) || strip {
                        return navigation();
                    }
                }
                Plane::Status => {
                    if self.side_status && !self.fullscreen(frame) && !(0. ..=1.).contains(&p[0]) {
                        return Target::SideBar;
                    }
                    if self.top_shade_edge(p, frame) {
                        return shade_target();
                    }
                }
                Plane::Shade => {
                    if shade > 0. {
                        return if light() {
                            Target::Light
                        } else if let Some(turn) = line() {
                            Target::Seek(turn)
                        } else {
                            shade_target()
                        };
                    }
                }
                Plane::Opening => {}
                Plane::UpperLayers => {
                    if live.accepts_layers()
                        && let (Some(shown), Some(frame)) = (shown, frame)
                        && let Some(keyboard) = shown.upper_layer_at(frame.pixel(p))
                    {
                        return Target::Layer { keyboard };
                    }
                }
                Plane::Drawer => {
                    let travel = 1. - self.wm.lift.sheet_fraction();
                    let top = frame.map_or(travel * (1. - drawer), |f| f.drawer_top());
                    if drawer > 0.
                        || (!bottom
                            && (home
                                || (overview
                                    && cards.selected.is_none()
                                    && cards.hit(p).is_none()
                                    && (p[1] >= top || self.wm.lift.below_cards(p[1])))))
                    {
                        return Target::Launcher {
                            position: drawer,
                            top,
                        };
                    }
                }
                Plane::Cards => {
                    let hit = cards.hit(p);
                    let modal = cards.selected.is_some();
                    if overview && !bottom && (modal || hit.is_some()) {
                        let index = hit.and_then(|h| self.wm.index(h.task()));
                        if !modal && index.is_none() {
                            return Target::Blocked;
                        }
                        return Target::Card { hit, modal, index };
                    }
                }
                Plane::Settings => {
                    if self.settings_active() {
                        if light() {
                            return Target::Light;
                        }
                        if !bottom {
                            return if self.router.back.extent.at_edge(p) {
                                Target::SettingsEdge
                            } else {
                                Target::Settings
                            };
                        }
                    }
                }
                Plane::Applications => {
                    if !bottom && self.over_app_in(p, shown) {
                        return Target::Client;
                    }
                }
                Plane::LowerLayers => {}
                Plane::Background => return navigation(),
            }
        }
        Target::Blocked
    }
}
