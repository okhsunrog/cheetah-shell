use super::*;
use crate::panel::{Panel, Rotation};

fn dict(entries: Vec<(&str, Value<'static>)>) -> Dict {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.try_into().unwrap()))
        .collect()
}

fn seconds(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

fn player(name: &str, status: &str) -> Player {
    let properties = dict(vec![("PlaybackStatus", Value::from(status.to_owned()))]);
    Player::parse(name, &Dict::new(), &properties, Instant::now())
}

#[test]
fn the_one_that_plays_is_shown_else_the_one_that_played_last() {
    let mut players = Players::default();
    let best = |players: &Players| players.best().map(|p| p.name.clone());
    assert_eq!(best(&players), None);
    players.set(player("a", "Paused"));
    players.set(player("b", "Stopped"));
    assert_eq!(best(&players).unwrap(), "a");
    players.set(player("b", "Playing"));
    assert_eq!(best(&players).unwrap(), "b");
    // Both play: the later start is what the user wants.
    players.set(player("a", "Playing"));
    assert_eq!(best(&players).unwrap(), "a");
    // News of a player that goes on is no start.
    players.set(player("b", "Playing"));
    assert_eq!(best(&players).unwrap(), "a");
    players.set(player("a", "Paused"));
    assert_eq!(best(&players).unwrap(), "b");
    players.set(player("b", "Paused"));
    assert_eq!(best(&players).unwrap(), "a");
    // A stopped one has nothing to show.
    players.set(player("a", "Stopped"));
    assert_eq!(best(&players).unwrap(), "b");
    players.remove("b");
    assert_eq!(best(&players).unwrap(), "a");
}

#[test]
fn a_position_goes_on_from_where_it_was_read() {
    let now = Instant::now();
    let length = Some(seconds(100.));
    let position = |at: f64, rate| Position {
        at: seconds(at),
        rate,
        since: now,
    };
    let later = |s: f64| now + seconds(s);
    assert_eq!(position(10., 1.).at(later(5.), length), seconds(15.));
    assert_eq!(position(10., 1.5).at(later(4.), length), seconds(16.));
    assert_eq!(position(10., 0.).at(later(5.), length), seconds(10.));
    assert_eq!(position(10., -1.).at(later(15.), length), Duration::ZERO);
    assert_eq!(position(98., 1.).at(later(5.), length), seconds(100.));
    assert_eq!(position(98., 1.).at(later(5.), None), seconds(103.));
    // The clock of the answer may be ahead of a frame.
    assert_eq!(position(10., 1.).at(now, length), seconds(10.));

    let wait = |p: Position, s| p.next_second(later(s), length).map(|t| t.as_millis());
    assert_eq!(wait(position(10.25, 1.), 0.), Some(750));
    assert_eq!(wait(position(10., 2.), 0.25), Some(250));
    assert_eq!(wait(position(10., 1.), 95.), None);
    assert_eq!(wait(position(10., 0.), 0.), None);
}

#[test]
fn metadata_comes_in_every_type_that_players_send() {
    let names = vec!["One".to_owned(), "Two".to_owned()];
    let path = zbus::zvariant::ObjectPath::try_from("/track/7").unwrap();
    let track = Track::parse(&dict(vec![
        ("mpris:trackid", Value::from(path)),
        ("xesam:title", Value::from(" Song \n".to_owned())),
        ("xesam:artist", Value::from(names)),
        ("mpris:length", Value::from(215_000_000_i64)),
        ("mpris:artUrl", Value::from("file:///a.png".to_owned())),
    ]));
    assert_eq!(track.id.as_ref().unwrap().as_str(), "/track/7");
    assert_eq!((&*track.title, &*track.artist), ("Song", "One, Two"));
    assert_eq!(track.length, Some(seconds(215.)));
    assert_eq!(track.art, "file:///a.png");

    let odd = Track::parse(&dict(vec![
        ("mpris:trackid", Value::from("/track/8".to_owned())),
        ("xesam:artist", Value::from("Alone".to_owned())),
        ("mpris:length", Value::from(1_500_000_u64)),
        ("xesam:title", Value::from(5_i32)),
    ]));
    assert_eq!(odd.id.unwrap().as_str(), "/track/8");
    assert_eq!((&*odd.title, &*odd.artist), ("", "Alone"));
    assert_eq!(odd.length, Some(seconds(1.5)));

    let stream = |length: Value<'static>| {
        let id = "/org/mpris/MediaPlayer2/TrackList/NoTrack".to_owned();
        Track::parse(&dict(vec![
            ("mpris:trackid", Value::from(id)),
            ("mpris:length", length),
        ]))
    };
    for length in [
        Value::from(0_i64),
        Value::from(-1_i64),
        Value::from(i64::MAX),
        Value::from(u64::MAX),
        Value::from("long".to_owned()),
    ] {
        let track = stream(length);
        assert_eq!((track.length, track.id), (None, None));
    }
    assert_eq!(Track::parse(&Dict::new()), Track::default());
}

#[test]
fn a_player_can_only_what_it_says() {
    let now = Instant::now();
    let metadata = HashMap::from([("mpris:length", Value::from(60_000_000_i64))]);
    let all = |control: bool, metadata: Value<'static>| {
        let yes = || Value::from(true);
        dict(vec![
            ("PlaybackStatus", Value::from("Playing".to_owned())),
            ("Rate", Value::from(1.5)),
            ("Position", Value::from(20_000_000_i64)),
            ("Metadata", metadata),
            ("CanControl", Value::from(control)),
            ("CanGoNext", yes()),
            ("CanSeek", yes()),
            ("CanPause", yes()),
        ])
    };
    let root = dict(vec![
        ("Identity", Value::from("Music".to_owned())),
        ("DesktopEntry", Value::from("org.example.Music".to_owned())),
    ]);
    let read = |properties: Dict| Player::parse("p", &root, &properties, now);
    let player = read(all(true, Value::from(metadata.clone())));
    assert_eq!(
        player.can,
        Can {
            toggle: true,
            previous: false,
            next: true,
            seek: true,
        }
    );
    assert_eq!(player.position(now + seconds(2.)), seconds(23.));
    assert_eq!(player.identity, "Music");
    assert_eq!(player.desktop, "org.example.Music");
    // Nothing to go to without a length, nothing at all without control.
    let none = Value::from(HashMap::<String, Value<'_>>::new());
    assert!(!read(all(true, none)).can.seek);
    assert_eq!(read(all(false, Value::from(metadata))).can, Can::default());
}

#[test]
fn a_held_line_shows_the_place_under_the_finger() {
    let now = Instant::now();
    let mut player = player("a", "Playing");
    assert_eq!(Progress::new(&player, None, now), Progress::default());
    player.track.length = Some(seconds(3725.));
    player.position.at = seconds(65.);
    player.position.since = now;
    let line = Progress::new(&player, None, now);
    assert_eq!((&*line.position, &*line.length), ("1:05", "1:02:05"));
    assert!(!line.held);
    let line = Progress::new(&player, Some(0.5), now);
    assert_eq!(
        (&*line.position, line.part, line.held),
        ("31:02", 0.5, true)
    );
}

#[test]
fn buttons_on_the_cover_are_where_they_are_painted_and_name_their_player() {
    for (size, rotation) in [
        ((1440, 3120), Rotation::Upright),
        ((1080, 2340), Rotation::Upright),
        ((3120, 1440), Rotation::Right),
    ] {
        let panel = Panel::new(size.into(), rotation, false);
        let a = crate::shell_ui::Atlas::new(&panel);
        let mut model = Model {
            shown: true,
            can: Can {
                toggle: true,
                previous: false,
                next: true,
                seek: false,
            },
            turn: 3,
            ..Default::default()
        };
        let buttons = |model: &Model| Buttons::new(model, panel.app, (a.pw, a.ph), a.scale);
        let shown = buttons(&model).unwrap();
        let [previous, toggle, next] = shown.cells();
        for cell in shown.cells() {
            assert!(panel.app.contains_rect(cell));
            assert!(f64::from(cell.size.w.min(cell.size.h)) >= 47. * a.scale);
        }
        let middle = |r: Rect| {
            let at = |start: i32, size: i32| f64::from(start) + f64::from(size) / 2.;
            Point::from((at(r.loc.x, r.size.w), at(r.loc.y, r.size.h)))
        };
        assert_eq!(shown.hit(middle(previous)), None);
        let press = shown.hit(middle(toggle)).unwrap();
        assert_eq!(press.command, Command::Toggle);
        assert_eq!(shown.hit(middle(next)).unwrap().command, Command::Next);
        let title = (f64::from(previous.loc.x - 10), middle(previous).y).into();
        assert_eq!(shown.hit(title), None);
        // The card has another player since.
        assert!(model.accepts(press));
        model.turn += 1;
        assert!(!model.accepts(press));
        model.shown = false;
        assert!(buttons(&model).is_none());
    }
}

#[test]
fn headsets_send_a_key_for_each_wish_or_one_for_all() {
    use Command::*;
    for (code, command) in [
        (164, Some(Toggle)),
        (226, Some(Toggle)),
        (200, Some(Play)),
        (201, Some(Pause)),
        (163, Some(Next)),
        (165, Some(Previous)),
        (166, Some(Stop)),
        (28, None),
        (115, None),
    ] {
        assert_eq!(Command::from_key(code), command);
    }
}

#[test]
#[ignore = "uses a private session bus"]
fn players_are_followed_by_signals_and_get_their_commands() {
    use smithay::reexports::calloop::EventLoop;
    assert_eq!(
        std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref(),
        Ok("1")
    );
    let mut events = EventLoop::try_new().unwrap();
    let services = Services::new(&events.handle()).unwrap();
    let mut shell = ShellState::new(false);
    let bus = bus::Bus::start(&events.handle(), &services).unwrap();
    let (calls, log) = std::sync::mpsc::channel();
    let start = |name: &'static str| {
        let calls = calls.clone();
        let track = fake::Track {
            title: format!("Song of {name}"),
            artist: "Nobody".into(),
            length: seconds(200.),
            art: String::new(),
        };
        let connection = services.request(move |_| async move {
            let log = Box::new(move |call| drop(calls.send(format!("{name} {call}"))));
            fake::serve(name, track, log).await.unwrap()
        });
        connection.recv().unwrap()
    };
    let mut wait = |what: &str, right: &dyn Fn(&Player) -> bool| {
        let end = Instant::now() + seconds(5.);
        loop {
            if let Some(Some(player)) = bus.news()
                && right(&player)
            {
                return player;
            }
            assert!(Instant::now() < end, "{what}");
            events.dispatch(seconds(0.5), &mut shell).unwrap();
        }
    };
    bus.watch(true);
    let _one = start("one");
    let player = wait("a new player", &|p| p.playing());
    assert_eq!(player.track.title, "Song of one");
    assert_eq!((&*player.identity, player.can.seek), ("one", true));
    let two = start("two");
    wait("a later one", &|p| p.identity == "two" && p.playing());
    bus.send(None, Command::Toggle);
    wait("the other one", &|p| p.identity == "one" && p.playing());

    // Nobody looks, and the keys still find the one that plays.
    bus.watch(false);
    bus.send(None, Command::Pause);
    let called = |call: &str| assert_eq!(log.recv_timeout(seconds(5.)).unwrap(), call);
    called("two PlayPause");
    called("one Pause");
    bus.watch(true);
    let two_name = wait("both paused", &|p| p.identity == "two" && !p.playing()).name;
    bus.send(Some(two_name.clone()), Command::Seek(seconds(30.)));
    let player = wait("the new place", &|p| {
        p.position(Instant::now()) >= seconds(30.)
    });
    assert_eq!(player.position(Instant::now()), seconds(30.));
    called("two SetPosition /track/1 30000000");
    bus.send(Some(two_name), Command::Next);
    wait("the next track", &|p| p.track.title == "Song of two (2)");
    called("two Next");
    drop(two);
    wait("the one that is left", &|p| p.identity == "one");
}
