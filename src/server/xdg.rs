//! XDG configure policy and popup grabs.
use super::{Room, Server, app_id, keyboard::insets, surfaces::send_scale, window_geometry};
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::with_states;
use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode, shell::server::xdg_toplevel,
        },
        wayland_server::protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, Serial, Size},
    wayland::shell::xdg::{
        PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
        XdgShellState, decoration::XdgDecorationHandler,
    },
};
impl Server {
    pub fn set_edge_apps(&mut self, rules: std::collections::HashSet<String>) -> bool {
        if self.edge_apps == rules {
            return false;
        }
        self.edge_apps = rules;
        self.configure_windows();
        true
    }
    pub fn configure_work_area(&mut self, panel: &crate::panel::Panel) {
        if self.panel.as_ref() != Some(panel) {
            if self.panel.is_some_and(|p| p.app != panel.app) {
                self.cancel_touch();
                self.frames.borrow_mut().invalidate();
            }
            let rescaled = self
                .panel
                .is_none_or(|p| p.pixels_per_logical != panel.pixels_per_logical);
            self.panel = Some(*panel);
            self.lock
                .configure(panel.output_size, panel.pixels_per_logical);
            self.configure_windows();
            if rescaled {
                self.rescale(panel.pixels_per_logical);
            }
        }
    }
    /// A toplevel tree takes its scale with each configure. Popups, layer
    /// surfaces and the lock surface otherwise keep the one they were
    /// created with across a change of resolution or display scale.
    fn rescale(&self, scale: f64) {
        let mut trees: Vec<_> = self.lock.surface().cloned().into_iter().collect();
        trees.extend(self.layer_roots());
        let roots: Vec<_> = self
            .xdg
            .toplevel_surfaces()
            .iter()
            .map(|top| top.wl_surface().clone())
            .chain(trees.iter().cloned())
            .collect();
        for root in &roots {
            trees.extend(
                smithay::desktop::PopupManager::popups_for_surface(root)
                    .map(|(popup, _)| popup.wl_surface().clone()),
            );
        }
        for tree in &trees {
            smithay::desktop::utils::with_surfaces_surface_tree(tree, |surface, data| {
                send_scale(surface, data, scale)
            });
        }
    }
    // The phone tiles ordinary windows to the work area. Maximization
    // remains an independent client request, including before first commit.
    fn set_maximized(&self, top: &ToplevelSurface, enabled: bool) {
        let maximize = enabled && top.parent().is_none();
        top.with_pending_state(|s| {
            if maximize {
                s.states.set(xdg_toplevel::State::Maximized);
            } else {
                s.states.unset(xdg_toplevel::State::Maximized);
            }
        });
        if top.is_initial_configure_sent() {
            top.send_configure();
        }
    }

    fn set_fullscreen(&mut self, top: &ToplevelSurface, enabled: bool) {
        let changed = self.layout.requested(top.wl_surface()) != enabled;
        self.layout.request_fullscreen(top.wl_surface(), enabled);
        self.buffers.update_feedback(top.wl_surface(), enabled);
        top.with_pending_state(|s| {
            if enabled {
                s.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                s.states.unset(xdg_toplevel::State::Fullscreen);
            }
        });
        self.configure_window(top);
        if top.is_initial_configure_sent() {
            let serial = top.send_configure();
            if changed {
                self.layout.configure(top.wl_surface(), serial);
            }
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    pub(super) fn configure_windows(&mut self) {
        for top in self.xdg.toplevel_surfaces() {
            self.configure_window(top);
            if top.is_initial_configure_sent()
                && let Some(serial) = top.send_pending_configure()
                && self.windows.contains(top.wl_surface())
            {
                self.layout.configure(top.wl_surface(), serial);
            }
        }
    }

    pub fn layout_ready(
        &mut self,
        shell: &crate::state::ShellState,
        work: &mut crate::scheduler::Requests,
        now: std::time::Instant,
    ) -> bool {
        let lift = &shell.wm.lift;
        let tasks = shell.wm.tasks();
        let visible = |surface: &WlSurface| {
            tasks.iter().enumerate().any(|(i, task)| {
                let Some(root) = task.surface() else {
                    return false;
                };
                shell.card_visible(i)
                    && (root == surface
                        || self
                            .windows
                            .dialogs
                            .get(root)
                            .is_some_and(|children| children.contains(surface)))
            })
        };
        let interactive = shell.covered()
            || lift.animating()
            || shell.shade.animating()
            || shell.drawer.animating()
            || shell.router.shell_gesture();
        self.layout.ready(now, work, visible, interactive)
    }
    pub(super) fn configure_window(&self, top: &ToplevelSurface) {
        let edge = app_id(top.wl_surface()).is_some_and(|id| self.edge_apps.contains(&id));
        Room::change(top.wl_surface(), |room| room.edge_to_edge = edge);
        let Some(panel) = self.panel else { return };
        let panel = if self.layout.requested(top.wl_surface()) {
            panel.fullscreen()
        } else {
            panel
        };
        let Size {
            w: width,
            h: height,
            ..
        } = panel.client_area(edge).size;
        // A dialog has the room of its window.
        let room = Room::of(self.window_root(top.wl_surface()));
        let covered = room.covered(&panel);
        let room = room.area(&panel).size.h;
        let (min, max) = with_states(top.wl_surface(), |state| {
            let mut cached = state.cached_state.get::<SurfaceCachedState>();
            let hints = cached.current();
            (hints.min_size, hints.max_size)
        });
        let scale = panel
            .pixels_per_logical
            .min(f64::from(width) / f64::from(min.w.max(1)))
            .min(f64::from(height) / f64::from(min.h.max(1)));
        insets::tell(
            top.wl_surface(),
            (f64::from(covered) / scale).round() as u32,
        );
        let axis = |px: i32, min: i32, max: i32| {
            let size = (f64::from(px) / scale).round().max(1.) as i32;
            size.clamp(
                min.max(1),
                if max > 0 {
                    max.max(min).max(1)
                } else {
                    i32::MAX
                },
            )
        };
        // A keyboard makes no window smaller than it can be. It moves instead.
        let size = (axis(width, min.w, max.w), axis(room, min.h, max.h));
        let dialog = top.parent().is_some();
        top.with_pending_state(|s| {
            let bounds = Size::from(size);
            s.bounds = Some(bounds);
            s.size = (!dialog).then_some(bounds);
            for flag in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if dialog {
                    s.states.unset(flag);
                } else {
                    s.states.set(flag);
                }
            }
        });
        smithay::desktop::utils::with_surfaces_surface_tree(top.wl_surface(), |surface, data| {
            send_scale(surface, data, scale)
        });
    }
}
impl XdgDecorationHandler for Server {
    fn new_decoration(&mut self, top: ToplevelSurface) {
        top.with_pending_state(|s| s.decoration_mode = Some(Mode::ServerSide));
        if top.is_initial_configure_sent() {
            top.send_pending_configure();
        }
    }
    fn request_mode(&mut self, top: ToplevelSurface, _: Mode) {
        self.new_decoration(top);
    }
    fn unset_mode(&mut self, top: ToplevelSurface) {
        self.new_decoration(top);
    }
}
smithay::delegate_xdg_decoration!(Server);
fn popup_geometry(surface: &PopupSurface, positioner: PositionerState) -> Rectangle<i32, Logical> {
    let popup = surface.clone().into();
    let Ok(root) = smithay::desktop::find_popup_root_surface(&popup) else {
        return positioner.get_geometry();
    };
    let mut bounds = Rectangle::from_size(window_geometry(&root).size);
    bounds.loc -= smithay::desktop::get_popup_toplevel_coords(&popup);
    positioner.get_unconstrained_geometry(bounds)
}
impl XdgShellHandler for Server {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }
    fn new_toplevel(&mut self, _: ToplevelSurface) {
        // Initial configure is a reply to the first bufferless commit. Requests
        // before that (including fullscreen) only update pending state.
    }
    fn client_pong(&mut self, client: smithay::wayland::shell::xdg::ShellClient) {
        self.questions.answered(&client);
    }
    fn maximize_request(&mut self, top: ToplevelSurface) {
        self.set_maximized(&top, true);
    }
    fn unmaximize_request(&mut self, top: ToplevelSurface) {
        self.set_maximized(&top, false);
    }
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        self.set_fullscreen(&surface, true);
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.set_fullscreen(&surface, false);
    }
    fn parent_changed(&mut self, top: ToplevelSurface) {
        self.windows.dirty = true;
        self.configure_window(&top);
        if top.is_initial_configure_sent() {
            top.send_pending_configure();
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.windows.dirty = true;
        self.configure_window(&surface);
        if surface.is_initial_configure_sent() {
            surface.send_pending_configure();
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn toplevel_destroyed(&mut self, top: ToplevelSurface) {
        self.unmap(top.wl_surface());
        self.layout.remove(top.wl_surface());
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn popup_destroyed(&mut self, popup: PopupSurface) {
        self.surface_gone(popup.wl_surface());
        self.popups.cleanup();
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn new_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        let geometry = popup_geometry(&popup, positioner);
        popup.with_pending_state(|s| s.geometry = geometry);
        if let Err(e) = self.popups.track_popup(popup.clone().into()) {
            tracing::warn!(%e, "track popup");
        }
    }
    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        use smithay::desktop::{
            PopupKeyboardGrab, PopupManager, PopupPointerGrab, find_popup_root_surface,
        };
        use smithay::wayland::input_method::InputMethodSeat;
        let popup = surface.into();
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        if self.lock.held()
            || self.focus.as_ref() != Some(&root)
            || root
                .client()
                .is_none_or(|client| !self.recent_press(serial, &client.id()))
            || Seat::from_resource(&seat).as_ref() != Some(&self.seat_handle)
        {
            let _ = PopupManager::dismiss_popup(&root, &popup);
            return;
        }
        let kb = self.seat_handle.get_keyboard().unwrap();
        let pt = self.pointer.clone();
        let ime = self.seat_handle.input_method().keyboard_grabbed();
        if let Ok(mut grab) = self
            .popups
            .grab_popup(root, popup, &self.seat_handle, serial)
        {
            let previous = grab.previous_serial();
            if (pt.is_grabbed()
                && !pt.has_grab(serial)
                && !previous.is_some_and(|s| pt.has_grab(s)))
                || (!ime
                    && kb.is_grabbed()
                    && !kb.has_grab(serial)
                    && !previous.is_some_and(|s| kb.has_grab(s)))
            {
                grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
                return;
            }
            if !ime {
                kb.set_focus(self, grab.current_grab(), serial);
                kb.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
            }
            pt.set_grab(
                self,
                PopupPointerGrab::new(&grab),
                serial,
                smithay::input::pointer::Focus::Keep,
            );
            self.popup_grab = Some(grab);
        }
    }
    fn reposition_request(&mut self, popup: PopupSurface, positioner: PositionerState, token: u32) {
        let geometry = popup_geometry(&popup, positioner);
        popup.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
        // Smithay sends repositioned, popup.configure and xdg_surface.configure together.
        popup.send_repositioned(token);
    }
}
smithay::delegate_xdg_shell!(Server);

impl smithay::wayland::shell::xdg::dialog::XdgDialogHandler for Server {
    fn modal_changed(&mut self, _: ToplevelSurface, _: bool) {
        self.windows.dirty = true;
        self.requests.request(crate::scheduler::Reason::Layout);
    }
}
smithay::delegate_xdg_dialog!(Server);
