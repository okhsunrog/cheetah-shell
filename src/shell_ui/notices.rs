//! What Slint shows of the notifications: the banner, the cards of the shade
//! and the applications on the cover.
use super::{CoverApp, Notice, NoticeAction, ShellUi, SystemUi, tiles::Tile};
use crate::notifications::{
    NoticeId, Row,
    list::{Key, List, Texts},
};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::{collections::HashMap, rc::Rc, time::Instant};

/// The cover has room for this many applications.
const NAMES: usize = 3;

/// What a measured text depended on, and its heights.
type Measured = ((String, String, f64, f64), Texts);

#[derive(Default)]
pub(super) struct Notices {
    cards: Rc<VecModel<Notice>>,
    measured: HashMap<NoticeId, Measured>,
    /// Whether the shade shows the list.
    visible: bool,
    /// The same notifications look different now.
    stale: bool,
    banner: Option<Row>,
    applications: Vec<Row>,
    names: bool,
    /// On which the times on the cards were written.
    day: Option<chrono::NaiveDate>,
}

impl Notices {
    pub fn new(sys: &SystemUi<'_>) -> Self {
        let notices = Self::default();
        sys.set_cards(notices.cards.clone().into());
        notices
    }
    /// Icons have been read, or the language is another one.
    pub fn refresh(&mut self) {
        self.stale = true;
    }
}

/// How many of its notifications each application has, the newest first.
fn count(names: impl Iterator<Item = String>) -> Vec<(String, usize)> {
    let mut apps: Vec<(String, usize)> = Vec::new();
    for name in names {
        match apps.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => apps.push((name, 1)),
        }
    }
    apps
}

/// Changes only what differs, so that Slint repaints only that.
fn replace<T: Clone + PartialEq + 'static>(model: &VecModel<T>, next: Vec<T>) {
    while model.row_count() > next.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, item) in next.into_iter().enumerate() {
        match model.row_data(i) {
            None => model.push(item),
            Some(old) if old != item => model.set_row_data(i, item),
            Some(_) => {}
        }
    }
}

impl ShellUi {
    /// The name and the icon of an application from its desktop entry, or else
    /// from what it says itself.
    fn application(&mut self, row: &Row) -> (String, Image) {
        let key = self
            .apps
            .resolve(&row.desktop)
            .or_else(|| self.apps.resolve(&row.app));
        if let Some(key) = key {
            let tile = self.tile(key.0);
            return (tile.title.into(), tile.icon);
        }
        let name = if row.app.is_empty() {
            &row.desktop
        } else {
            &row.app
        };
        let icon = if row.icon.is_empty() {
            Image::default()
        } else {
            self.icons.image(&row.icon)
        };
        (name.clone(), icon)
    }

    fn notice(&mut self, row: &Row) -> Notice {
        let (app, icon) = self.application(row);
        let picture = row.picture.clone().map(Image::from_rgba8);
        Notice {
            id: row.id.0 as i32,
            app: app.into(),
            title: row.title.as_str().into(),
            body: row.body.as_str().into(),
            urgent: row.urgent,
            has_icon: icon.size().width > 0,
            icon,
            has_picture: picture.is_some(),
            picture: picture.unwrap_or_default(),
            group: row.group.as_str().into(),
            clearable: row.clearable,
            ..Default::default()
        }
    }

    fn measure(&self, title: &str, body: &str, width: f64) -> Texts {
        let bar = &self.bar;
        bar.set_ruler_title(title.into());
        bar.set_ruler_body(body.into());
        bar.set_ruler_width(width as f32);
        let height = |s: &str, dp: f32| if s.is_empty() { 0. } else { f64::from(dp) };
        let whole_body = height(body, bar.get_body_height());
        Texts {
            title: height(title, bar.get_title_line()),
            whole_title: height(title, bar.get_title_height()),
            body: whole_body.min(f64::from(bar.get_body_lines())),
            whole_body,
        }
    }

    pub fn show_banner(&mut self, row: Option<&Row>) {
        // The same picture, not only an equal one.
        let pixels = |row: &Row| row.picture.as_ref().map(|p| p.as_bytes().as_ptr());
        let same = |a: &Row, b: &Row| {
            (a.id, &a.title, &a.body, &a.app, a.urgent)
                == (b.id, &b.title, &b.body, &b.app, b.urgent)
                && pixels(a) == pixels(b)
        };
        if match (&self.notices.banner, row) {
            (Some(a), Some(b)) => same(a, b),
            (None, None) => true,
            _ => false,
        } {
            return;
        }
        self.notices.banner = row.cloned();
        let banner = row.map(|row| {
            let texts = self.measure(&row.title, "\n", 1000.);
            Notice {
                title_height: texts.title as f32,
                body_height: self.bar.get_body_lines(),
                ..self.notice(row)
            }
        });
        self.bar
            .global::<SystemUi>()
            .set_banner(banner.unwrap_or_default());
        self.tiles.invalidate(&[Tile::Sprites]);
    }

    /// Whose notifications wait. The cover names the applications if the user
    /// lets it, and never shows more of a message.
    pub fn show_applications(&mut self, rows: &[Row], names: bool) {
        let known = |old: &[Row]| {
            old.len() == rows.len()
                && old
                    .iter()
                    .zip(rows)
                    .all(|(a, b)| (&a.desktop, &a.app, &a.icon) == (&b.desktop, &b.app, &b.icon))
        };
        if known(&self.notices.applications) && self.notices.names == names {
            return;
        }
        self.notices.names = names;
        self.notices.applications = rows.to_vec();
        self.fill_cover();
        let sys = self.bar.global::<SystemUi>();
        // The strip of the status only has the icon.
        if rows.is_empty() != (sys.get_notice_count() == 0) {
            self.tiles.invalidate(&[Tile::Status]);
        }
        sys.set_notice_count(rows.len() as i32);
        self.tiles.invalidate(&[Tile::Shade]);
    }

    fn fill_cover(&mut self) {
        let rows = if self.notices.names {
            self.notices.applications.clone()
        } else {
            vec![]
        };
        let named: Vec<_> = rows.iter().map(|row| self.application(row)).collect();
        let apps = count(named.iter().map(|(name, _)| name.clone()));
        let rest: usize = apps.iter().skip(NAMES).map(|(_, count)| count).sum();
        let shown: Vec<_> = apps
            .into_iter()
            .take(NAMES)
            .map(|(name, count)| {
                let icon = named.iter().find(|(n, _)| *n == name);
                let icon = icon.map(|(_, icon)| icon.clone()).unwrap_or_default();
                CoverApp {
                    name: name.into(),
                    has_icon: icon.size().width > 0,
                    icon,
                    count: count as i32,
                }
            })
            .collect();
        let sys = self.bar.global::<SystemUi>();
        sys.set_cover_apps(shown.as_slice().into());
        sys.set_cover_rest(rest as i32);
    }

    /// Lays the list of the shade out and has Slint paint what has changed.
    pub fn place_notices(&mut self, list: &mut List, visible: bool, now: Instant) {
        let stale = std::mem::take(&mut self.notices.stale);
        if stale {
            self.fill_cover();
            let banner = self.notices.banner.take();
            self.show_banner(banner.as_ref());
            self.tiles.invalidate(&[Tile::Shade]);
        }
        if !visible {
            if std::mem::take(&mut self.notices.visible) {
                list.rest();
            }
            return;
        }
        self.notices.visible = true;
        // The day of a message is written only if it is not today's.
        let today = Some(chrono::Local::now().date_naive());
        if stale || self.notices.day != today {
            self.notices.day = today;
            list.invalidate();
        }
        let a = self.atlas;
        let px = |dp: f32| (f64::from(dp) * a.scale).round() as i32;
        let bar = &self.bar;
        let area = crate::panel::rect(
            px(bar.get_notices_x()),
            px(bar.get_notices_y()),
            px(bar.get_notices_width()),
            a.ph - px(bar.get_notices_y()),
        );
        list.place(area, (a.pw, a.ph), a.scale);
        let mut measured = std::mem::take(&mut self.notices.measured);
        let paint = list.update(now, |row, width| {
            let key = (row.title.clone(), row.body.clone(), width, a.scale);
            match measured.get(&row.id) {
                Some((old, texts)) if *old == key => *texts,
                _ => {
                    let texts = self.measure(&row.title, &row.body, width);
                    measured.insert(row.id, (key, texts));
                    texts
                }
            }
        });
        measured.retain(|id, _| list.rows().iter().any(|r| r.id == *id));
        self.notices.measured = measured;
        if paint {
            self.fill_strip(list);
        }
    }

    fn fill_strip(&mut self, list: &List) {
        let (rows, strip) = (list.rows().clone(), list.strip());
        let scale = self.atlas.scale;
        let dp = |px: i32| (f64::from(px) / scale) as f32;
        let today = chrono::Local::now();
        let old: HashMap<i32, ModelRc<NoticeAction>> = self
            .notices
            .cards
            .iter()
            .filter(|card| card.hidden == 0)
            .map(|card| (card.id, card.actions))
            .collect();
        let cards = list
            .cards()
            .iter()
            .filter(|card| strip.overlaps(card))
            .map(|card| {
                let row = &rows[card.row];
                let mut notice = self.notice(row);
                let line = matches!(card.key, Key::More(_));
                if !line {
                    notice.time = crate::language::moment(self.locale, row.time, today).into();
                    let actions: Vec<_> = row
                        .actions
                        .iter()
                        .map(|(key, label)| NoticeAction {
                            key: key.as_str().into(),
                            label: label.as_str().into(),
                        })
                        .collect();
                    // The same model again keeps the buttons as they are.
                    notice.actions = old
                        .get(&notice.id)
                        .filter(|model| model.iter().eq(actions.iter().cloned()))
                        .cloned()
                        .unwrap_or_else(|| actions.as_slice().into());
                }
                Notice {
                    top: dp(card.top - strip.top),
                    height: dp(card.height),
                    title_height: card.title as f32,
                    body_height: card.body as f32,
                    expandable: card.expandable,
                    open: card.open,
                    first: card.first,
                    last: card.last,
                    hidden: card.hidden as i32,
                    ..notice
                }
            })
            .collect();
        replace(&self.notices.cards, cards);
        let size = (strip.width, strip.height);
        if self.atlas.cards != size {
            self.atlas.cards = size;
            self.tiles.release(Tile::Notices);
        }
        self.tiles.invalidate(&[Tile::Notices]);
    }
}

#[test]
fn applications_are_counted_in_the_order_of_their_newest_message() {
    let names = ["Chat", "Mail", "Chat", "Files"].map(str::to_owned);
    assert_eq!(
        count(names.into_iter()),
        [("Chat".into(), 2), ("Mail".into(), 1), ("Files".into(), 1)]
    );
}

#[test]
fn a_model_reports_only_the_rows_that_differ() {
    let model = VecModel::from(vec![1, 2, 3]);
    replace(&model, vec![1, 5]);
    assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5]);
    replace(&model, vec![1, 5, 6]);
    assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5, 6]);
}
