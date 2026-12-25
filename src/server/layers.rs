//! Single-output layer policy. Place mapped exclusive surfaces first, then
//! lay out the others against the remaining zone or the original output.
use super::{Server, clients::Role};
use crate::{
    gesture::NAVIGATION_HEIGHT_DP,
    panel::{Panel, Rect},
    scheduler::Reason,
};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::PopupManager,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::with_states,
        input_method::{InputMethodHandler, PopupSurface},
        shell::wlr_layer::{
            Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurface as ProtocolLayer,
            LayerSurfaceCachedState as Spec, WlrLayerShellHandler, WlrLayerShellState,
        },
    },
};

type Area = Rectangle<i32, Logical>;

#[derive(PartialEq)]
enum Stage {
    Unmapped,
    InitialCommit,
    Configured,
}

struct Entry {
    surface: ProtocolLayer,
    /// Belongs to the on-screen keyboard.
    keyboard: bool,
    spec: Spec,
    stage: Stage,
    mapped: Option<Size<i32, Logical>>,
}

pub(crate) struct Placement {
    pub root: WlSurface,
    pub plane: Layer,
    pub keyboard: KeyboardInteractivity,
    /// The on-screen keyboard.
    pub types: bool,
    pub origin: Point<i32, Logical>,
}

#[derive(Default)]
pub(super) struct Stack {
    entries: Vec<Entry>,
    placements: Vec<Placement>,
    /// The output and what the status leaves of it, in physical pixels.
    output: Option<(Area, Rect)>,
    usable: Area,
    /// Height that the keyboard takes with the strip under it.
    keyboard: i32,
    selected: Option<WlSurface>,
}

// Exactly one edge, optionally with both perpendicular edges. Corners,
// opposite pairs and all four anchors have no unambiguous reservation.
fn reservation(spec: Spec) -> Option<(Anchor, i32)> {
    let ExclusiveZone::Exclusive(amount) = spec.exclusive_zone else {
        return None;
    };
    let anchor = spec.anchor;
    let m = spec.margin;
    let (edge, margin) = [
        (Anchor::TOP, m.top),
        (Anchor::BOTTOM, m.bottom),
        (Anchor::LEFT, m.left),
        (Anchor::RIGHT, m.right),
    ]
    .into_iter()
    .find(|&(edge, _)| anchor == edge || anchor == (Anchor::all() ^ opposite(edge)))?;
    Some((edge, (amount as i32).saturating_add(margin).max(0)))
}

fn opposite(edge: Anchor) -> Anchor {
    match edge {
        Anchor::LEFT => Anchor::RIGHT,
        Anchor::RIGHT => Anchor::LEFT,
        Anchor::TOP => Anchor::BOTTOM,
        _ => Anchor::TOP,
    }
}

fn reserve(area: &mut Area, edge: Anchor, amount: i32) {
    let (start, remaining) = if edge.intersects(Anchor::LEFT | Anchor::RIGHT) {
        (&mut area.loc.x, &mut area.size.w)
    } else {
        (&mut area.loc.y, &mut area.size.h)
    };
    let used = amount.min((*remaining - 1).max(0));
    *remaining -= used;
    if edge.intersects(Anchor::LEFT | Anchor::TOP) {
        *start += used;
    }
}

fn place(area: Area, spec: Spec, actual: Option<Size<i32, Logical>>) -> Area {
    let axis = |start: i32,
                extent: i32,
                requested: i32,
                size: Option<i32>,
                margins: (i32, i32),
                anchors: (Anchor, Anchor)| {
        let near = spec.anchor.contains(anchors.0);
        let far = spec.anchor.contains(anchors.1);
        let a = if near { margins.0 } else { 0 };
        let b = if far { margins.1 } else { 0 };
        let room = extent.saturating_sub(a).saturating_sub(b).max(1);
        let len = size
            .unwrap_or(if requested > 0 {
                requested.min(room)
            } else {
                room
            })
            .max(1);
        let offset = match (near, far) {
            (true, false) => 0,
            (false, true) => room - len,
            _ => (room - len) / 2,
        };
        (start.saturating_add(a).saturating_add(offset), len)
    };
    let m = spec.margin;
    let (x, w) = axis(
        area.loc.x,
        area.size.w,
        spec.size.w,
        actual.map(|s| s.w),
        (m.left, m.right),
        (Anchor::LEFT, Anchor::RIGHT),
    );
    let (y, h) = axis(
        area.loc.y,
        area.size.h,
        spec.size.h,
        actual.map(|s| s.h),
        (m.top, m.bottom),
        (Anchor::TOP, Anchor::BOTTOM),
    );
    Rectangle::new((x, y).into(), (w, h).into())
}

impl WlrLayerShellHandler for Server {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layers
    }
    fn new_layer_surface(
        &mut self,
        surface: ProtocolLayer,
        _: Option<WlOutput>,
        _: Layer,
        _: String,
    ) {
        let keyboard = surface
            .wl_surface()
            .client()
            .is_some_and(|c| Role::keyboard(&c));
        self.stack.entries.push(Entry {
            surface,
            keyboard,
            spec: Spec::default(),
            stage: Stage::Unmapped,
            mapped: None,
        });
    }
    fn layer_destroyed(&mut self, surface: ProtocolLayer) {
        self.remove_layer(surface.wl_surface());
    }
}

impl Server {
    pub(super) fn live_layer(&self, root: &WlSurface) -> bool {
        self.stack.entries.iter().any(|e| {
            e.mapped.is_some()
                && e.surface.alive()
                && (!e.keyboard || self.keyboard.shown())
                && matches!(e.spec.layer, Layer::Top | Layer::Overlay)
                && e.surface.wl_surface() == root
        })
    }

    pub(super) fn select_layer(&mut self, hit: Option<&WlSurface>) {
        let frames = self.frames.borrow();
        let layer = hit.and_then(|s| frames.shown()?.upper_layer_for(s));
        match layer {
            Some((root, KeyboardInteractivity::OnDemand)) => {
                self.stack.selected = Some(root.clone())
            }
            // A passive OSK must not take keyboard focus from its editor.
            Some(_) => (),
            None => self.stack.selected = None,
        }
    }

    /// The current protocol state can revoke access immediately. New access
    /// requires the matching layer to have reached a displayed frame.
    pub fn sync_layer_focus(&mut self, shell: &mut crate::state::ShellState, time: u32) {
        let blocked = self.lock.held() || !shell.policy().accepts_layers();
        let visible = |surface: &WlSurface, mode| {
            self.stack.entries.iter().any(|entry| {
                entry.mapped.is_some()
                    && entry.surface.alive()
                    && entry.surface.wl_surface() == surface
                    && matches!(entry.spec.layer, Layer::Top | Layer::Overlay)
                    && entry.spec.keyboard_interactivity == mode
            })
        };
        if blocked
            || self
                .stack
                .selected
                .as_ref()
                .is_some_and(|s| !visible(s, KeyboardInteractivity::OnDemand))
        {
            self.stack.selected = None;
        }
        let next = if blocked {
            None
        } else {
            self.frames
                .borrow()
                .shown()
                .and_then(|s| s.layer_keyboard(self.stack.selected.as_ref(), visible))
                .cloned()
        };
        if next == shell.layer_focus {
            return;
        }
        shell.layer_focus = next;
        let plan = shell.focus_plan(self.dialogs(), self.editor_surface.as_ref());
        if self.set_focus(&plan, time, !blocked) {
            shell.router.forget_client_touch();
        }
    }

    pub(super) fn keyboard_mapped(&self) -> bool {
        self.stack
            .entries
            .iter()
            .any(|e| e.keyboard && e.mapped.is_some() && e.surface.alive())
    }

    pub(super) fn is_keyboard(&self, root: &WlSurface) -> bool {
        self.stack
            .entries
            .iter()
            .any(|e| e.keyboard && e.surface.wl_surface() == root)
    }

    pub(super) fn keyboard_changed(&mut self) {
        self.stack.output = None;
        if self.keyboard.shown() {
            return;
        }
        let hidden: Vec<_> = self
            .stack
            .entries
            .iter()
            .filter(|e| e.keyboard)
            .map(|e| e.surface.wl_surface().clone())
            .collect();
        for root in hidden {
            self.layout.remove(&root);
            self.release_touch(&root);
        }
    }

    pub fn placed_layers(&self) -> &[Placement] {
        &self.stack.placements
    }

    /// Every live layer surface, placed or still waiting for its buffer.
    pub(super) fn layer_roots(&self) -> impl Iterator<Item = WlSurface> + '_ {
        self.stack
            .entries
            .iter()
            .filter(|entry| entry.surface.alive())
            .map(|entry| entry.surface.wl_surface().clone())
    }

    pub(super) fn remove_layer(&mut self, root: &WlSurface) {
        let Some(index) = self
            .stack
            .entries
            .iter()
            .position(|e| e.surface.wl_surface() == root)
        else {
            return;
        };
        self.stack.entries.remove(index);
        self.stack.output = None;
        self.layout.remove(root);
        self.surface_gone(root);
        if let Some(output) = &self.output {
            output.leave(root);
        }
        self.requests.request(Reason::Layout);
    }

    pub(super) fn commit_layer(&mut self, surface: &WlSurface) {
        let Some(entry) = self
            .stack
            .entries
            .iter_mut()
            .find(|e| e.surface.wl_surface() == surface)
        else {
            return;
        };
        let mapped = with_renderer_surface_state(surface, |state| state.surface_size()).flatten();
        if mapped.is_some() && !entry.surface.ensure_configured() {
            return;
        }
        let removed = entry.mapped.is_some() && mapped.is_none();
        if mapped.is_some() != entry.mapped.is_some()
            && let Some(output) = &self.output
        {
            if removed {
                output.leave(surface);
            } else {
                output.enter(surface);
            }
        }
        entry.stage = if removed {
            Stage::Unmapped
        } else if entry.stage == Stage::Unmapped {
            Stage::InitialCommit
        } else {
            Stage::Configured
        };
        entry.spec = with_states(surface, |states| {
            *states.cached_state.get::<Spec>().current()
        });
        entry.mapped = mapped;
        if removed {
            self.layout.remove(surface);
            self.surface_gone(surface);
        }
        self.stack.output = None;
        // Initial configure is required even if no frame can be submitted.
        if let Some(mut panel) = self.panel {
            self.layout_layers(&mut panel);
        }
        self.requests.request(Reason::Layout);
    }

    pub fn layout_layers(&mut self, panel: &mut Panel) {
        let scale = panel.pixels_per_logical;
        let output = Area::from_size(panel.output_size.to_f64().to_logical(scale).to_i32_round());
        let app = panel.app;
        if self.stack.output != Some((output, app)) {
            self.stack.output = Some((output, app));
            self.stack.placements.clear();
            self.stack.keyboard = 0;
            // The gesture handle stays below the keys, or it would take the
            // presses of the space bar. In landscape the status is at the side.
            // Both are painted above the keyboard, so it rather ends below them
            // than leaves a line of the window between.
            let logical = |px: i32| f64::from(px) / scale;
            let [right, bottom] = [app.loc.x + app.size.w, app.loc.y + app.size.h].map(logical);
            let around = [
                (
                    Anchor::BOTTOM,
                    f64::from(output.size.h) - bottom + NAVIGATION_HEIGHT_DP,
                ),
                (Anchor::LEFT, logical(app.loc.x)),
                (Anchor::RIGHT, f64::from(output.size.w) - right),
            ];
            let mut zone = output;
            for exclusive in [true, false] {
                for plane in [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background] {
                    for entry in self.stack.entries.iter_mut().rev() {
                        if entry.stage == Stage::Unmapped
                            || entry.spec.layer != plane
                            || !entry.surface.alive()
                        {
                            continue;
                        }
                        let spec = entry.spec;
                        let edge = reservation(spec);
                        if edge.is_some() != exclusive {
                            continue;
                        }
                        let mut area = if spec.exclusive_zone == ExclusiveZone::DontCare {
                            output
                        } else {
                            zone
                        };
                        if entry.keyboard {
                            for (edge, amount) in around {
                                reserve(&mut area, edge, amount.floor() as i32);
                            }
                        }
                        let target = place(area, spec, None).size;
                        let layer = &entry.surface;
                        layer.with_pending_state(|state| state.size = Some(target));
                        if entry.stage == Stage::InitialCommit {
                            layer.send_configure();
                            entry.stage = Stage::Configured;
                        } else {
                            layer.send_pending_configure();
                        }
                        // A hidden keyboard stays configured and mapped, so
                        // that it is there at once.
                        let Some(size) = entry
                            .mapped
                            .filter(|_| !entry.keyboard || self.keyboard.shown())
                        else {
                            continue;
                        };
                        let root = layer.wl_surface();
                        self.layout.layer(root, target, layer.current_state().size);
                        let origin = place(area, spec, Some(size)).loc;
                        self.stack.placements.push(Placement {
                            root: root.clone(),
                            plane,
                            keyboard: spec.keyboard_interactivity,
                            types: entry.keyboard,
                            origin,
                        });
                        match edge {
                            Some(_) if entry.keyboard => {
                                self.stack.keyboard = output.size.h - origin.y;
                            }
                            Some((edge, amount)) => reserve(&mut zone, edge, amount),
                            None => {}
                        }
                    }
                }
            }
            // Paint and hit-test in z order independently of reservation order.
            self.stack
                .placements
                .sort_by_key(|layer| std::cmp::Reverse(layer.plane as u8));
            self.stack.usable = zone;
        }
        panel.reserve_layers(output.size, self.stack.usable, self.stack.keyboard);
    }
}

impl InputMethodHandler for Server {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.popup_repositioned(surface.clone());
        if let Err(e) = self.popups.track_popup(surface.into()) {
            tracing::warn!(%e,"map input method popup");
        }
    }
    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().cloned() {
            let _ = PopupManager::dismiss_popup(&parent.surface, &surface.into());
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn popup_repositioned(&mut self, surface: PopupSurface) {
        let cursor = surface.text_input_rectangle();
        surface.set_location(cursor.loc + Point::from((0, cursor.size.h)));
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        crate::server::window_geometry(parent)
    }
}

smithay::delegate_layer_shell!(Server);
smithay::delegate_input_method_manager!(Server);
smithay::delegate_virtual_keyboard_manager!(Server);

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::wayland::shell::wlr_layer::Margins;
    #[test]
    fn only_a_single_edge_or_an_edge_with_both_perpendicular_edges_reserves_space() {
        for mask in 0..=Anchor::all().bits() {
            let anchor = Anchor::from_bits_truncate(mask);
            let spec = Spec {
                anchor,
                exclusive_zone: ExclusiveZone::Exclusive(30),
                ..Default::default()
            };
            assert_eq!(
                reservation(spec).is_some(),
                matches!(mask.count_ones(), 1 | 3)
            );
        }
    }

    #[test]
    fn four_reservations_compose_and_margins_are_not_applied_twice() {
        let mut area = Area::from_size((400, 800).into());
        let spec = Spec {
            size: (0, 60).into(),
            anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: ExclusiveZone::Exclusive(60),
            margin: Margins {
                top: 8,
                left: 3,
                right: 4,
                bottom: 0,
            },
            ..Default::default()
        };
        assert_eq!(
            place(area, spec, None),
            Rectangle::new((3, 8).into(), (393, 60).into())
        );
        let (edge, amount) = reservation(spec).unwrap();
        reserve(&mut area, edge, amount);
        reserve(&mut area, Anchor::LEFT, 50);
        reserve(&mut area, Anchor::RIGHT, 20);
        reserve(&mut area, Anchor::BOTTOM, 100);
        assert_eq!(area, Rectangle::new((50, 68).into(), (330, 632).into()));
        reserve(&mut area, Anchor::TOP, i32::MAX);
        assert_eq!(area.size.h, 1);
    }
}
