//! A media player without sound, for the tests and for a look at the card.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, Value},
};

/// What it is asked to do.
pub type Log = Box<dyn Fn(String) + Send + Sync>;

pub struct Track {
    pub title: String,
    pub artist: String,
    pub length: Duration,
    pub art: String,
}

pub async fn serve(name: &str, track: Track, log: Log) -> zbus::Result<zbus::Connection> {
    let player = Player {
        track,
        number: 1,
        at: Duration::ZERO,
        since: Some(Instant::now()),
        log,
    };
    let path = "/org/mpris/MediaPlayer2";
    zbus::connection::Builder::session()?
        .name(format!("org.mpris.MediaPlayer2.{name}"))?
        .serve_at(path, Root(name.to_owned()))?
        .serve_at(path, player)?
        .build()
        .await
}

struct Root(String);

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> &str {
        &self.0
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        &self.0
    }
}

struct Player {
    track: Track,
    number: u32,
    at: Duration,
    /// Since when it plays.
    since: Option<Instant>,
    log: Log,
}

impl Player {
    fn now(&self) -> Duration {
        let played = self.since.map_or(Duration::ZERO, |t| t.elapsed());
        (self.at + played).min(self.track.length)
    }
    fn play(&mut self, on: bool) {
        self.at = self.now();
        self.since = on.then(Instant::now);
    }
    async fn turn(&mut self, by: i32, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        self.number = self.number.saturating_add_signed(by).max(1);
        self.at = Duration::ZERO;
        self.since = self.since.map(|_| Instant::now());
        self.metadata_changed(emitter).await
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn play_pause(&mut self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        (self.log)("PlayPause".into());
        self.play(self.since.is_none());
        let _ = self.playback_status_changed(&emitter).await;
    }
    #[zbus(name = "Play")]
    async fn start(&mut self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        (self.log)("Play".into());
        self.play(true);
        let _ = self.playback_status_changed(&emitter).await;
    }
    async fn pause(&mut self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        (self.log)("Pause".into());
        self.play(false);
        let _ = self.playback_status_changed(&emitter).await;
    }
    async fn next(&mut self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        (self.log)("Next".into());
        let _ = self.turn(1, &emitter).await;
    }
    async fn previous(&mut self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        (self.log)("Previous".into());
        let _ = self.turn(-1, &emitter).await;
    }
    async fn set_position(
        &mut self,
        track: ObjectPath<'_>,
        position: i64,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        (self.log)(format!("SetPosition {track} {position}"));
        self.at = Duration::from_micros(position.max(0) as u64);
        self.since = self.since.map(|_| Instant::now());
        let _ = Self::seeked(&emitter, position).await;
    }
    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        if self.since.is_some() {
            "Playing"
        } else {
            "Paused"
        }
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<&str, Value<'_>> {
        let track = ObjectPath::try_from(format!("/track/{}", self.number)).unwrap();
        HashMap::from([
            ("mpris:trackid", track.into()),
            (
                "xesam:title",
                if self.number == 1 {
                    self.track.title.clone()
                } else {
                    format!("{} ({})", self.track.title, self.number)
                }
                .into(),
            ),
            ("xesam:artist", vec![self.track.artist.clone()].into()),
            (
                "mpris:length",
                (self.track.length.as_micros() as i64).into(),
            ),
            ("mpris:artUrl", self.track.art.as_str().into()),
        ])
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.now().as_micros() as i64
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}
