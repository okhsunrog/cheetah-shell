//! Wayland geometry, mapping identity and transient relationships.
//! Navigation remains in WindowManager.
use super::Server;
use crate::{
    panel::{Panel, Rect},
    wm::{WindowId, WindowManager},
};
use smithay::{
    desktop::utils::bbox_from_surface_tree,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Rectangle},
    wayland::{
        compositor::with_states,
        shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData},
    },
};
use std::{cell::Cell, collections::HashMap};
#[derive(Default)]
pub(super) struct Windows {
    ids: HashMap<WlSurface, WindowId>,
    last_id: u64,
    pub dirty: bool,
    revision: u64,
    pub(super) dialogs: Dialogs,
}
impl Windows {
    /// Dialogs belong to the window they were opened from.
    pub(super) fn root<'a>(&'a self, surface: &'a WlSurface) -> &'a WlSurface {
        self.dialogs
            .groups
            .iter()
            .find_map(|(root, children)| children.contains(surface).then_some(root))
            .unwrap_or(surface)
    }

    pub(super) fn root_id(&self, surface: &WlSurface) -> Option<WindowId> {
        self.ids.get(self.root(surface)).copied()
    }

    pub fn contains(&self, surface: &WlSurface) -> bool {
        self.ids.contains_key(surface)
    }

    pub fn map(&mut self, surface: &WlSurface) {
        self.ids.entry(surface.clone()).or_insert_with(|| {
            self.last_id += 1;
            self.dirty = true;
            WindowId(self.last_id)
        });
    }
}
pub fn app_id(s: &WlSurface) -> Option<String> {
    with_states(s, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()?
            .lock()
            .ok()?
            .app_id
            .clone()
    })
}
/// How a window shares the output with the shell.
#[derive(Clone, Copy, Default)]
pub struct Room {
    pub edge_to_edge: bool,
    /// The bottom of the caret in the window, if it is typed into.
    pub caret: Option<f64>,
    /// The client keeps clear of the keyboard itself. It only has to hear how
    /// much of the window that covers.
    pub informed: bool,
}
impl Room {
    pub fn of(surface: &WlSurface) -> Self {
        with_states(surface, |state| {
            state
                .data_map
                .get::<Cell<Self>>()
                .map(Cell::get)
                .unwrap_or_default()
        })
    }
    pub(super) fn change(surface: &WlSurface, change: impl FnOnce(&mut Self)) {
        with_states(surface, |state| {
            let cell = state.data_map.get_or_insert(Cell::<Self>::default);
            let mut room = cell.get();
            change(&mut room);
            cell.set(room);
        });
    }
    /// The caret, if the window makes room for the keyboard to show it.
    pub fn yields(self) -> Option<f64> {
        self.caret.filter(|_| !self.informed)
    }
    /// The height under the keyboard, for a window that does not.
    pub(super) fn covered(self, panel: &Panel) -> i32 {
        if self.caret.is_none() || !self.informed {
            return 0;
        }
        let whole = panel.client_area(self.edge_to_edge);
        whole.size.h - panel.typing_area(self.edge_to_edge).size.h
    }
    pub fn area(self, panel: &Panel) -> Rect {
        if self.yields().is_some() {
            panel.typing_area(self.edge_to_edge)
        } else {
            panel.client_area(self.edge_to_edge)
        }
    }
}
pub fn edge_to_edge(surface: &WlSurface) -> bool {
    Room::of(surface).edge_to_edge
}
pub fn window_geometry(surface: &WlSurface) -> Rectangle<i32, Logical> {
    let bbox = bbox_from_surface_tree(surface, (0, 0));
    with_states(surface, |state| {
        state
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    })
    .and_then(|geo| geo.intersection(bbox))
    .unwrap_or(bbox)
}

/// Transient toplevels share their parent's card. Origins are relative to the
/// root window geometry, so the same positions drive composition and input.
#[derive(Default)]
pub struct Dialogs {
    groups: HashMap<WlSurface, Vec<WlSurface>>,
    modal: HashMap<WlSurface, WlSurface>,
}
impl Dialogs {
    pub fn get(&self, root: &WlSurface) -> Option<&[WlSurface]> {
        self.groups.get(root).map(Vec::as_slice)
    }
    pub fn modal(&self, root: &WlSurface) -> Option<&WlSurface> {
        self.modal.get(root)
    }
}

fn is_modal(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        data.data_map
            .get::<XdgToplevelSurfaceData>()
            .is_some_and(|state| state.lock().is_ok_and(|s| s.modal))
    })
}

// The parent graph is normally acyclic (enforced by XDG). Keep traversal
// bounded even across foreign-parent imports and simultaneous unmaps.
fn ancestors<'a>(
    surface: &'a WlSurface,
    parents: &'a HashMap<WlSurface, WlSurface>,
) -> impl Iterator<Item = &'a WlSurface> {
    std::iter::successors(Some(surface), |p| parents.get(*p)).take(parents.len() + 1)
}

pub fn window_stack(
    root: &WlSurface,
    dialogs: &Dialogs,
) -> Vec<(WlSurface, smithay::utils::Point<i32, Logical>)> {
    let area = window_geometry(root);
    let mut stack = Vec::new();
    if let Some(children) = dialogs.get(root) {
        for child in children.iter().rev() {
            let g = window_geometry(child);
            let xy = (
                (area.size.w - g.size.w) / 2 - g.loc.x,
                (area.size.h - g.size.h) / 2 - g.loc.y,
            );
            stack.push((child.clone(), xy.into()));
        }
    }
    stack.push((root.clone(), (0 - area.loc.x, 0 - area.loc.y).into()));
    stack
}

impl Server {
    pub fn topology_revision(&self) -> u64 {
        self.windows.revision
    }

    pub(super) fn window_root<'a>(&'a self, surface: &'a WlSurface) -> &'a WlSurface {
        self.windows.root(surface)
    }

    pub fn dialogs(&self) -> &Dialogs {
        &self.windows.dialogs
    }
    pub fn request_close(&mut self, surface: &WlSurface, now: std::time::Instant) {
        let top = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
            .cloned();
        if let Some(top) = top {
            top.send_close();
            self.ask_whether_alive(&top, now);
        }
    }
    pub(super) fn unmap(&mut self, surface: &WlSurface) {
        self.surface_gone(surface);
        if self.windows.ids.remove(surface).is_some() {
            if let Some(output) = &self.output {
                output.leave(surface);
            }
            self.layout.remove(surface);
            self.windows.dirty = true;
        }
    }

    /// The order comes from XDG. Do not rebuild parent chains on frame-only commits.
    pub fn sync_tasks(&mut self, wm: &mut WindowManager<WlSurface>, expanding: bool) -> bool {
        if !self.windows.dirty || (expanding && wm.tasks().iter().all(|t| t.surface().is_none())) {
            return false;
        }
        self.windows.dirty = false;
        self.windows.revision = self.windows.revision.wrapping_add(1);
        let mapped: Vec<_> = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .filter(|t| self.windows.ids.contains_key(t.wl_surface()))
            .collect();
        let parents = mapped
            .iter()
            .filter_map(|top| {
                let parent = top.parent()?;
                self.windows
                    .ids
                    .contains_key(&parent)
                    .then(|| (top.wl_surface().clone(), parent))
            })
            .collect::<HashMap<_, _>>();
        let mut roots = Vec::new();
        let mut dialogs = Dialogs::default();
        for top in mapped {
            let surface = top.wl_surface();
            let root = ancestors(surface, &parents).last().unwrap();
            if root == surface {
                roots.push((self.windows.ids[surface], surface.clone()));
            } else {
                dialogs
                    .groups
                    .entry(root.clone())
                    .or_default()
                    .push(surface.clone());
                if is_modal(surface) {
                    dialogs.modal.insert(root.clone(), surface.clone());
                }
            }
        }
        // A modal and its descendants form the front group even when a
        // non-modal sibling was created later. Descendants stay above parents.
        for (root, children) in &mut dialogs.groups {
            let modal = dialogs.modal.get(root);
            children.sort_by_cached_key(|surface| {
                let mut front = false;
                let mut depth = 0;
                for ancestor in ancestors(surface, &parents) {
                    front |= Some(ancestor) == modal;
                    depth += 1;
                }
                (front, depth)
            });
        }
        if let Some(active) = &self.active
            && dialogs.modal(active) != self.windows.dialogs.modal(active)
        {
            self.touch_revoked = true;
            self.clear_focus();
        }
        self.windows.dialogs = dialogs;
        wm.sync(roots)
    }
}
