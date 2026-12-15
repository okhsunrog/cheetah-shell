//! Wayland geometry, mapping identity and transient relationships.
//! Navigation remains in WindowManager.
use super::Server;
use crate::wm::{WindowId, WindowManager};
use smithay::{
    desktop::utils::bbox_from_surface_tree,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Rectangle},
    wayland::{
        compositor::with_states,
        shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData},
    },
};
use std::collections::HashMap;
#[derive(Default)]
pub(super) struct Windows {
    ids: HashMap<WlSurface, WindowId>,
    last_id: u64,
    pub dirty: bool,
    pub(super) dialogs: Dialogs,
}
impl Windows {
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
#[derive(Default)]
pub(super) struct EdgeToEdge(pub std::cell::Cell<bool>);
pub fn edge_to_edge(surface: &WlSurface) -> bool {
    smithay::wayland::compositor::with_states(surface, |state| {
        state
            .data_map
            .get::<EdgeToEdge>()
            .is_some_and(|flag| flag.0.get())
    })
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
pub type Dialogs = std::collections::HashMap<WlSurface, Vec<WlSurface>>;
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
    pub fn dialogs(&self) -> &Dialogs {
        &self.windows.dialogs
    }
    pub fn request_close(&self, surface: &WlSurface) {
        if let Some(top) = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
        {
            top.send_close();
        }
    }
    pub(super) fn unmap(&mut self, surface: &WlSurface) {
        self.surface_gone(surface);
        if self.windows.ids.remove(surface).is_some() {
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
        let mapped: Vec<_> = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .filter(|t| self.windows.ids.contains_key(t.wl_surface()))
            .collect();
        let mut roots = vec![];
        self.windows.dialogs.clear();
        for top in &mapped {
            let mut parent = *top;
            for _ in 0..mapped.len() {
                let Some(next) = parent
                    .parent()
                    .and_then(|p| mapped.iter().find(|t| t.wl_surface() == &p))
                else {
                    break;
                };
                parent = *next;
            }
            if parent == *top {
                roots.push((self.windows.ids[top.wl_surface()], top.wl_surface().clone()));
            } else {
                self.windows
                    .dialogs
                    .entry(parent.wl_surface().clone())
                    .or_default()
                    .push(top.wl_surface().clone());
            }
        }
        if let Some(output) = &self.output {
            for old in wm.tasks().iter().filter_map(|t| t.surface()) {
                if !roots.iter().any(|(_, s)| s == old) {
                    output.leave(old);
                }
            }
            for (_, new) in &roots {
                if wm.find_window(|s| s == new).is_none() {
                    output.enter(new);
                }
            }
        }
        wm.sync(roots)
    }
}
