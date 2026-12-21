use crate::services::preferences::valid_id;
use crate::wm::{AppKey, TaskId};
use crate::{
    launcher::SETTINGS_ID,
    panel::{Panel, Rect, rect},
    server::app_id,
    server::edge_to_edge,
    shell_ui::{AppTile, CardAction, Header, ShellUi},
    state::ShellState,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Overlay {
    pub selected: Option<TaskId>,
    // Three consecutive cards can intersect the output. The fourth sprite
    // holds the action menu for the selected one.
    pub sprites: [Option<(Rect, Rect)>; 4],
    pub owners: [Option<TaskId>; 4],
    // A name or capability change can replace a menu row in place.
    // Following the task and rectangle alone is insufficient in that case.
    pub(crate) menu_revision: u64,
    pub(crate) app: Rect,
}

#[derive(Clone, Copy)]
pub struct CardHit {
    slot: usize,
    task: TaskId,
    menu_revision: Option<u64>,
    source: Rect,
    point: [f64; 2],
}
impl CardHit {
    pub fn task(&self) -> TaskId {
        self.task
    }
    pub fn resolve(self, current: &Overlay) -> Option<[f64; 2]> {
        if self.menu_revision.is_some_and(|revision| {
            current.selected != Some(self.task) || current.menu_revision != revision
        }) {
            return None;
        }
        let (src, _) = current.sprites[self.slot]?;
        (current.owners[self.slot] == Some(self.task) && src == self.source).then_some(self.point)
    }
}
impl Overlay {
    pub fn hit(&self, point: [f64; 2]) -> Option<CardHit> {
        let w = f64::from(self.app.size.w);
        let h = f64::from(self.app.size.h);
        let x = self.app.loc.x + (point[0] * w).floor() as i32;
        let y = self.app.loc.y + (point[1] * h).floor() as i32;
        self.sprites
            .iter()
            .enumerate()
            .rev()
            .find_map(|(slot, sprite)| {
                let (src, dst) = sprite.as_ref()?;
                if !dst.contains((x, y)) {
                    return None;
                }
                Some(CardHit {
                    slot,
                    menu_revision: (slot == 3).then_some(self.menu_revision),
                    task: self.owners[slot]?,
                    source: *src,
                    point: [
                        f64::from(x - dst.loc.x + src.loc.x) / w,
                        f64::from(y - dst.loc.y + src.loc.y) / h,
                    ],
                })
            })
    }
}

#[derive(PartialEq)]
pub struct Card {
    pub task: TaskId,
    index: usize,
    pub app: Option<AppKey>,
    pub id: Option<String>,
    pub reopen: bool,
    pub actions: Vec<CardAction>,
    expanded: bool,
    edge: bool,
    pinned: bool,
    full: bool,
}

impl Card {
    fn tile(&self, ui: &mut ShellUi) -> AppTile {
        if let Some(i) = self.app {
            return ui.tile(i.0);
        }
        let fallback = ui.bar.get_window_title();
        let name = self
            .id
            .as_deref()
            .and_then(|id| id.rsplit('.').next())
            .unwrap_or(&fallback);
        AppTile {
            app_index: -1,
            title: name.into(),
            initial: name.chars().take(1).collect::<String>().into(),
            ..Default::default()
        }
    }
}

/// Physical bounds shared by live clients, built-in tasks, header hit
/// regions and the rounded mask. Ease out the client's reserved bottom
/// inset during the lift so both types of card share the same center.
pub fn bounds(
    lift: &crate::gesture::Lift,
    panel: &Panel,
    index: usize,
    client: Option<&WlSurface>,
) -> Rect {
    let area = panel.app;
    let client = client.map_or(area, |s| panel.client_area(edge_to_edge(s)));
    let zoom = lift.scale();
    // At rest use the client's exact work area. In Overview center the
    // reduced card regardless of the edge carrying an exclusive layer.
    let inset = |offset: i32, gap: i32| {
        let from = f64::from(offset);
        zoom * (from + (f64::from(gap) * 0.5 - from) * lift.progress.clamp(0., 1.))
    };
    let dx = inset(client.loc.x - area.loc.x, area.size.w - client.size.w);
    let dy = inset(client.loc.y - area.loc.y, area.size.h - client.size.h);
    rect(
        area.loc.x
            + ((lift.center_x(index) - zoom / 2.) * f64::from(area.size.w) + dx).round() as i32,
        area.loc.y + (lift.card_top(index) * f64::from(area.size.h) + dy).round() as i32,
        (zoom * f64::from(client.size.w)).round().max(1.) as i32,
        (zoom * f64::from(client.size.h)).round().max(1.) as i32,
    )
}

pub fn update(input: &mut ShellState, ui: &mut ShellUi, panel: &Panel) -> bool {
    let lift = &input.wm.lift;
    let overlay = &mut input.cards;
    overlay.sprites = [None; 4];
    overlay.owners = [None; 4];
    if !lift.in_overview()
        || lift.is_empty()
        || input.shade.position > 0.
        || input.drawer.position > 0.
        || input.opening.is_some()
    {
        overlay.selected = None;
        return false;
    }
    let tasks = input.wm.tasks();
    let count = tasks.len();
    let focus = (lift.row.round() as usize).min(count - 1);
    let mut cards = Vec::with_capacity(3);
    for (index, entry) in tasks
        .iter()
        .enumerate()
        .take(focus + 2)
        .skip(focus.saturating_sub(1))
    {
        let task = entry.id;
        let registered = entry
            .reopen()
            .map(|c| c.app)
            .or_else(|| entry.window_id().and_then(|w| input.apps.owner(w)));
        let id = match &entry.content {
            crate::wm::Content::Window(_, s) => app_id(s).filter(|s| !s.trim().is_empty()),
            crate::wm::Content::Settings => Some(SETTINGS_ID.to_owned()),
            crate::wm::Content::Reopen(card) => Some(ui.apps[card.app.0].id.clone()),
        };
        let app = registered.or_else(|| {
            matches!(entry.content, crate::wm::Content::Settings)
                .then(|| ui.apps.iter().position(|a| a.id == SETTINGS_ID))
                .flatten()
                .map(AppKey)
        });
        let edge = entry.surface().is_some_and(edge_to_edge);
        let pinned = app.is_some_and(|i| ui.pins.contains(&ui.apps[i.0].id));
        let mut actions = Vec::new();
        if overlay.selected == Some(task) {
            if entry.reopen().is_some() {
                actions.push(CardAction::Reopen);
            } else if input.playground.is_none()
                && entry.surface().is_some()
                && app.is_some_and(|i| ui.apps[i.0].supports_new_window())
            {
                actions.push(CardAction::NewWindow);
            }
            if app.is_some() {
                actions.push(CardAction::Pin);
            }
            if entry.surface().is_some() && id.as_deref().is_some_and(valid_id) {
                actions.push(CardAction::Inset);
            }
            actions.push(CardAction::Close);
        }
        cards.push(Card {
            actions,
            task,
            index,
            app,
            id,
            reopen: entry.reopen().is_some(),
            edge,
            pinned,
            full: ui.pins.len() >= 5,
            expanded: overlay.selected == Some(task),
        });
    }
    let a = ui.atlas;
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let pill_width = (f64::from(a.pw) * lift.card_scale() / a.scale - 16.).clamp(94., 158.);
    let changed = cards != ui.headers || ui.bar.get_pill_width() != pill_width as f32;
    if changed {
        if cards.iter().find(|c| c.expanded) != ui.headers.iter().find(|c| c.expanded) {
            overlay.menu_revision = overlay.menu_revision.wrapping_add(1);
        }
        let headers: Vec<_> = cards
            .iter()
            .map(|card| Header {
                task: card.task.0,
                tile: card.tile(ui),
                expanded: card.expanded,
            })
            .collect();
        ui.bar.set_headers(headers.as_slice().into());
        ui.bar.set_pill_width(pill_width as f32);
        let actions = cards
            .iter()
            .find(|c| c.expanded)
            .map_or(&[][..], |c| c.actions.as_slice());
        ui.bar.set_menu_actions(actions.into());
        ui.bar.set_menu_task(overlay.selected.map_or(-1, |i| i.0));
        ui.headers = cards;
    }
    overlay.app = panel.app;
    let atlas_x = a.pw.max(px(240.)) + px(286.);
    for (slot, card) in ui.headers.iter().enumerate() {
        if overlay.selected.is_some() && !card.expanded {
            continue;
        }
        let bounds = bounds(lift, panel, card.index, tasks[card.index].surface());
        let x = bounds.loc.x + px(8.);
        let y = bounds.loc.y + px(8.);
        let width = px(if card.expanded { 196. } else { pill_width });
        let mut left = x;
        let mut top = y;
        if card.expanded {
            ui.bar.set_menu_pinned(card.pinned);
            ui.bar.set_menu_full(card.full);
            ui.bar.set_menu_reopen(card.reopen);
            ui.bar.set_menu_edge(card.edge);
            let h = px(48. * card.actions.len() as f64);
            let max_x = panel.app.loc.x + a.pw - width - px(6.);
            let max_y = panel.app.loc.y + a.ph - a.overview_shelf() - h - px(50.);
            left = x.min(max_x).max(panel.app.loc.x);
            top = y.min(max_y).max(panel.app.loc.y);
            overlay.owners[3] = Some(card.task);
            overlay.sprites[3] = Some((
                rect(atlas_x, px(44.), width, h),
                rect(left, top + px(43.), width, h),
            ));
        }
        let row = if card.expanded { 0 } else { slot };
        let src = rect(atlas_x, px(1. + 44. * row as f64), width, px(40.));
        let dst = rect(left, top, width, src.size.h);
        if dst.overlaps(panel.app) {
            overlay.owners[slot] = Some(card.task);
            overlay.sprites[slot] = Some((src, dst));
        }
    }
    changed
}

#[test]
fn replacing_menu_actions_cancels_a_press_even_at_the_same_position() {
    let mut overlay = Overlay {
        selected: Some(TaskId(8)),
        app: rect(0, 40, 400, 800),
        ..Default::default()
    };
    overlay.owners[3] = overlay.selected;
    overlay.sprites[3] = Some((rect(400, 44, 196, 144), rect(50, 120, 196, 144)));
    let down = overlay.hit([0.25, 0.125]).unwrap();
    assert!(down.resolve(&overlay).is_some());
    overlay.menu_revision += 1;
    assert_eq!(down.resolve(&overlay), None);
}

#[test]
fn header_tap_follows_motion_but_never_a_reused_sprite() {
    let mut overlay = Overlay {
        app: rect(0, 40, 400, 800),
        ..Default::default()
    };
    overlay.owners[0] = Some(TaskId(7));
    let src = rect(400, 0, 100, 40);
    overlay.sprites[0] = Some((src, rect(50, 120, 100, 40)));
    let hit = overlay.hit([0.25, 0.125]).unwrap();
    overlay.sprites[0] = Some((src, rect(150, 120, 100, 40)));
    assert_eq!(hit.resolve(&overlay), Some([1.125, 0.025]));
    overlay.owners[0] = Some(TaskId(8));
    assert_eq!(hit.resolve(&overlay), None);
}
