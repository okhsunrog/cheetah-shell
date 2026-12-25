use super::*;
use std::sync::mpsc::{Sender, channel};
use zeroize::Zeroizing;

/// The service, played by hand. It hears of a dropped conversation.
struct Service {
    lines: Sender<Result<Line>>,
    stopped: tokio::sync::oneshot::Receiver<()>,
}

impl Service {
    fn say(&self, line: &str) {
        self.lines
            .send(serde_json::from_str(line).map_err(Into::into))
            .unwrap();
    }

    fn listens(&mut self) -> bool {
        use tokio::sync::oneshot::error::TryRecvError;
        self.stopped.try_recv() == Err(TryRecvError::Empty)
    }
}

fn finger() -> Finger {
    Finger {
        socket: Some("/unused".into()),
        ..Finger::default()
    }
}

/// One step that must send a request.
fn asked(finger: &mut Finger, look: bool) -> (String, Service) {
    let mut asked = None;
    finger.update(look, Instant::now(), |request| {
        let (tx, lines) = channel();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let sent = serde_json::to_string(&request).unwrap();
        asked = Some((sent, Service { lines: tx, stopped }));
        Talk { lines, _stop: stop }
    });
    asked.expect("a request")
}

fn step(finger: &mut Finger, look: bool) -> bool {
    finger.update(look, Instant::now(), |r| {
        panic!("{}", serde_json::to_string(&r).unwrap())
    })
}

#[test]
fn a_lit_cover_looks_and_the_right_finger_opens() {
    let mut finger = finger();
    assert!(!step(&mut finger, false));
    let (sent, service) = asked(&mut finger, true);
    assert_eq!(sent, r#"{"do":"look"}"#);
    // Nothing is promised before the sensor looks.
    assert_eq!(finger.view().mark, Mark::None);
    service.say(r#"{"finger":"wait","at":[717,2360,121]}"#);
    assert!(!step(&mut finger, true));
    assert_eq!(finger.view().mark, Mark::Waits);
    assert_eq!(finger.view().at, [717, 2360, 121]);
    for (line, mark) in [
        (r#"{"finger":"seen"}"#, Mark::Sees),
        (r#"{"finger":"again"}"#, Mark::Again),
        (r#"{"finger":"no"}"#, Mark::No),
    ] {
        service.say(line);
        assert!(!step(&mut finger, true));
        assert_eq!(finger.view().mark, mark);
    }
    assert_eq!((finger.rights, finger.refusals), (0, 1));
    service.say(r#"{"finger":"open"}"#);
    assert!(step(&mut finger, true));
    assert_eq!(finger.rights, 1);
}

#[test]
fn the_mark_forgets_a_touch_after_a_moment() {
    let mut finger = finger();
    let (_, service) = asked(&mut finger, true);
    service.say(r#"{"finger":"wait"}"#);
    service.say(r#"{"finger":"no"}"#);
    let now = Instant::now();
    let none = |_| unreachable!();
    finger.update(true, now, none);
    assert_eq!(finger.view().mark, Mark::No);
    assert_eq!(finger.timeout(now), Some(TELLS));
    finger.update(true, now + TELLS / 2, none);
    assert_eq!(finger.view().mark, Mark::No);
    finger.update(true, now + TELLS, none);
    assert_eq!(
        (finger.view().mark, finger.timeout(now)),
        (Mark::Waits, None)
    );
}

#[test]
fn a_dark_display_ends_the_look_and_a_late_answer_opens_nothing() {
    let mut finger = finger();
    let (_, mut service) = asked(&mut finger, true);
    service.say(r#"{"finger":"wait"}"#);
    step(&mut finger, true);
    assert!(service.listens());
    // The match crosses the power key.
    service.say(r#"{"finger":"open"}"#);
    assert!(!step(&mut finger, false));
    assert!(!service.listens());
    assert_eq!(finger.view(), View::default());
    // The next cover starts again.
    assert_eq!(asked(&mut finger, true).0, r#"{"do":"look"}"#);
}

#[test]
fn after_too_many_misses_the_cover_asks_for_the_pin_once() {
    let mut finger = finger();
    let (_, service) = asked(&mut finger, true);
    service.say(r#"{"finger":"pin","why":"tired"}"#);
    drop(service);
    assert!(!step(&mut finger, true));
    assert_eq!(finger.view().why, Some(Why::Tired));
    // It does not ask on and on.
    assert!(!step(&mut finger, true));
    assert!(!step(&mut finger, true));
    assert!(!step(&mut finger, false));
    assert_eq!(finger.view().why, None);
    let (_, service) = asked(&mut finger, true);
    // That a PIN comes first after a restart is nothing to complain about.
    service.say(r#"{"finger":"pin","why":"restart"}"#);
    step(&mut finger, true);
    assert_eq!(finger.view().why, None);
}

#[test]
fn a_new_finger_counts_down_and_is_listed() {
    let mut finger = finger();
    finger.add(Zeroizing::new("271828".into()));
    assert!(finger.adding());
    let (sent, service) = asked(&mut finger, false);
    assert_eq!(sent, r#"{"do":"add","pin":"271828"}"#);
    service.say(r#"{"finger":"wait","at":[717,2360,121]}"#);
    service.say(r#"{"left":38}"#);
    step(&mut finger, false);
    assert_eq!(finger.view().adding, Some(Adding { left: 38, of: 40 }));
    service.say(r#"{"left":0}"#);
    service.say(r#"{"added":7}"#);
    drop(service);
    assert_eq!(finger.timeout(Instant::now()), None);
    step(&mut finger, false);
    assert!(!finger.adding());
    // The list is asked for without waiting for an event.
    assert_eq!(finger.timeout(Instant::now()), Some(Duration::ZERO));
    let (sent, service) = asked(&mut finger, false);
    assert_eq!(sent, r#"{"do":"status"}"#);
    service.say(r#"{"ready":true,"fingers":[7],"pin":null}"#);
    step(&mut finger, false);
    assert_eq!((finger.known(), finger.fingers()), (Known::Ready, &[7][..]));
}

#[test]
fn a_service_that_is_not_there_is_no_way_in() {
    let mut finger = finger();
    let (_, service) = asked(&mut finger, true);
    service.lines.send(Err(anyhow::anyhow!("gone"))).unwrap();
    assert!(!step(&mut finger, true));
    assert_eq!(
        (finger.known(), finger.view().mark),
        (Known::Broken, Mark::None)
    );
    assert!(!step(&mut finger, true));
    let mut none = Finger::default();
    assert!(!step(&mut none, true));
    assert_eq!(none.known(), Known::Missing);
}
