use crate::wm::TaskId;
use crate::{
    launcher::SETTINGS_ID,
    panel::{Panel, Rect, rect},
    server::app_id,
    server::edge_to_edge,
    shell_ui::{AppTile, Header, ShellUi},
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
    pub(crate) app: Rect,
}

#[derive(Clone, Copy)]
pub struct CardHit {
    slot: usize,
    task: TaskId,
    source: Rect,
    point: [f64; 2],
}
impl CardHit {
    pub fn task(&self) -> TaskId {
        self.task
    }
    pub fn resolve(self, current: &Overlay) -> Option<[f64; 2]> {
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
    pub app: Option<usize>,
    pub id: Option<String>,
    expanded: bool,
    edge: bool,
    pinned: bool,
}

impl Card {
    fn tile(&self, ui: &mut ShellUi) -> AppTile {
        if let Some(i) = self.app {
            return ui.tile(i);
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
        let id = match entry.surface() {
            Some(s) => app_id(s).filter(|s| !s.trim().is_empty()),
            None => Some(SETTINGS_ID.to_owned()),
        };
        let app = id
            .as_ref()
            .and_then(|id| ui.apps.iter().position(|a| a.id.eq_ignore_ascii_case(id)));
        let edge = entry.surface().is_some_and(edge_to_edge);
        let pinned = app.is_some_and(|i| ui.pins.contains(&ui.apps[i].id));
        cards.push(Card {
            task,
            index,
            app,
            id,
            edge,
            pinned,
            expanded: overlay.selected == Some(task),
        });
    }
    let a = ui.atlas;
    let px = |dp: f64| (dp * a.scale).round() as i32;
    let pill_width = (f64::from(a.pw) * lift.card_scale() / a.scale - 16.).clamp(94., 158.);
    let changed = cards != ui.headers || ui.bar.get_pill_width() != pill_width as f32;
    if changed {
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
            let inset =
                tasks[card.index].surface().is_some() && card.id.as_deref().is_some_and(valid_id);
            ui.bar.set_menu_pinnable(card.app.is_some());
            ui.bar.set_menu_pinned(card.pinned);
            ui.bar.set_menu_full(ui.pins.len() >= 5);
            ui.bar.set_menu_inset(inset);
            ui.bar.set_menu_edge(card.edge);
            let rows = 1 + i32::from(inset) + i32::from(card.app.is_some());
            let h = px(48. * f64::from(rows));
            let max_x = panel.app.loc.x + a.pw - width - px(6.);
            let max_y = panel.app.loc.y + a.ph - a.overview_shelf() - h - px(50.);
            left = x.min(max_x).max(panel.app.loc.x);
            top = y.min(max_y).max(panel.app.loc.y);
            overlay.owners[3] = Some(card.task);
            overlay.sprites[3] = Some((
                rect(atlas_x, px(134.), width, h),
                rect(left, top + px(43.), width, h),
            ));
        }
        let src = rect(atlas_x, px(1. + 44. * slot as f64), width, px(40.));
        let dst = rect(left, top, width, src.size.h);
        if dst.overlaps(panel.app) {
            overlay.owners[slot] = Some(card.task);
            overlay.sprites[slot] = Some((src, dst));
        }
    }
    changed
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.starts_with('#') && !id.chars().any(char::is_control)
}

pub fn toggle_inset(id: &str) -> anyhow::Result<()> {
    use std::{
        fs,
        io::{ErrorKind, Write},
    };
    anyhow::ensure!(valid_id(id), "invalid application ID");
    let path = crate::shell_ui::config_file("edge-to-edge")
        .ok_or_else(|| anyhow::anyhow!("missing configuration directory"))?;
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let directory = fs::File::open(dir)?;
    directory.lock()?;
    let old = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut next = tempfile::NamedTempFile::new_in(dir)?;
    let mut found = false;
    for line in old.lines() {
        if line.trim() == id {
            found = true;
        } else {
            writeln!(next, "{line}")?;
        }
    }
    if !found {
        writeln!(next, "{id}")?;
    }
    next.persist(path)?;
    Ok(())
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
