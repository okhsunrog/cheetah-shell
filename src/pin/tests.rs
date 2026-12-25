use super::*;
use std::sync::mpsc::channel;

pub(crate) fn with_pin(known: Known) -> Pin {
    Pin {
        socket: Some("/unused".into()),
        known,
        ..Pin::default()
    }
}

fn enter(pin: &mut Pin, digits: &str, now: Instant) {
    for d in digits.bytes() {
        pin.press(Key::Digit(d - b'0'), now);
        pin.release();
    }
}

/// Sends what is waiting and gives `answer` for it.
fn reply(pin: &mut Pin, answer: Answer, now: Instant) -> (String, Outcome) {
    let mut sent = String::new();
    let outcome = pin.update(now, |request| {
        sent = serde_json::to_string(&request).unwrap();
        let (tx, rx) = channel();
        tx.send(Ok(answer)).unwrap();
        rx
    });
    (sent, outcome)
}

fn right() -> Answer {
    Answer {
        ok: true,
        pin: true,
        ..Answer::default()
    }
}

fn wrong(wait: u64) -> Answer {
    Answer {
        pin: true,
        wait,
        ..Answer::default()
    }
}

#[test]
fn six_digits_are_sent_once_and_only_the_answer_opens() {
    let now = Instant::now();
    let mut pin = with_pin(Known::On);
    pin.show();
    enter(&mut pin, "27182", now);
    assert_eq!(pin.view(now).typed, 5);
    pin.press(Key::Erase, now);
    enter(&mut pin, "28", now);
    // Nothing more gets in while the chip is thinking.
    enter(&mut pin, "9", now);
    pin.press(Key::Erase, now);
    let (sent, outcome) = reply(&mut pin, right(), now);
    assert_eq!(sent, r#"{"do":"check","pin":"271828"}"#);
    assert_eq!(outcome, Outcome::Open);
    assert!(!pin.open() && pin.typed.is_empty());
}

#[test]
fn a_wrong_one_clears_the_digits_and_a_pause_counts_down() {
    let now = Instant::now();
    let mut pin = with_pin(Known::On);
    pin.show();
    enter(&mut pin, "111111", now);
    assert_eq!(reply(&mut pin, wrong(0), now).1, Outcome::Nothing);
    let view = pin.view(now);
    assert_eq!((view.note, view.typed, pin.refusals), (Note::Wrong, 0, 1));
    enter(&mut pin, "2", now);
    assert_eq!(pin.view(now).note, Note::None);
    enter(&mut pin, "22222", now);
    reply(&mut pin, wrong(60), now);
    let later = now + Duration::from_millis(1500);
    let view = pin.view(later);
    assert_eq!((view.note, view.seconds), (Note::Wait, 59));
    assert_eq!(pin.timeout(later), Some(Duration::from_millis(500)));
    enter(&mut pin, "333333", later);
    assert_eq!(pin.view(later).typed, 0);
    assert!(pin.timeout(later) > Some(Duration::ZERO));
    let done = now + Duration::from_secs(60);
    assert_eq!(pin.update(done, |_| unreachable!()), Outcome::Nothing);
    assert_eq!(pin.view(done).note, Note::None);
    enter(&mut pin, "3", done);
    assert_eq!(pin.view(done).typed, 1);
    // The pause belongs to the PIN, not to this page.
    pin.wait = Some(done + Duration::from_secs(9));
    pin.close();
    pin.show();
    assert_eq!(pin.view(done).seconds, 9);
}

#[test]
fn an_answer_after_the_keys_are_gone_opens_nothing() {
    let now = Instant::now();
    let mut pin = with_pin(Known::On);
    pin.show();
    enter(&mut pin, "271828", now);
    let (tx, rx) = channel();
    pin.update(now, |_| rx);
    pin.close();
    let _ = tx.send(Ok(right()));
    assert_eq!(pin.update(now, |_| unreachable!()), Outcome::Nothing);
    pin.show();
    assert_eq!(pin.update(now, |_| unreachable!()), Outcome::Nothing);
    assert!(pin.open());
}

#[test]
fn without_an_answer_it_stays_closed_and_asks_again() {
    let now = Instant::now();
    let mut pin = with_pin(Known::Unknown);
    assert!(pin.required());
    pin.show();
    let (tx, rx) = channel();
    drop(tx);
    assert_eq!(pin.update(now, |_| rx), Outcome::Nothing);
    assert_eq!(pin.view(now).note, Note::Unavailable);
    assert_eq!(pin.timeout(now), Some(RETRY));
    let (sent, outcome) = reply(&mut pin, right(), now + RETRY);
    assert_eq!(
        (sent.as_str(), outcome),
        (r#"{"do":"status"}"#, Outcome::Nothing)
    );
    assert_eq!((pin.known(), pin.view(now).note), (Known::On, Note::None));
    // An error is not a wrong PIN, and does not open either.
    enter(&mut pin, "271828", now);
    let broken = Answer {
        error: Some("no chip".into()),
        ..wrong(0)
    };
    assert_eq!(reply(&mut pin, broken, now).1, Outcome::Nothing);
    assert_eq!(pin.view(now).note, Note::Unavailable);
}

#[test]
fn a_pin_removed_elsewhere_opens_the_waiting_cover() {
    let now = Instant::now();
    let mut pin = with_pin(Known::On);
    pin.show();
    pin.refresh();
    let none = Answer {
        ok: true,
        ..Answer::default()
    };
    assert_eq!(reply(&mut pin, none.clone(), now).1, Outcome::Open);
    assert!(!pin.required());
    // Without the keys on the screen it only stops being asked for.
    let mut pin = with_pin(Known::On);
    pin.refresh();
    assert_eq!(reply(&mut pin, none, now).1, Outcome::Nothing);
    assert!(!pin.required());
}

#[test]
fn a_new_pin_is_typed_twice_after_the_old_one() {
    let now = Instant::now();
    let mut pin = with_pin(Known::On);
    pin.change(Change::Set);
    assert!(pin.changing());
    enter(&mut pin, "271828", now);
    let (sent, _) = reply(&mut pin, right(), now);
    assert_eq!(sent, r#"{"do":"check","pin":"271828"}"#);
    assert_eq!(pin.view(now).title, Title::New);
    enter(&mut pin, "314159", now);
    assert_eq!(pin.view(now).title, Title::Repeat);
    enter(&mut pin, "314158", now);
    let view = pin.view(now);
    assert_eq!((view.title, view.note), (Title::New, Note::Different));
    enter(&mut pin, "123456123456", now);
    let (sent, _) = reply(
        &mut pin,
        Answer {
            weak: true,
            ..wrong(0)
        },
        now,
    );
    assert_eq!(sent, r#"{"do":"set","old":"271828","new":"123456"}"#);
    let view = pin.view(now);
    assert_eq!((view.title, view.note), (Title::New, Note::Easy));
    enter(&mut pin, "314159314159", now);
    let (sent, outcome) = reply(&mut pin, right(), now);
    assert_eq!(sent, r#"{"do":"set","old":"271828","new":"314159"}"#);
    assert_eq!(outcome, Outcome::Nothing);
    assert!(!pin.open() && pin.known() == Known::On);
}

#[test]
fn the_first_pin_needs_no_old_one_and_removing_asks_for_it() {
    let now = Instant::now();
    let mut pin = with_pin(Known::Off);
    pin.change(Change::Remove);
    assert!(!pin.open());
    pin.change(Change::Set);
    enter(&mut pin, "314159314159", now);
    let (sent, _) = reply(&mut pin, right(), now);
    assert_eq!(sent, r#"{"do":"set","old":null,"new":"314159"}"#);
    assert!(pin.required() && !pin.open());
    pin.change(Change::Remove);
    enter(&mut pin, "314159", now);
    let none = Answer {
        ok: true,
        ..Answer::default()
    };
    let (sent, outcome) = reply(&mut pin, none, now);
    assert_eq!(sent, r#"{"do":"remove","old":"314159"}"#);
    assert_eq!(outcome, Outcome::Nothing);
    assert!(!pin.required() && !pin.open());
    // A shell without the service has nothing to change.
    let mut pin = Pin::default();
    pin.change(Change::Set);
    assert!(!pin.open() && !pin.required());
}

#[test]
fn every_key_is_on_the_page_and_none_overlaps() {
    for (w, h) in [(1440, 3120), (3120, 1440), (1080, 2340), (800, 400)] {
        for scale in [2., 3., 3.5, 4.] {
            let page = rect(0, 0, w, h);
            let grid = Grid::new(page, (w, h), scale);
            for (i, cell) in grid.cells().iter().enumerate() {
                assert!(page.contains_rect(*cell), "{w}x{h} {scale} {cell:?}");
                let centre = cell.to_f64().loc
                    + smithay::utils::Point::from((
                        f64::from(cell.size.w) / 2.,
                        f64::from(cell.size.h) / 2.,
                    ));
                assert_eq!(grid.hit(centre), Some(Key::ALL[i]));
                for other in &grid.cells()[i + 1..] {
                    assert!(!cell.overlaps(*other));
                }
            }
            assert_eq!(grid.hit((0., 0.).into()), None);
        }
    }
}
