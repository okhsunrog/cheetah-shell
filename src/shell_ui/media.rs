//! What Slint shows of a media player.
use super::{MediaPlace, MediaProgress, MediaUi, MediaView, ShellUi, Tile};
use crate::media::{Place, Player, Progress};
use slint::{ComponentHandle, Image};

impl ShellUi {
    /// The name and the icon of the application that a player belongs to.
    fn player_app(&mut self, player: &Player) -> (String, Image) {
        let key = self.apps.resolve(&player.desktop);
        let key = key.or_else(|| self.apps.resolve(&player.identity));
        key.map_or_else(
            || (player.identity.clone(), Image::default()),
            |key| {
                let tile = self.tile(key.0);
                (tile.title.into(), tile.icon)
            },
        )
    }

    /// Whether the card shows no icon of the application though there is one.
    pub fn lacks_player_icon(&mut self, player: &Player) -> bool {
        !self.bar.global::<MediaUi>().get_view().has_icon
            && self.player_app(player).1.size().width > 0
    }

    pub fn show_player(
        &mut self,
        player: Option<&Player>,
        art: Option<&Image>,
        progress: &Progress,
    ) {
        let a = self.atlas;
        let place = Place::new(f64::from(a.pw) / a.scale, f64::from(a.ph) / a.scale);
        let view = player.map_or_else(MediaView::default, |player| {
            let (app, icon) = self.player_app(player);
            let track = &player.track;
            let title = if track.title.is_empty() {
                &app
            } else {
                &track.title
            };
            MediaView {
                shown: true,
                playing: player.playing(),
                title: title.into(),
                artist: track.artist.as_str().into(),
                has_icon: icon.size().width > 0,
                icon,
                has_art: art.is_some(),
                art: art.cloned().unwrap_or_default(),
                previous: player.can.previous,
                toggle: player.can.toggle,
                next: player.can.next,
                app: app.into(),
            }
        });
        let ui = self.bar.global::<MediaUi>();
        ui.set_view(view);
        ui.set_progress(MediaProgress {
            part: progress.part,
            position: progress.position.as_str().into(),
            length: progress.length.as_str().into(),
            held: progress.held,
            seek: player.is_some_and(|p| p.can.seek),
        });
        ui.set_cover(MediaPlace {
            left: place.left as f32,
            top: place.top as f32,
            width: place.width as f32,
            height: place.height as f32,
            key: place.key as f32,
        });
        self.tiles.invalidate(&[Tile::Shade]);
    }

    /// Where a finger takes the line of the card, in dp of the shade.
    pub fn media_line(&self) -> smithay::utils::Rectangle<f64, smithay::utils::Logical> {
        let bar = &self.bar;
        let dp = |x: f32, y: f32| (f64::from(x), f64::from(y));
        smithay::utils::Rectangle::new(
            dp(bar.get_media_x(), bar.get_media_y()).into(),
            dp(bar.get_media_width(), bar.get_media_height()).into(),
        )
    }
}
