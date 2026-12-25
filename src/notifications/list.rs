//! The list of notifications on the shade. Slint paints the cards into a strip
//! of their own and tells how high the texts are. Everything that moves is
//! here: the scroll, a card under a finger, cards that make room. A frame only
//! says where each card of the strip goes, so nothing is painted for it.
//!
//! Lengths are physical pixels of the page, or dp where that is said.
use super::{NoticeId, Row};
use crate::panel::{Rect, rect};
use std::{
    collections::{HashSet, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};

/// The header above the cards, with the button that clears the list.
const HEADER: f64 = 42.;
const CLEAR: f64 = 110.;
/// Room below the last card, for the navigation handle.
const FOOT: f64 = 44.;
/// The parts of a card in dp. `NoticeCard` in ui/system.slint has the same.
const SIDE: f64 = 16.;
const TITLE: f64 = 34.;
const PICTURE: f64 = 52.;
const MARK: f64 = 44.;
const BUTTON: f64 = 36.;
const BUTTONS: f64 = 10.;
const MORE: f64 = 38.;
/// An application with more notifications shows the newest one and their number.
const TOGETHER: usize = 2;
/// The strip is this much higher than what one sees of it, so most scrolls
/// need no paint.
const SPARE: f64 = 480.;
const STEP: f64 = 96.;

const SETTLE: Duration = Duration::from_millis(200);
const LEAVE: Duration = Duration::from_millis(150);
/// A finger that has rested this long before it lifts does not throw.
const REST: Duration = Duration::from_millis(40);
const HISTORY: Duration = Duration::from_millis(80);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Notice(NoticeId),
    /// The line that opens and closes a group.
    More(String),
}

/// What a tap can mean.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    Card(NoticeId),
    Expand(NoticeId),
    Action(NoticeId, String),
    More(String),
    Clear,
}

impl Spot {
    fn card(&self) -> Option<NoticeId> {
        match self {
            Self::Card(id) | Self::Expand(id) | Self::Action(id, _) => Some(*id),
            Self::More(_) | Self::Clear => None,
        }
    }
}

/// Heights of a card's texts in dp.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Texts {
    pub title: f64,
    pub whole_title: f64,
    /// Up to two lines of the body.
    pub body: f64,
    pub whole_body: f64,
}

impl Texts {
    fn cut(&self) -> bool {
        self.whole_title > self.title + 0.5 || self.whole_body > self.body + 0.5
    }
}

/// A card in the whole list, from its top.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub key: Key,
    /// Of the row in the list, for a notification.
    pub row: usize,
    pub top: i32,
    pub height: i32,
    /// Of the texts as shown, in dp.
    pub title: f64,
    pub body: f64,
    pub expandable: bool,
    pub open: bool,
    /// The ends of a group.
    pub first: bool,
    pub last: bool,
    /// Notifications behind this line, if it is one.
    pub hidden: usize,
    actions: Vec<String>,
}

#[derive(Default, PartialEq)]
struct Layout {
    cards: Vec<Card>,
    height: i32,
}

/// Where the list is on the page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Place {
    /// With the header.
    area: Rect,
    page: (i32, i32),
    scale: f64,
}

impl Place {
    fn px(&self, dp: f64) -> i32 {
        (dp * self.scale).round() as i32
    }
    /// The part that scrolls.
    fn view(&self) -> Rect {
        let header = self.px(HEADER).min(self.area.size.h);
        rect(
            self.area.loc.x,
            self.area.loc.y + header,
            self.area.size.w,
            self.area.size.h - header,
        )
    }
}

/// The part of the list that is painted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Strip {
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Strip {
    pub fn overlaps(&self, card: &Card) -> bool {
        card.top < self.top + self.height && card.top + card.height > self.top
    }
}

/// A card on the page and the part of the strip that it comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    card: usize,
    /// How much of the card is above `dest`, hidden by the header.
    cut: i32,
    pub source: Rect,
    pub dest: Rect,
    pub alpha: f32,
}

/// The list as one frame has it. A finger touches this, not the live one.
#[derive(Clone, Default, PartialEq)]
pub struct Shown {
    place: Place,
    layout: Rc<Layout>,
    pub sprites: Vec<Sprite>,
}

impl Shown {
    /// The parts of a card that do something, from its corner. The first one
    /// that has a point takes it.
    fn parts(&self, card: &Card) -> Vec<(Spot, Rect)> {
        let px = |dp: f64| self.place.px(dp);
        let width = self.place.area.size.w;
        let whole = rect(0, 0, width, card.height);
        let id = match &card.key {
            Key::More(group) => return vec![(Spot::More(group.clone()), whole)],
            Key::Notice(id) => *id,
        };
        let mut parts = Vec::new();
        let count = card.actions.len() as f64;
        let button = (f64::from(width) / self.place.scale - 2. * BUTTONS + 6.) / count - 6.;
        for (i, key) in card.actions.iter().enumerate() {
            parts.push((
                Spot::Action(id, key.clone()),
                rect(
                    px(BUTTONS + i as f64 * (button + 6.)),
                    card.height - px(BUTTON + BUTTONS),
                    px(button),
                    px(BUTTON),
                ),
            ));
        }
        if card.expandable {
            let mark = px(MARK);
            parts.push((Spot::Expand(id), rect(width - mark, 0, mark, mark)));
        }
        parts.push((Spot::Card(id), whole));
        parts
    }

    /// Everything one can tap, on the page and front to back.
    pub fn spots(&self) -> Vec<(Spot, Rect)> {
        let mut spots = Vec::new();
        for sprite in &self.sprites {
            for (spot, mut part) in self.parts(&self.layout.cards[sprite.card]) {
                part.loc += sprite.dest.loc;
                part.loc.y -= sprite.cut;
                spots.extend(part.intersection(sprite.dest).map(|part| (spot, part)));
            }
        }
        if !self.layout.cards.is_empty() {
            let Rect { loc, size } = self.place.area;
            let width = self.place.px(CLEAR).min(size.w);
            let height = self.place.view().loc.y - loc.y;
            spots.push((
                Spot::Clear,
                rect(loc.x + size.w - width, loc.y, width, height),
            ));
        }
        spots
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<Spot> {
        self.spots()
            .into_iter()
            .find_map(|(spot, part)| part.to_f64().contains((x, y)).then_some(spot))
    }
}

struct Drag {
    from: f64,
    start: f64,
    samples: VecDeque<(Instant, f64)>,
}

impl Drag {
    fn new(p: f64, start: f64, now: Instant) -> Self {
        Self {
            from: p,
            start,
            samples: VecDeque::from([(now, p)]),
        }
    }
    fn to(&mut self, p: f64, now: Instant) -> f64 {
        self.samples.push_back((now, p));
        while self.samples.len() > 2 && now.duration_since(self.samples[0].0) > HISTORY {
            self.samples.pop_front();
        }
        self.start + p - self.from
    }
    /// Pixels per second as the finger lifts.
    fn velocity(&self, now: Instant) -> f64 {
        let (Some(first), Some(last)) = (self.samples.front(), self.samples.back()) else {
            return 0.;
        };
        let time = last.0.duration_since(first.0).as_secs_f64();
        if time < 0.001 || now.duration_since(last.0) > REST {
            return 0.;
        }
        (last.1 - first.1) / time
    }
}

/// Android's fling, as Settings has it: 1000 dp/s go on for 194 dp.
struct Fling {
    start: Instant,
    from: f64,
    distance: f64,
    seconds: f64,
}

impl Fling {
    const DECAY: f64 = 2.358;
    fn new(from: f64, velocity: f64, scale: f64, start: Instant) -> Option<Self> {
        let speed = (velocity / scale).clamp(-8000., 8000.);
        if speed.abs() < 50. {
            return None;
        }
        let distance = 194. * (speed.abs() / 1000.).powf(1.736);
        Some(Self {
            start,
            from,
            distance: distance * speed.signum() * scale,
            seconds: Self::DECAY * distance / speed.abs(),
        })
    }
    fn at(&self, now: Instant) -> (f64, bool) {
        let t = now.duration_since(self.start).as_secs_f64() / self.seconds;
        let left = (1. - t.min(1.)).powf(Self::DECAY);
        (self.from + self.distance * (1. - left), t >= 1.)
    }
}

enum Swipe {
    Held(Drag),
    Back { from: f64, start: Instant },
    Away { from: f64, to: f64, start: Instant },
}

/// Cards that were elsewhere, or not there, before the last change.
struct Moves {
    start: Instant,
    /// The old position minus the new one, if there was one, and the old height.
    cards: Vec<(Key, Option<i32>, i32)>,
}

#[derive(Default)]
pub struct List {
    rows: Rc<[Row]>,
    open: HashSet<NoticeId>,
    spread: HashSet<String>,
    place: Place,
    stale: bool,
    layout: Rc<Layout>,
    strip: Strip,
    scroll: f64,
    drag: Option<Drag>,
    fling: Option<Fling>,
    swipe: Option<(NoticeId, f64, Swipe)>,
    moves: Option<Moves>,
}

impl List {
    pub fn rows(&self) -> &Rc<[Row]> {
        &self.rows
    }
    pub fn cards(&self) -> &[Card] {
        &self.layout.cards
    }
    pub fn strip(&self) -> Strip {
        self.strip
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn set(&mut self, rows: Vec<Row>) {
        self.open.retain(|id| rows.iter().any(|r| r.id == *id));
        self.spread.retain(|g| rows.iter().any(|r| r.group == *g));
        if let Some((id, ..)) = self.swipe
            && !rows.iter().any(|r| r.id == id)
        {
            self.swipe = None;
        }
        self.rows = rows.into();
        self.stale = true;
    }

    /// The area of the list on the page, header included, and the page.
    pub fn place(&mut self, area: Rect, page: (i32, i32), scale: f64) {
        let place = Place { area, page, scale };
        if self.place != place {
            self.place = place;
            self.stale = true;
            self.moves = None;
        }
    }

    /// A point in fractions of the page.
    pub fn point(&self, p: [f64; 2]) -> (f64, f64) {
        let (w, h) = self.place.page;
        (p[0] * f64::from(w), p[1] * f64::from(h))
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        !self.is_empty() && self.place.area.to_f64().contains((x, y))
    }

    /// The texts may take another room, as in another language.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    /// A list that nobody sees starts from its top the next time.
    pub fn rest(&mut self) {
        self.drag = None;
        self.fling = None;
        self.swipe = None;
        self.moves = None;
        self.scroll = 0.;
        self.stale |= !(self.open.is_empty() && self.spread.is_empty());
        self.open.clear();
        self.spread.clear();
    }

    /// Lays the cards out if something has changed. `measure` knows the heights
    /// of texts for a width in dp. True if the strip needs a paint.
    pub fn update(&mut self, now: Instant, measure: impl FnMut(&Row, f64) -> Texts) -> bool {
        let mut paint = false;
        if std::mem::take(&mut self.stale) {
            let next = self.arrange(measure);
            let seen = !self.layout.cards.is_empty();
            let old = std::mem::replace(&mut self.layout, Rc::new(next));
            if seen {
                self.settle(&old, now);
            }
            paint = true;
        }
        self.scroll = self.scroll.clamp(0., self.end());
        self.rebase(paint) || paint
    }

    fn arrange(&self, mut measure: impl FnMut(&Row, f64) -> Texts) -> Layout {
        let width = f64::from(self.place.area.size.w) / self.place.scale;
        let px = |dp: f64| self.place.px(dp);
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            match groups.iter_mut().find(|(name, _)| *name == row.group) {
                Some((_, rows)) => rows.push(i),
                None => groups.push((&row.group, vec![i])),
            }
        }
        let mut cards = Vec::new();
        let mut top = 0;
        for (group, rows) in groups {
            let all = rows.len() <= TOGETHER || self.spread.contains(group);
            let shown = if all { &rows[..] } else { &rows[..1] };
            let line = rows.len() > TOGETHER;
            let count = shown.len() + usize::from(line);
            for (i, &row) in shown.iter().enumerate() {
                let r = &self.rows[row];
                let picture = r.picture.is_some();
                let side = if picture { PICTURE + 12. } else { 0. };
                let texts = measure(r, width - 2. * SIDE - side);
                let open = self.open.contains(&r.id);
                let (title, body) = if open {
                    (texts.whole_title, texts.whole_body)
                } else {
                    (texts.title, texts.body)
                };
                let mut height = TITLE + title + body + if body > 0. { 2. } else { 0. };
                if picture {
                    height = height.max(TITLE + PICTURE);
                }
                height += if r.actions.is_empty() {
                    13.
                } else {
                    10. + BUTTON + BUTTONS
                };
                let height = px(height);
                cards.push(Card {
                    key: Key::Notice(r.id),
                    row,
                    top,
                    height,
                    title,
                    body,
                    expandable: texts.cut(),
                    open,
                    first: i == 0,
                    last: i + 1 == count,
                    hidden: 0,
                    actions: r.actions.iter().map(|(key, _)| key.clone()).collect(),
                });
                top += height + px(if i + 1 == count { 9. } else { 3. });
            }
            if line {
                let height = px(MORE);
                cards.push(Card {
                    key: Key::More(group.into()),
                    row: rows[0],
                    top,
                    height,
                    title: 0.,
                    body: 0.,
                    expandable: true,
                    open: all,
                    first: false,
                    last: true,
                    hidden: rows.len() - 1,
                    actions: vec![],
                });
                top += height + px(9.);
            }
        }
        Layout {
            cards,
            height: top + px(FOOT),
        }
    }

    /// Cards slide from where they were. What is above the view does not push
    /// down what one reads.
    fn settle(&mut self, old: &Layout, now: Instant) {
        let left = self.moves_left(now);
        let find = |layout: &Layout, key: &Key| {
            let card = layout.cards.iter().find(|c| c.key == *key)?;
            Some((card.top, card.height))
        };
        let scroll = self.scroll;
        if scroll > 0. {
            let kept = old
                .cards
                .iter()
                .filter(|c| f64::from(c.top + c.height) > scroll)
                .find_map(|c| Some(find(&self.layout, &c.key)?.0 - c.top));
            self.scroll = (scroll + f64::from(kept.unwrap_or(0))).clamp(0., self.end());
            let moved = self.scroll - scroll;
            if let Some(drag) = &mut self.drag {
                drag.start -= moved;
            }
            if let Some(fling) = &mut self.fling {
                fling.from += moved;
            }
        }
        let moved = (self.scroll - scroll).round() as i32;
        let mut cards = Vec::new();
        for card in &self.layout.cards {
            let (from, height) = match find(old, &card.key) {
                Some((top, height)) => {
                    let (shift, shown) = self.moved(&card.key, height, left);
                    (Some(top + shift + moved - card.top), shown)
                }
                None => (None, card.height),
            };
            if from != Some(0) || height != card.height {
                cards.push((card.key.clone(), from, height));
            }
        }
        self.moves = (!cards.is_empty()).then_some(Moves { start: now, cards });
    }

    fn moves_left(&self, now: Instant) -> f64 {
        self.moves.as_ref().map_or(0., |m| {
            cheetah_look::sheet_remaining(
                now.saturating_duration_since(m.start).as_secs_f64() / SETTLE.as_secs_f64(),
            )
        })
    }

    /// How far a card is from its place, and how much of it is there.
    fn moved(&self, key: &Key, height: i32, left: f64) -> (i32, i32) {
        let entry = self
            .moves
            .as_ref()
            .and_then(|m| m.cards.iter().find(|(k, ..)| k == key));
        match entry {
            Some(&(_, Some(shift), old)) => (
                (f64::from(shift) * left).round() as i32,
                height + (f64::from(old - height) * left).round() as i32,
            ),
            _ => (0, height),
        }
    }

    /// How far one can scroll.
    fn end(&self) -> f64 {
        f64::from((self.layout.height - self.place.view().size.h).max(0))
    }

    /// Moves the strip when the view leaves it.
    fn rebase(&mut self, changed: bool) -> bool {
        let view = self.place.view().size;
        let step = self.place.px(STEP).max(1);
        let most = view.h + self.place.px(SPARE);
        // In steps, so that a longer message does not need another picture.
        let height = ((self.layout.height + step - 1) / step * step).min(most);
        let seen = self.scroll.round() as i32;
        let mut next = Strip {
            width: view.w,
            height,
            ..self.strip
        };
        if seen < next.top || seen + view.h > next.top + height {
            next.top = seen - (height - view.h) / 2;
        }
        next.top = next.top.clamp(0, (self.layout.height - height).max(0));
        let new = next != self.strip;
        self.strip = next;
        new || changed
    }

    /// The cards within `shown` pixels from the top of the page.
    pub fn sample(&self, shown: i32, now: Instant) -> Shown {
        let view = self.place.view();
        let (top, bottom) = (view.loc.y, (view.loc.y + view.size.h).min(shown));
        let left = self.moves_left(now);
        let mut sprites = Vec::new();
        for (i, card) in self.layout.cards.iter().enumerate() {
            let (shift, height) = self.moved(&card.key, card.height, left);
            let (x, mut alpha) = self.slide(&card.key, now);
            if left > 0. && self.is_new(&card.key) {
                alpha *= 1. - left;
            }
            let y = view.loc.y + card.top + shift - self.scroll.round() as i32;
            // Of the card: what the view and the strip have.
            let first = (top - y).max(self.strip.top - card.top).max(0);
            let last = (bottom - y)
                .min(self.strip.top + self.strip.height - card.top)
                .min(height.min(card.height));
            if last <= first {
                continue;
            }
            let size = (card.top - self.strip.top + first, last - first);
            sprites.push(Sprite {
                card: i,
                cut: first,
                source: rect(0, size.0, self.strip.width, size.1),
                dest: rect(view.loc.x + x, y + first, self.strip.width, size.1),
                alpha: alpha as f32,
            });
        }
        Shown {
            place: self.place,
            layout: self.layout.clone(),
            sprites,
        }
    }

    fn is_new(&self, key: &Key) -> bool {
        self.moves.as_ref().is_some_and(|m| {
            m.cards
                .iter()
                .any(|(k, from, _)| k == key && from.is_none())
        })
    }

    /// How far aside a card is, and how much of it is left to see.
    fn slide(&self, key: &Key, now: Instant) -> (i32, f64) {
        let Some((id, held, swipe)) = &self.swipe else {
            return (0, 1.);
        };
        if *key != Key::Notice(*id) {
            return (0, 1.);
        }
        let part = |start: Instant, time: Duration| {
            cheetah_look::sheet_remaining(
                now.saturating_duration_since(start).as_secs_f64() / time.as_secs_f64(),
            )
        };
        let x = match swipe {
            Swipe::Held(_) => *held,
            Swipe::Back { from, start } => from * part(*start, SETTLE),
            Swipe::Away { from, to, start } => to + (from - to) * part(*start, LEAVE),
        };
        let away = (x.abs() / f64::from(self.place.area.size.w.max(1))).min(1.);
        (x.round() as i32, 1. - 0.7 * away)
    }

    /// Whether a finger that goes up, or down, moves the list.
    pub fn reach(&self) -> (bool, bool) {
        (self.scroll < self.end() - 0.5, self.scroll > 0.5)
    }

    /// A finger on a moving list stops it, and does nothing else.
    pub fn stop(&mut self) -> bool {
        self.fling.take().is_some()
    }

    pub fn drag(&mut self, y: f64, now: Instant) {
        let end = self.end();
        let scroll = self.scroll;
        let drag = self.drag.get_or_insert_with(|| Drag::new(y, -scroll, now));
        self.scroll = (-drag.to(y, now)).clamp(0., end);
    }

    pub fn swipe(&mut self, spot: &Spot, x: f64, now: Instant) {
        let Some(card) = spot.card() else { return };
        if !matches!(&self.swipe, Some((id, _, Swipe::Held(_))) if *id == card) {
            self.swipe = Some((card, 0., Swipe::Held(Drag::new(x, 0., now))));
        }
        if let Some((_, held, Swipe::Held(drag))) = &mut self.swipe {
            *held = drag.to(x, now);
        }
    }

    /// The finger has lifted from a scroll or a swipe.
    pub fn release(&mut self, now: Instant) {
        if let Some(drag) = self.drag.take() {
            self.fling = Fling::new(
                self.scroll,
                -drag.velocity(now),
                self.place.scale.max(1.),
                now,
            );
        }
        if let Some((id, held, swipe)) = &mut self.swipe
            && let Swipe::Held(drag) = swipe
        {
            let leaves = self.rows.iter().any(|r| r.id == *id && r.clearable);
            let width = f64::from(self.place.area.size.w);
            let speed = drag.velocity(now) / self.place.scale;
            let thrown = speed.abs() > 600. && speed.signum() == held.signum();
            let from = *held;
            *swipe = if leaves && (from.abs() > width * 0.35 || (thrown && from != 0.)) {
                Swipe::Away {
                    from,
                    to: (width * 1.1).copysign(from),
                    start: now,
                }
            } else {
                Swipe::Back { from, start: now }
            };
        }
    }

    pub fn cancel(&mut self, now: Instant) {
        self.drag = None;
        if let Some((_, held, swipe)) = &mut self.swipe
            && matches!(swipe, Swipe::Held(_))
        {
            *swipe = Swipe::Back {
                from: *held,
                start: now,
            };
        }
    }

    /// Shows the whole text, or all notifications of an application, or less.
    pub fn toggle(&mut self, spot: &Spot) {
        let changed = match spot {
            Spot::Expand(id) => self.open.remove(id) || self.open.insert(*id),
            Spot::More(group) => self.spread.remove(group) || self.spread.insert(group.clone()),
            Spot::Card(_) | Spot::Action(..) | Spot::Clear => false,
        };
        self.stale |= changed;
    }

    pub fn animating(&self) -> bool {
        self.fling.is_some()
            || self.moves.is_some()
            || matches!(
                self.swipe,
                Some((_, _, Swipe::Back { .. } | Swipe::Away { .. }))
            )
    }

    /// One step of what moves by itself. Tells which card has left.
    pub fn tick(&mut self, now: Instant) -> Option<NoticeId> {
        let end = self.end();
        if let Some(fling) = &self.fling {
            let (at, done) = fling.at(now);
            self.scroll = at.clamp(0., end);
            if done || at < 0. || at > end {
                self.fling = None;
            }
        }
        if self.moves.is_some() && self.moves_left(now) <= 0. {
            self.moves = None;
        }
        let (id, away) = match &self.swipe {
            Some((_, _, Swipe::Back { start, .. })) if now >= *start + SETTLE => (None, true),
            Some((id, _, Swipe::Away { start, .. })) if now >= *start + LEAVE => (Some(*id), true),
            _ => (None, false),
        };
        if away {
            self.swipe = None;
        }
        id
    }
}

#[cfg(test)]
mod tests;
