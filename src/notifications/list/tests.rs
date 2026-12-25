use super::*;
use proptest::prelude::*;

const LINE: f64 = 20.;
/// Forty characters to a line of 300 dp.
fn measure(row: &Row, width: f64) -> Texts {
    let lines = |s: &str| (s.len() as f64 / (width / 7.5)).ceil();
    let body = lines(&row.body);
    Texts {
        title: LINE,
        whole_title: lines(&row.title).max(1.) * LINE,
        body: body.min(2.) * LINE,
        whole_body: body * LINE,
    }
}

fn row(id: u32, app: &str, body: usize) -> Row {
    Row {
        id: NoticeId(id),
        group: app.into(),
        app: app.into(),
        desktop: String::new(),
        icon: String::new(),
        title: "Title".into(),
        body: "x".repeat(body),
        time: chrono::Local::now(),
        urgent: false,
        actions: vec![],
        picture: None,
        clearable: true,
    }
}

/// A view of 400 dp below the header, at a scale of two.
fn list(rows: Vec<Row>) -> (List, Instant) {
    let mut list = List::default();
    list.place(rect(40, 600, 680, 884), (760, 1484), 2.);
    let now = Instant::now();
    change(&mut list, rows, now);
    (list, now)
}
fn change(list: &mut List, rows: Vec<Row>, now: Instant) -> bool {
    list.set(rows);
    list.update(now, measure)
}
fn many(n: u32) -> Vec<Row> {
    (1..=n)
        .map(|id| row(id, &format!("app {id}"), 30))
        .collect()
}
fn keys(list: &List) -> Vec<Key> {
    list.cards().iter().map(|c| c.key.clone()).collect()
}
fn notice(id: u32) -> Key {
    Key::Notice(NoticeId(id))
}
fn top_of(list: &List, id: u32, now: Instant) -> i32 {
    let shown = list.sample(i32::MAX, now);
    let spot = Spot::Card(NoticeId(id));
    let part = shown.spots().into_iter().find(|(s, _)| *s == spot);
    part.unwrap().1.loc.y
}

#[test]
fn a_card_has_room_only_for_what_it_has() {
    let mut rows = vec![
        row(1, "a", 0),
        row(2, "b", 30),
        row(3, "c", 70),
        row(4, "d", 400),
    ];
    rows.push(Row {
        actions: vec![("ok".into(), "OK".into())],
        ..row(5, "e", 30)
    });
    let (mut list, now) = list(rows);
    let heights: Vec<_> = list.cards().iter().map(|c| c.height / 2).collect();
    assert_eq!(heights, [67, 89, 109, 109, 132]);
    let expandable: Vec<_> = list.cards().iter().map(|c| c.expandable).collect();
    assert_eq!(expandable, [false, false, false, true, false]);
    for pair in list.cards().windows(2) {
        assert_eq!(pair[1].top, pair[0].top + pair[0].height + 18);
    }
    let spot = Spot::Expand(NoticeId(4));
    list.toggle(&spot);
    assert!(list.update(now, measure));
    assert_eq!(list.cards()[3].height / 2, 34 + 20 + 200 + 2 + 13);
    list.toggle(&spot);
    list.update(now, measure);
    assert_eq!(list.cards()[3].height / 2, 109);
    assert!(!list.update(now, measure), "nothing has changed");
}

#[test]
fn an_application_with_many_notifications_shows_the_newest_and_their_number() {
    let rows = vec![
        row(9, "chat", 10),
        row(8, "mail", 10),
        row(7, "chat", 10),
        row(6, "mail", 10),
        row(5, "chat", 10),
    ];
    let more = Key::More("chat".into());
    let (mut list, now) = list(rows);
    assert_eq!(keys(&list), [notice(9), more.clone(), notice(8), notice(6)]);
    assert_eq!(list.cards()[1].hidden, 2);
    let ends: Vec<_> = list.cards().iter().map(|c| (c.first, c.last)).collect();
    assert_eq!(
        ends,
        [(true, false), (false, true), (true, false), (false, true)]
    );
    list.toggle(&Spot::More("chat".into()));
    list.update(now, measure);
    let all = [notice(9), notice(7), notice(5), more, notice(8), notice(6)];
    assert_eq!(keys(&list), all);
    list.rest();
    list.update(now, measure);
    assert_eq!(list.cards().len(), 4);
}

#[test]
fn a_card_that_only_its_sender_may_take_away_comes_back() {
    for clearable in [true, false] {
        let rows = vec![Row {
            clearable,
            ..row(1, "phone", 10)
        }];
        let (mut list, start) = list(rows);
        let at = |ms: u64| start + Duration::from_millis(ms);
        let spot = Spot::Card(NoticeId(1));
        list.swipe(&spot, 100., at(0));
        list.swipe(&spot, 600., at(300));
        list.release(at(400));
        let gone = list.tick(at(5_000));
        assert_eq!(gone, clearable.then_some(NoticeId(1)));
        assert!(!list.animating());
    }
}

#[test]
fn a_drag_follows_the_finger_and_a_throw_goes_on_to_the_end() {
    let (mut list, start) = list(many(20));
    let at = |ms: u64| start + Duration::from_millis(ms);
    assert_eq!(list.reach(), (true, false));
    let before = top_of(&list, 3, start);
    list.drag(900., at(0));
    list.drag(840., at(10));
    assert_eq!(top_of(&list, 3, at(10)), before - 60);
    // It rested before it was lifted.
    list.release(at(100));
    assert!(!list.animating());
    for _ in 0..12 {
        list.drag(900., at(200));
        list.drag(400., at(230));
        list.release(at(231));
        assert!(list.animating());
        while list.animating() {
            list.tick(at(20_000));
        }
    }
    assert_eq!(list.reach(), (false, true));
    // Each frame looks first whether the strip still has what one sees.
    assert!(list.update(start, measure));
    let shown = list.sample(i32::MAX, start);
    let last = shown.sprites.last().unwrap().dest;
    assert_eq!(last.loc.y + last.size.h, 1484 - 2 * FOOT as i32 - 18);
    list.drag(400., at(30_000));
    list.release(at(30_001));
    list.drag(400., at(30_100));
    list.drag(900., at(30_110));
    list.release(at(30_111));
    assert!(list.stop() && !list.stop());
}

#[test]
fn a_card_leaves_when_it_is_far_enough_or_thrown() {
    let spot = Spot::Card(NoticeId(2));
    for (dx, ms, leaves) in [(-100., 500, false), (300., 500, true), (-120., 30, true)] {
        let (mut list, start) = list(many(4));
        let at = |ms: u64| start + Duration::from_millis(ms);
        list.swipe(&spot, 300., at(0));
        list.swipe(&spot, 300. + dx, at(ms));
        let shown = list.sample(i32::MAX, at(ms));
        assert_eq!(shown.sprites[1].dest.loc.x, 40 + dx as i32);
        assert_eq!(shown.sprites[0].dest.loc.x, 40);
        list.release(at(ms));
        assert_eq!(list.tick(at(ms + 20)), None);
        let gone = list.tick(at(ms + 300));
        assert_eq!(gone, leaves.then_some(NoticeId(2)), "{dx} in {ms} ms");
        assert!(!list.animating());
        // The shell may refuse. Then the card is back in its place.
        let shown = list.sample(i32::MAX, at(ms + 300));
        assert_eq!(shown.sprites[1].dest.loc.x, 40);
    }
}

#[test]
fn cards_close_the_gap_from_where_they_were() {
    let (mut list, start) = list(many(4));
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (before, second) = (top_of(&list, 3, start), top_of(&list, 2, start));
    let mut rows = many(4);
    rows.remove(1);
    change(&mut list, rows, start);
    assert_eq!(top_of(&list, 3, start), before);
    let halfway = top_of(&list, 3, at(60));
    assert!(second < halfway && halfway < before);
    list.tick(at(200));
    assert_eq!(top_of(&list, 3, at(200)), second);
    assert!(!list.animating());
    // Other words in the same room move nothing.
    let mut rows = many(4);
    rows.remove(1);
    rows[0].body = "y".repeat(30);
    assert!(change(&mut list, rows, at(300)));
    assert!(!list.animating());
}

#[test]
fn a_new_message_does_not_push_away_what_one_reads() {
    let (mut list, start) = list(many(20));
    list.drag(1400., start);
    list.drag(700., start);
    let before = top_of(&list, 6, start);
    let mut rows = many(20);
    rows.insert(0, row(99, "new", 60));
    change(&mut list, rows, start);
    assert_eq!(top_of(&list, 6, start), before);
    list.drag(690., start);
    assert_eq!(top_of(&list, 6, start), before - 10, "nor the finger");
    list.rest();
    let mut rows = many(20);
    rows.insert(0, row(98, "newer", 60));
    change(&mut list, rows, start);
    assert_eq!(top_of(&list, 98, start), 684);
}

#[test]
fn a_tap_finds_the_part_of_the_card_that_the_frame_shows() {
    let mut rows = many(12);
    rows[1].body = "x".repeat(400);
    rows[1].actions = vec![("a".into(), "A".into()), ("b".into(), "B".into())];
    let (mut list, now) = list(rows);
    list.drag(1000., now);
    list.drag(780., now);
    let shown = list.sample(i32::MAX, now);
    let id = NoticeId(2);
    // The second card, whose top has gone under the header.
    let y = f64::from(shown.sprites[0].dest.loc.y);
    assert_eq!(y, 684.);
    let bottom = y + f64::from(shown.sprites[0].dest.size.h);
    assert_eq!(shown.hit(700., y + 5.), Some(Spot::Expand(id)));
    assert_eq!(shown.hit(300., y + 5.), Some(Spot::Card(id)));
    assert_eq!(
        shown.hit(200., bottom - 40.),
        Some(Spot::Action(id, "a".into()))
    );
    assert_eq!(
        shown.hit(500., bottom - 40.),
        Some(Spot::Action(id, "b".into()))
    );
    assert_eq!(shown.hit(500., bottom - 5.), Some(Spot::Card(id)));
    assert_eq!(shown.hit(700., 620.), Some(Spot::Clear));
    assert_eq!(shown.hit(100., 620.), None);
    assert!(list.contains(100., 620.) && !list.contains(100., 590.));
}

#[derive(Clone, Debug)]
enum Op {
    Drag(i32),
    Release,
    Wait(u64),
    Swipe(u32, i32),
    Rows(Vec<(u32, u32, usize)>),
    Toggle(u32),
    Spread(u32),
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let rows = prop::collection::vec((1..40u32, 0..5u32, 0..900usize), 0..30);
    prop::collection::vec(
        prop_oneof![
            4 => (-900..900i32).prop_map(Op::Drag),
            2 => Just(Op::Release),
            2 => (0..400u64).prop_map(Op::Wait),
            1 => (1..40u32, -600..600i32).prop_map(|(id, x)| Op::Swipe(id, x)),
            2 => rows.prop_map(Op::Rows),
            1 => (1..40u32).prop_map(Op::Toggle),
            1 => (0..5u32).prop_map(Op::Spread),
        ],
        1..60,
    )
}

proptest! {
    /// Whatever happens, a frame only takes what the strip has and stays
    /// between the header and the bottom of the page.
    #[test]
    fn frames_stay_within_the_strip_and_the_view(ops in ops()) {
        let (mut list, mut now) = list(many(12));
        let mut y = 1000.;
        for op in ops {
            now += Duration::from_millis(4);
            match op {
                Op::Drag(dy) => {
                    y += f64::from(dy);
                    list.drag(y, now);
                }
                Op::Release => list.release(now),
                Op::Wait(ms) => {
                    now += Duration::from_millis(ms);
                    list.tick(now);
                }
                Op::Swipe(id, x) => list.swipe(&Spot::Card(NoticeId(id)), f64::from(x), now),
                Op::Rows(rows) => {
                    let mut seen = HashSet::new();
                    let rows = rows
                        .into_iter()
                        .filter(|(id, ..)| seen.insert(*id))
                        .map(|(id, app, body)| row(id, &app.to_string(), body))
                        .collect();
                    list.set(rows);
                }
                Op::Toggle(id) => list.toggle(&Spot::Expand(NoticeId(id))),
                Op::Spread(app) => list.toggle(&Spot::More(app.to_string())),
            }
            list.update(now, measure);
            let strip = Rect::from_size((list.strip().width, list.strip().height).into());
            let shown = list.sample(1200, now);
            for sprite in &shown.sprites {
                prop_assert!(strip.contains_rect(sprite.source), "{sprite:?} {strip:?}");
                prop_assert_eq!(sprite.source.size, sprite.dest.size);
                prop_assert!(sprite.dest.loc.y >= 684);
                prop_assert!(sprite.dest.loc.y + sprite.dest.size.h <= 1200);
                prop_assert!((0. ..=1.).contains(&sprite.alpha));
            }
            // What is in the view is in the strip, or it would be missing.
            let view = list.scroll.round() as i32;
            let end = list.strip().top + list.strip().height;
            prop_assert!(list.strip().top <= view);
            prop_assert!(end >= (view + 800).min(list.layout.height));
        }
    }
}
