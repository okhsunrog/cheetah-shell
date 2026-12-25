use super::{
    bluez::parse,
    model::{ADAPTER, Ask, BATTERY, Call, DEVICE, Failure, Input, Model, Properties, What},
    *,
};
use std::collections::BTreeMap;
use tokio::sync::oneshot;
use zbus::{
    Message,
    zvariant::{ObjectPath, OwnedValue, Value},
};

#[path = "fake.rs"]
mod fake;

const HCI: &str = "/org/bluez/hci0";

fn properties(list: &[(&str, Value<'_>)]) -> Properties {
    list.iter()
        .map(|(name, v)| ((*name).to_owned(), OwnedValue::try_from(v).unwrap()))
        .collect()
}

fn dev(name: &str) -> String {
    format!("{HCI}/dev_{name}")
}

/// The model with an adapter, and what it wants BlueZ to do.
struct Case(Model, Vec<Call>);

impl Case {
    fn new() -> Self {
        let adapter = properties(&[("Powered", true.into()), ("Alias", "Pixel".into())]);
        let mut case = Self(Model::default(), vec![]);
        case.tell(Input::Objects(BTreeMap::from([(
            HCI.to_owned(),
            [(ADAPTER.to_owned(), adapter)].into(),
        )])));
        case
    }
    fn tell(&mut self, input: Input) -> &mut Self {
        self.1 = self.0.handle(input);
        self
    }
    fn command(&mut self, command: Command) -> &mut Self {
        self.tell(Input::Command(command))
    }
    fn open(&mut self) -> &mut Self {
        self.command(Command::Look(Look::Page));
        self.finish(HCI, What::Discover(true), Ok(()))
    }
    fn finish(&mut self, path: &str, what: What, result: Result<(), Failure>) -> &mut Self {
        let path = path.to_owned();
        self.tell(Input::Done(Call { path, what }, result))
    }
    /// A device as a search finds it, with `name` as its name and path.
    fn found(&mut self, name: &str) -> String {
        let alias = if name.is_empty() { "AA-BB" } else { name };
        let mut device = properties(&[("Alias", alias.into()), ("RSSI", (-50i16).into())]);
        if !name.is_empty() {
            device.extend(properties(&[("Name", name.into())]));
        }
        self.tell(Input::Added(
            dev(name),
            [(DEVICE.to_owned(), device)].into(),
        ));
        dev(name)
    }
    fn change(&mut self, path: &str, list: &[(&str, Value<'_>)]) -> &mut Self {
        self.tell(Input::Changed {
            path: path.to_owned(),
            interface: if path == HCI { ADAPTER } else { DEVICE }.to_owned(),
            values: properties(list),
            dropped: vec![],
        })
    }
    fn ask(&mut self, path: &str, ask: Ask) -> oneshot::Receiver<String> {
        let (reply, answer) = oneshot::channel();
        self.tell(Input::Ask(path.to_owned(), ask, reply));
        answer
    }
    fn page(&self) -> Page {
        self.0.view().page.unwrap()
    }
    fn question(&self) -> Question {
        self.page().question.unwrap()
    }
    fn names(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }
    fn wants(&self, path: &str, what: What) -> bool {
        let path = path.to_owned();
        self.1.contains(&Call { path, what })
    }
}

fn refused(answer: &mut oneshot::Receiver<String>) -> bool {
    matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Closed))
}

#[test]
fn searches_only_while_the_powered_page_is_looked_at() {
    let mut c = Case::new();
    assert!(c.1.is_empty() && c.0.view().page.is_none());
    c.command(Command::Look(Look::Page));
    assert_eq!(
        c.1,
        [Call {
            path: HCI.into(),
            what: What::Discover(true)
        }]
    );
    // Gone before the search has begun: it is stopped when it has.
    c.command(Command::Look(Look::Away));
    assert!(c.1.is_empty());
    c.finish(HCI, What::Discover(true), Ok(()));
    assert!(c.wants(HCI, What::Discover(false)));
    c.finish(HCI, What::Discover(false), Ok(()));
    c.open();
    assert!(c.page().searching);
    c.command(Command::Look(Look::Device));
    assert!(c.wants(HCI, What::Discover(false)));
    c.finish(HCI, What::Discover(false), Ok(()));
    c.command(Command::Look(Look::Page));
    assert!(c.wants(HCI, What::Discover(true)));
    // A refusal is not repeated until the page is opened again.
    let no = Failure::new("org.bluez.Error.NotReady", "");
    assert!(c.finish(HCI, What::Discover(true), Err(no)).1.is_empty());
    // It may have begun all the same, after a reply that came too late.
    c.command(Command::Look(Look::Away));
    assert!(c.wants(HCI, What::Discover(false)));
    c.finish(HCI, What::Discover(false), Err(no));
    c.command(Command::Look(Look::Page));
    assert!(c.wants(HCI, What::Discover(true)));
}

#[test]
fn the_switch_shows_what_it_waits_for() {
    let mut c = Case::new();
    c.open().command(Command::Switch);
    assert!(c.wants(HCI, What::Power(false)));
    assert_eq!(c.0.view().power, BluetoothPower::TurningOff);
    assert!(c.command(Command::Switch).1.is_empty());
    c.change(HCI, &[("Powered", false.into())]);
    assert_eq!(c.0.view().power, BluetoothPower::Off);
    c.finish(HCI, What::Power(false), Ok(()));
    c.finish(HCI, What::Discover(false), Ok(()))
        .command(Command::Switch);
    assert_eq!(c.0.view().power, BluetoothPower::TurningOn);
    let blocked = Failure::new("org.bluez.Error.Blocked", "Blocked through rfkill");
    c.finish(HCI, What::Power(true), Err(blocked));
    assert_eq!(c.0.view().power, BluetoothPower::Off);
    assert_eq!(c.page().trouble.unwrap().fault, BluetoothFault::Blocked);
}

#[test]
fn found_devices_keep_their_places() {
    let mut c = Case::new();
    c.open();
    for name in ["Zed", "", "Alpha", "Mid"] {
        c.found(name);
    }
    assert_eq!(Case::names(&c.page().found), ["Zed", "Alpha", "Mid"]);
    // One that has gone stays, and is not there twice when it is back.
    c.tell(Input::Removed(dev("Alpha"), vec![DEVICE.into()]));
    assert_eq!(c.page().found[1].state, BluetoothState::Away);
    assert_eq!(c.page().found[1].name, "Alpha");
    assert!(c.command(Command::Pair(dev("Alpha"))).1.is_empty());
    c.found("Alpha");
    c.found("Beta");
    assert_eq!(
        Case::names(&c.page().found),
        ["Zed", "Alpha", "Mid", "Beta"]
    );
    assert_eq!(c.page().found[1].state, BluetoothState::Idle);
    // The name comes later than the device.
    c.change(
        &dev(""),
        &[("Name", "Late".into()), ("Alias", "Late".into())],
    );
    assert_eq!(Case::names(&c.page().found).last(), Some(&"Late"));
    c.change(&dev("Zed"), &[("Paired", true.into())]);
    assert_eq!(Case::names(&c.page().mine), ["Zed"]);
    assert_eq!(c.page().found.len(), 4);
    // The page starts anew.
    c.tell(Input::Removed(dev("Mid"), vec![DEVICE.into()]));
    c.command(Command::Look(Look::Away))
        .command(Command::Look(Look::Page));
    assert!(!Case::names(&c.page().found).contains(&"Mid"));
}

#[test]
fn the_tile_knows_the_connected_devices_without_the_page() {
    let mut c = Case::new();
    let path = c.found("Buds");
    c.change(&path, &[("Connected", true.into())]);
    assert!(c.0.view().connected.is_empty(), "a stranger does not count");
    c.change(&path, &[("Paired", true.into())]);
    assert_eq!(c.0.view().connected, ["Buds"]);
    let battery = [(
        BATTERY.to_owned(),
        properties(&[("Percentage", 80u8.into())]),
    )];
    let before = c.0.view();
    c.tell(Input::Added(path.clone(), battery.into()));
    c.change(&path, &[("RSSI", (-40i16).into())]);
    assert_eq!(c.0.view(), before, "nothing to wake the shell for");
    c.open();
    assert_eq!(c.page().mine[0].battery, Some(80));
    c.change(&path, &[("Connected", false.into())]);
    assert_eq!(c.page().mine[0].battery, None);
    assert!(c.0.view().connected.is_empty());
}

#[test]
fn nothing_is_accepted_while_nobody_looks() {
    let mut c = Case::new();
    let path = c.found("Laptop");
    for ask in [
        Ask::Compare(1),
        Ask::Pair,
        Ask::Service,
        Ask::Number,
        Ask::Pin,
    ] {
        assert!(refused(&mut c.ask(&path, ask)));
    }
    c.open();
    assert_eq!(c.page().question, None);
    // The cover comes while the question is up.
    let mut answer = c.ask(&path, Ask::Compare(42));
    let question = c.question();
    assert_eq!(
        (question.ask, question.code.as_str()),
        (BluetoothAsk::Compare, "000042")
    );
    assert!(!refused(&mut answer));
    assert!(refused(&mut c.ask(&path, Ask::Pair)), "one at a time");
    c.command(Command::Look(Look::Away));
    assert!(refused(&mut answer));
    c.command(Command::Answer(question.id, Some(String::new())));
    c.command(Command::Look(Look::Page));
    assert_eq!(c.page().question, None);
}

#[test]
fn a_yes_is_for_the_question_on_the_screen() {
    let mut c = Case::new();
    let path = c.found("Laptop");
    c.open();
    let mut first = c.ask(&path, Ask::Compare(1));
    let old = c.question().id;
    // BlueZ gave it up, and asks again.
    c.tell(Input::Withdrawn);
    assert!(refused(&mut first));
    let mut second = c.ask(&path, Ask::Compare(2));
    c.command(Command::Answer(old, Some(String::new())));
    assert!(matches!(
        second.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    let id = c.question().id;
    c.command(Command::Answer(id, Some(String::new())));
    assert_eq!(second.try_recv().as_deref(), Ok(""));
    // The device has been accepted: it may use its services at once, and is trusted.
    assert_eq!(c.ask(&path, Ask::Service).try_recv().as_deref(), Ok(""));
    c.change(&path, &[("Paired", true.into())]);
    assert!(c.wants(&path, What::Trust(true)));
    // That ends with the link.
    c.change(&path, &[("Connected", false.into())]);
    let mut service = c.ask(&path, Ask::Service);
    assert!(c.page().question.is_some());
    let id = c.question().id;
    c.command(Command::Answer(id, None));
    assert!(refused(&mut service));
}

#[test]
fn letting_a_device_in_once_does_not_trust_it() {
    let mut c = Case::new();
    let path = c.found("Buds");
    c.change(
        &path,
        &[("Paired", true.into()), ("Connected", true.into())],
    );
    c.open();
    let mut service = c.ask(&path, Ask::Service);
    let id = c.question().id;
    c.command(Command::Answer(id, Some(String::new())));
    assert!(service.try_recv().is_ok());
    c.change(&path, &[("Connected", true.into())]);
    assert!(!c.wants(&path, What::Trust(true)));
}

#[test]
fn pairing_leads_to_a_trusted_connection() {
    let mut c = Case::new();
    c.open();
    let path = c.found("Buds");
    c.command(Command::Pair(path.clone()));
    assert!(c.wants(&path, What::Pair));
    assert_eq!(c.page().found[0].state, BluetoothState::Pairing);
    assert!(c.command(Command::Pair(path.clone())).1.is_empty());
    c.change(
        &path,
        &[("Connected", true.into()), ("Paired", true.into())],
    );
    assert!(!c.wants(&path, What::Trust(true)), "the reply does it");
    c.finish(&path, What::Pair, Ok(()));
    assert!(c.wants(&path, What::Trust(true)) && c.wants(&path, What::Connect));
    assert_eq!(c.page().mine[0].state, BluetoothState::Connecting);
    // A phone has nothing to connect. It is paired all the same.
    let nothing = Failure::new("org.bluez.Error.BREDR.ProfileUnavailable", "");
    c.finish(&path, What::Connect, Err(nothing));
    assert_eq!(c.page().trouble, None);
    // Asked for by hand, that is worth a word.
    c.command(Command::Disconnect(path.clone()));
    c.finish(&path, What::Disconnect, Ok(()));
    c.command(Command::Connect(path.clone()));
    c.finish(&path, What::Connect, Err(nothing));
    let trouble = c.page().trouble.unwrap();
    assert_eq!(
        (trouble.fault, trouble.name.as_str()),
        (BluetoothFault::Useless, "Buds")
    );
    assert_eq!(c.command(Command::Connect(path)).page().trouble, None);
}

#[test]
fn a_pairing_that_was_given_up_is_not_trusted() {
    let mut c = Case::new();
    c.open();
    let path = c.found("Buds");
    c.command(Command::Pair(path.clone()));
    c.command(Command::Stop(path.clone()));
    assert!(c.wants(&path, What::CancelPairing));
    // It was complete already.
    c.change(&path, &[("Paired", true.into())]);
    assert!(c.finish(&path, What::Pair, Ok(())).1.is_empty());
    assert_eq!(c.page().mine[0].state, BluetoothState::Idle);
}

#[test]
fn a_shown_code_leaves_when_it_has_served() {
    let code = |c: &Case| c.page().question.map(|q| (q.code, q.typed));
    for end in 0..4 {
        let mut c = Case::new();
        c.open();
        let path = c.found("Keys");
        c.command(Command::Pair(path.clone()));
        for typed in [0, 3] {
            c.tell(Input::Show(path.clone(), "012345".into(), typed));
            assert_eq!(code(&c), Some(("012345".into(), typed)));
        }
        let wrong = Failure::new("org.bluez.Error.AuthenticationFailed", "");
        match end {
            0 => c.change(&path, &[("Paired", true.into())]),
            1 => c.finish(&path, What::Pair, Err(wrong)),
            2 => c.tell(Input::Removed(path.clone(), vec![DEVICE.into()])),
            _ => {
                let id = c.question().id;
                c.command(Command::Answer(id, None));
                assert!(c.wants(&path, What::CancelPairing));
                // The user knows why.
                c.finish(&path, What::Pair, Err(wrong));
                assert_eq!(c.page().trouble, None);
                &mut c
            }
        };
        assert_eq!(code(&c), None, "{end}");
    }
}

#[test]
fn giving_up_is_no_failure() {
    let mut c = Case::new();
    c.open();
    let path = c.found("Buds");
    let ended = Failure::new("org.bluez.Error.Failed", "br-connection-page-timeout");
    for quiet in [true, false] {
        c.command(Command::Connect(path.clone()));
        if quiet {
            c.command(Command::Stop(path.clone()));
            assert!(c.wants(&path, What::Disconnect));
        }
        c.finish(&path, What::Connect, Err(ended));
        assert_eq!(c.page().trouble.is_none(), quiet);
        assert_eq!(c.page().found[0].state, BluetoothState::Idle);
    }
}

#[test]
fn a_new_bluez_starts_from_nothing() {
    let mut c = Case::new();
    let path = c.found("Buds");
    c.open().command(Command::Connect(path.clone()));
    let mut answer = c.ask(&path, Ask::Pair);
    c.tell(Input::Gone);
    assert!(refused(&mut answer));
    assert_eq!(c.0.view(), View::default());
    // Its calls end without news.
    c.finish(
        &path,
        What::Connect,
        Err(Failure::new("org.freedesktop.DBus.Error.NoReply", "")),
    );
    let adapter = [(ADAPTER.to_owned(), properties(&[("Powered", true.into())]))];
    c.tell(Input::Added(HCI.into(), adapter.into()));
    assert!(c.wants(HCI, What::Discover(true)), "the page is still open");
    assert_eq!(c.page().trouble, None);
}

#[test]
fn errors_become_reasons() {
    use BluetoothFault as F;
    let failed = "org.bluez.Error.Failed";
    for (name, message, fault) in [
        ("org.bluez.Error.AuthenticationFailed", "", F::Wrong),
        ("org.bluez.Error.AuthenticationTimeout", "", F::Late),
        (
            "org.bluez.Error.ConnectionAttemptFailed",
            "Page Timeout",
            F::Silent,
        ),
        (failed, "br-connection-page-timeout", F::Silent),
        (failed, "le-connection-abort-by-local", F::Silent),
        (failed, "br-connection-refused", F::Refused),
        (failed, "le-connection-key-missing", F::Forgotten),
        (failed, "Input/output error", F::Other),
        ("org.freedesktop.DBus.Error.UnknownObject", "", F::Other),
    ] {
        assert_eq!(
            Failure::new(name, message),
            Failure::Fault(fault),
            "{name} {message}"
        );
    }
    assert_eq!(
        Failure::new("org.bluez.Error.AlreadyConnected", ""),
        Failure::Nothing
    );
    assert_eq!(
        Failure::new(failed, "br-connection-canceled"),
        Failure::Canceled
    );
}

#[test]
fn names_of_strangers_cannot_disturb_the_page() {
    let mut c = Case::new();
    c.open();
    c.found("Ev\u{202e}il\nname");
    c.found("\u{200f} ");
    c.found(&"x".repeat(300));
    let found = c.page().found;
    assert_eq!(found[0].name, "Evil name");
    assert_eq!((found.len(), found[1].name.len()), (2, 60));
}

fn signal<B>(path: &str, interface: &str, member: &str, body: &B) -> Option<Input>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let message = Message::signal(path, interface, member).unwrap();
    parse(&message.build(body).unwrap())
}

#[test]
fn reads_the_signals_of_bluez() {
    let objects = "org.freedesktop.DBus.ObjectManager";
    let path = dev("X");
    let object = ObjectPath::try_from(path.as_str()).unwrap();
    let device = properties(&[("Alias", "X".into()), ("Paired", true.into())]);
    let all = BTreeMap::from([(DEVICE, &device), ("org.bluez.MediaControl1", &device)]);
    let Some(Input::Added(at, known)) = signal("/", objects, "InterfacesAdded", &(&object, all))
    else {
        panic!("not read");
    };
    assert_eq!((at.as_str(), known.len()), (path.as_str(), 1));
    assert_eq!(known[DEVICE], device);
    let other = BTreeMap::from([("org.bluez.MediaPlayer1", &device)]);
    assert!(signal("/", objects, "InterfacesAdded", &(&object, other)).is_none());
    let Some(Input::Removed(at, names)) = signal(
        "/",
        objects,
        "InterfacesRemoved",
        &(&object, vec![DEVICE, BATTERY]),
    ) else {
        panic!("not read");
    };
    assert_eq!(
        (at, names),
        (path.clone(), vec![DEVICE.to_owned(), BATTERY.to_owned()])
    );
    let changed = (DEVICE, &device, vec!["RSSI"]);
    let Some(Input::Changed {
        path: at,
        interface,
        values,
        dropped,
    }) = signal(
        &path,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &changed,
    )
    else {
        panic!("not read");
    };
    assert_eq!((at, interface.as_str(), values), (path, DEVICE, device));
    assert_eq!(dropped, ["RSSI"]);
    // A body of another shape is left alone.
    assert!(signal("/", objects, "InterfacesAdded", &("x", 1)).is_none());
}

#[test]
fn a_change_of_one_row_leaves_the_others_to_the_finger() {
    let row = |name: &str, state| Row {
        key: dev(name),
        name: name.into(),
        address: String::new(),
        kind: BluetoothKind::Other,
        state,
        battery: None,
        trusted: false,
    };
    let model = VecModel::default();
    sync(
        &model,
        &[
            row("a", BluetoothState::Idle),
            row("b", BluetoothState::Idle),
        ],
    );
    let rows = [
        row("a", BluetoothState::Idle),
        row("b", BluetoothState::Pairing),
        row("c", BluetoothState::Idle),
    ];
    sync(&model, &rows);
    let names: Vec<_> = model
        .iter()
        .map(|d| (d.name.to_string(), d.state))
        .collect();
    assert_eq!(names, rows.map(|r| (r.name, r.state)));
    sync(&model, &[]);
    assert_eq!(model.row_count(), 0);
}

#[test]
fn a_question_takes_no_yes_in_its_first_moment() {
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let (_outbox, views) = std::sync::mpsc::channel();
    let mut controller = Controller {
        link: Some(Link { commands, views }),
        asked: Some((7, Instant::now())),
        ..Default::default()
    };
    let (yes, no) = (
        Command::Answer(7, Some(String::new())),
        Command::Answer(7, None),
    );
    controller.act(yes.clone());
    controller.act(no.clone());
    assert_eq!(sent.try_recv(), Ok(no));
    controller.asked = Some((7, Instant::now() - READ));
    controller.act(yes.clone());
    assert_eq!(sent.try_recv(), Ok(yes.clone()));
    controller.asked = None;
    controller.act(yes);
    assert!(sent.try_recv().is_err());
}

/// The whole way over D-Bus, with everything that waits for a person.
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires an isolated session and system bus"]
async fn private_bluez_pairs_connects_and_asks() -> anyhow::Result<()> {
    let bluez = fake::serve().await?;
    let (commands, inbox) = tokio::sync::mpsc::unbounded_channel();
    let (outbox, mut views) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(bluez::follow(inbox, move |view| {
        let _ = outbox.send(view);
    }));
    let mut until = async |what: &str, good: &dyn Fn(&View) -> bool| -> View {
        let wait = async {
            loop {
                let view = views.recv().await.expect("the service has ended");
                if good(&view) {
                    return view;
                }
            }
        };
        let limit = Duration::from_secs(5);
        tokio::time::timeout(limit, wait).await.expect(what)
    };
    let ask = async |device: &str, method: &str| -> anyhow::Result<String> {
        let caller = zbus::Connection::system().await?;
        let interface = Some("org.cheetah.FakeBluez1");
        let body = (format!("dev_{device}"), method);
        let reply = caller
            .call_method(Some("org.bluez"), "/org/bluez", interface, "Ask", &body)
            .await?;
        Ok(reply.body().deserialize()?)
    };
    let find = |view: &View, name: &str| {
        let page = view.page.as_ref()?;
        let mut rows = page.mine.iter().chain(&page.found);
        rows.find(|r| r.name == name).cloned()
    };

    let view = until("the adapter", &|v| v.power == BluetoothPower::On).await;
    assert!(view.page.is_none());
    let headset = "00_00_00_00_00_01";
    assert!(
        ask(headset, "RequestConfirmation")
            .await?
            .contains("Rejected")
    );

    commands.send(Command::Look(Look::Page))?;
    let view = until("a search", &|v| find(v, "Living room TV").is_some()).await;
    let page = view.page.as_ref().unwrap();
    assert_eq!(Case::names(&page.mine), ["MX Anywhere", "WH-1000XM5"]);
    assert_eq!(page.found[0].name, "Zed's laptop");
    assert_eq!(page.found.len(), 5, "one has no name");

    commands.send(Command::Connect(find(&view, "WH-1000XM5").unwrap().key))?;
    let battery = |v: &View| find(v, "WH-1000XM5")?.battery;
    until("a connection and a battery", &|v| {
        v.connected == ["WH-1000XM5"] && battery(v) == Some(80)
    })
    .await;

    let laptop = find(&view, "Zed's laptop").unwrap().key;
    commands.send(Command::Pair(laptop.clone()))?;
    let asked = |v: &View| v.page.as_ref().unwrap().question.clone();
    let question = asked(&until("the number", &|v| asked(v).is_some()).await).unwrap();
    assert_eq!(question.code, "000042");
    commands.send(Command::Answer(question.id, Some(String::new())))?;
    until("trust", &|v| {
        find(v, "Zed's laptop").is_some_and(|r| r.trusted && r.state == BluetoothState::Connected)
    })
    .await;

    let kit = find(&view, "Car kit").unwrap().key;
    commands.send(Command::Pair(kit))?;
    let question = asked(&until("the PIN", &|v| asked(v).is_some()).await).unwrap();
    commands.send(Command::Answer(question.id, Some("1234".into())))?;
    let wrong = |v: &View| v.page.as_ref().unwrap().trouble.clone();
    let trouble = wrong(&until("the wrong PIN", &|v| wrong(v).is_some()).await).unwrap();
    assert_eq!(
        (trouble.fault, trouble.name.as_str()),
        (BluetoothFault::Wrong, "Car kit")
    );

    commands.send(Command::Rename(laptop.clone(), "Desk".into()))?;
    until("a new name", &|v| find(v, "Desk").is_some()).await;
    commands.send(Command::Forget(laptop))?;
    until("one less", &|v| {
        find(v, "Desk").is_none_or(|r| r.state == BluetoothState::Away)
    })
    .await;

    // BlueZ is restarted.
    bluez.close().await?;
    until("no adapter", &|v| v.power == BluetoothPower::Missing).await;
    let _bluez = fake::serve().await?;
    until("a new search", &|v| {
        v.page.as_ref().is_some_and(|p| p.searching)
    })
    .await;
    drop(commands);
    tokio::time::timeout(Duration::from_secs(3), task).await??;
    Ok(())
}
