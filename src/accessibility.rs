use crate::{panel::Panel, shell_ui::Atlas, state::ShellState};
use accesskit::{ActionRequest, NodeId, Rect, TreeUpdate};
use anyhow::{Result, anyhow};
use i_slint_core::accessibility::accesskit_tree::{AccessKitHost, AccessKitTree};
use slint::platform::WindowAdapter;
use smithay::reexports::calloop::{LoopHandle, channel};
use std::{
    cell::Cell,
    collections::HashSet,
    rc::{Rc, Weak},
};

pub enum Event {
    Activate,
    Action(ActionRequest),
    Deactivate,
}
#[derive(Clone)]
struct Bridge(channel::Sender<Event>);
impl accesskit::ActivationHandler for Bridge {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let _ = self.0.send(Event::Activate);
        None
    }
}
impl accesskit::ActionHandler for Bridge {
    fn do_action(&mut self, r: ActionRequest) {
        let _ = self.0.send(Event::Action(r));
    }
}
impl accesskit::DeactivationHandler for Bridge {
    fn deactivate_accessibility(&mut self) {
        let _ = self.0.send(Event::Deactivate);
    }
}
struct Host {
    dirty: Cell<bool>,
}
impl AccessKitHost for Host {
    fn window_has_focus(&self) -> bool {
        true
    }
    fn nodes_dirty(&self) {
        self.dirty.set(true);
    }
    fn focus_dirty(&self) {
        self.dirty.set(true);
    }
}

#[derive(Clone, PartialEq)]
struct View {
    cards: crate::recents::Overlay,
    panel: Panel,
    atlas: Atlas,
    list_inset: i32,
    shelf: i32,
    shade: i32,
    home: bool,
    empty_overview: bool,
    settings: bool,
    locked: bool,
    power: Option<[crate::panel::Rect; 3]>,
    /// Cards of notifications in the atlas and on the output.
    notices: Vec<(crate::panel::Rect, crate::panel::Rect)>,
}
impl View {
    fn from_scene(frame: &crate::layout::ShellFrame) -> Self {
        Self {
            cards: frame.cards,
            panel: frame.panel,
            atlas: frame.atlas,
            list_inset: frame.list_inset,
            shelf: frame.drawer.size.h + frame.raised,
            shade: frame.shade.size.h,
            home: frame.policy.view() == Some(crate::wm::View::Home),
            empty_overview: frame.policy.view() == Some(crate::wm::View::Overview) && frame.empty,
            settings: frame.settings_active,
            locked: frame.cover.is_some() || (frame.immersive && frame.layers.power().is_none()),
            power: frame.layers.power().map(|(_, cells)| cells),
            notices: frame
                .notice_cards()
                .map(|(src, dst, _)| (src, dst))
                .collect(),
        }
    }
    // Slint draws into an atlas. Expose bounds in physical output coordinates.
    fn project(&self, r: Rect) -> Option<Rect> {
        if self.locked {
            return None;
        }
        let a = self.atlas;
        let p = self.panel;
        let (x, y) = ((r.x0 + r.x1) / 2., (r.y0 + r.y1) / 2.);
        let xy = |x: i32, y: i32| (f64::from(x), f64::from(y));
        // The power menu is modal: expose its rows and nothing below them.
        if let Some(cells) = self.power {
            let (src, dst) = crate::power_menu::sources(&a)
                .into_iter()
                .zip(cells)
                .find(|(src, _)| src.contains((x as i32, y as i32)))?;
            let (dx, dy) = xy(dst.loc.x - src.loc.x, dst.loc.y - src.loc.y);
            return Some(Rect::new(r.x0 + dx, r.y0 + dy, r.x1 + dx, r.y1 + dy));
        }
        let (marks, at) = p.marks();
        let [left, top, width, height] = marks.map(|v| f64::from(v) * a.scale);
        let (dx, dy) = if (left..left + width).contains(&x) && (top..top + height).contains(&y) {
            (f64::from(at.loc.x) - left, f64::from(at.loc.y) - top)
        } else if y < (if p.side_status { 64. } else { 32. }) * a.scale && x < 198. * a.scale {
            if x < 80. * a.scale {
                xy(p.clock.loc.x, p.clock.loc.y)
            } else {
                (
                    f64::from(p.indicators.loc.x) - 90. * a.scale,
                    f64::from(p.indicators.loc.y),
                )
            }
        } else if let Some((src, dst)) = self
            .notices
            .iter()
            .find(|(src, _)| src.contains((x as i32, y as i32)))
        {
            xy(dst.loc.x - src.loc.x, dst.loc.y - src.loc.y)
        } else if x >= f64::from(a.shade_x)
            && y >= f64::from(a.shade_y)
            && y < f64::from(a.shade_y + self.shade)
        {
            xy(p.app.loc.x - a.shade_x, p.app.loc.y - a.shade_y)
        } else if self.shade > 0 {
            return None;
        } else if let Some((src, dst)) = self
            .cards
            .sprites
            .iter()
            .flatten()
            .find(|(src, _)| src.contains((x as i32, y as i32)))
        {
            xy(dst.loc.x - src.loc.x, dst.loc.y - src.loc.y)
        } else if self.cards.selected.is_some() {
            return None;
        } else if self.settings
            && a.settings_open
            && x >= f64::from(a.settings_x)
            && y >= f64::from(a.settings_y)
        {
            let dy = y - f64::from(a.settings_y);
            let inset = if dy < f64::from(a.list.top) {
                0
            } else if a.list.contains(dy - f64::from(self.list_inset)) {
                self.list_inset
            } else {
                return None;
            };
            xy(
                p.app.loc.x - a.settings_x,
                p.app.loc.y - a.settings_y - inset,
            )
        } else if x < f64::from(a.pw) && y >= f64::from(a.top) && y < f64::from(a.top + self.shelf)
        {
            xy(p.app.loc.x, p.app.loc.y + a.ph - self.shelf - a.top)
        } else if self.empty_overview
            && self.shelf < a.ph
            && (64. * a.scale..96. * a.scale).contains(&y)
            && (32. * a.scale..f64::from(a.pw)).contains(&x)
        {
            let (src, dst) = a.empty_overview_label(p);
            xy(dst.loc.x - src.loc.x, dst.loc.y - src.loc.y)
        } else if self.home
            && self.shelf < a.ph
            && x < f64::from(a.pw)
            && (96. * a.scale..292. * a.scale).contains(&y)
        {
            let offset = if y < 208. * a.scale {
                18. * a.scale - 96. * a.scale
            } else {
                f64::from(a.pins_top()) - 208. * a.scale
            };
            (f64::from(p.app.loc.x), f64::from(p.app.loc.y) + offset)
        } else {
            return None;
        };
        Some(Rect::new(r.x0 + dx, r.y0 + dy, r.x1 + dx, r.y1 + dy))
    }
}
pub struct Accessibility {
    tree: AccessKitTree,
    adapter: accesskit_unix::Adapter,
    host: Rc<Host>,
    live: bool,
    visible: HashSet<NodeId>,
    view: Option<View>,
}
impl Accessibility {
    pub fn new(
        window: Weak<dyn WindowAdapter>,
        handle: &LoopHandle<'_, ShellState>,
    ) -> Result<Self> {
        let (tx, rx) = channel::channel();
        handle
            .insert_source(rx, |e, _, input| {
                if let channel::Event::Msg(e) = e {
                    input.router.access.push(e);
                    input.requests.request(crate::scheduler::Reason::Layout);
                }
            })
            .map_err(|e| anyhow!("register accessibility input: {e}"))?;
        let host = Rc::new(Host {
            dirty: Cell::new(true),
        });
        let bridge = Bridge(tx);
        let adapter = accesskit_unix::Adapter::new(bridge.clone(), bridge.clone(), bridge);
        Ok(Self {
            tree: AccessKitTree::new(window, host.clone()),
            adapter,
            host,
            live: false,
            visible: HashSet::new(),
            view: None,
        })
    }
    pub fn event(&mut self, event: Event, window: &slint::Window, locked: bool) {
        match event {
            Event::Activate => {
                self.live = true;
                self.host.dirty.set(true);
                self.adapter.update_window_focus_state(true);
            }
            Event::Deactivate => {
                self.live = false;
                self.visible.clear();
                self.tree.clear_text_state();
            }
            Event::Action(r) if !locked && self.visible.contains(&r.target_node) => {
                if let Some(action) = self.tree.handle_request(r) {
                    action.invoke(window);
                }
                self.host.dirty.set(true);
            }
            _ => {}
        }
    }
    pub fn update(&mut self, shell: &ShellState) {
        if !self.live {
            return;
        }
        let shown = shell.shown();
        let mut view = if let Some(frame) = shown.as_ref().and_then(|s| s.shell.as_ref()) {
            View::from_scene(frame)
        } else if let Some(old) = self.view.clone() {
            View {
                locked: true,
                ..old
            }
        } else {
            self.visible.clear();
            return;
        };
        let live = shell.policy();
        view.locked |= live.view().is_none()
            || matches!(live.scope(), crate::policy::Scope::Power(_)) != view.power.is_some();
        let panel = view.panel;
        if !self.host.dirty.replace(false) && self.view.as_ref() == Some(&view) {
            return;
        }
        self.view = Some(view.clone());
        let bounds = Rect::new(
            0.,
            0.,
            panel.output_size.w.into(),
            panel.output_size.h.into(),
        );
        self.adapter.set_root_window_bounds(bounds, bounds);
        self.adapter.update_if_active(|| {
            let mut update = self.tree.build_new_tree();
            let root = update.tree.as_ref().unwrap().root;
            self.visible.clear();
            if view.locked {
                update.nodes.retain(|(id, _)| *id == root);
                update.nodes[0].1.set_children(Vec::<NodeId>::new());
            }
            for (id, node) in &mut update.nodes {
                if node.role() == accesskit::Role::PasswordInput {
                    node.clear_value();
                }
                if *id == root {
                    node.set_bounds(bounds);
                    node.set_label("Cheetah Shell");
                    continue;
                }
                if let Some(r) = node.bounds().and_then(|r| view.project(r)) {
                    node.set_bounds(r);
                    if !node.is_hidden() {
                        self.visible.insert(*id);
                    }
                } else if node.children().is_empty() || view.locked {
                    node.set_hidden();
                }
            }
            if !self.visible.contains(&update.focus) {
                update.focus = root;
            }
            update
        });
    }
}
