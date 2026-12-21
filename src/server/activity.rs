//! Deliver the compositor's visibility decision as an xdg-shell hint.
//! This state-only configure must never create a layout barrier.
use super::Server;
use crate::lifecycle::Visibility;
use smithay::reexports::{
    wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    wayland_server::{Resource, protocol::wl_surface::WlSurface},
};

impl Server {
    /// A process may open several Wayland connections and launch helpers
    /// with windows of their own. PIDs are used only to veto reclaim.
    pub fn other_window_processes(&self, owner: u32) -> std::collections::HashSet<u32> {
        self.xdg
            .toplevel_surfaces()
            .iter()
            .map(|top| top.wl_surface().clone())
            .chain(self.layer_roots())
            .chain(self.inhibitors.iter().cloned())
            .filter_map(|s| s.client()?.get_credentials(&self.dh).ok())
            .filter_map(|peer| u32::try_from(peer.pid).ok())
            .filter(|pid| *pid != owner)
            .collect()
    }

    pub fn publish_visibility(&self, visibility: &Visibility) {
        for top in self.xdg.toplevel_surfaces() {
            let surface = top.wl_surface();
            if top.version() < 6
                || !top.is_initial_configure_sent()
                || !self.windows.contains(surface)
            {
                continue;
            }
            let Some(root) = self.windows.root_id(surface) else {
                continue;
            };
            let Some(activity) = visibility.get(root) else {
                continue;
            };
            let changed = top.with_pending_state(|pending| {
                if activity.hidden() {
                    pending.states.set(State::Suspended)
                } else {
                    pending.states.unset(State::Suspended)
                }
            });
            if changed {
                top.send_pending_configure();
            }
        }
    }

    /// Be conservative about a client doing work in the background. An
    /// inhibitor on a popup or subsurface protects the entire client.
    pub fn inhibits_reclaim(&self, surface: &WlSurface) -> bool {
        if self.inhibitors.is_empty() {
            return false;
        }
        let Some(client) = surface.client() else {
            return true;
        };
        self.inhibitors
            .iter()
            .any(|s| s.client().is_some_and(|c| c.id() == client.id()))
    }
}
