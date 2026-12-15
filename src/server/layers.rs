use crate::server::Server;
use smithay::{
    desktop::{LayerSurface, PopupManager, WindowSurfaceType, layer_map_for_output},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle},
    wayland::{
        input_method::{InputMethodHandler, PopupSurface},
        shell::wlr_layer::{
            Layer, LayerSurface as ProtocolLayer, WlrLayerShellHandler, WlrLayerShellState,
        },
    },
};

impl WlrLayerShellHandler for Server {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layers
    }
    fn new_layer_surface(
        &mut self,
        surface: ProtocolLayer,
        _: Option<WlOutput>,
        _: Layer,
        namespace: String,
    ) {
        if let Some(output) = self.output.as_ref()
            && let Err(e) =
                layer_map_for_output(output).map_layer(&LayerSurface::new(surface, namespace))
        {
            tracing::warn!(%e, "map layer surface");
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
    fn layer_destroyed(&mut self, surface: ProtocolLayer) {
        self.layout.remove(surface.wl_surface());
        if let Some(output) = self.output.as_ref() {
            let mut map = layer_map_for_output(output);
            let layer = map
                .layer_for_surface(surface.wl_surface(), WindowSurfaceType::TOPLEVEL)
                .cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        self.requests.request(crate::scheduler::Reason::Layout);
    }
}
pub fn commit(output: &Output, surface: &WlSurface) {
    let mut map = layer_map_for_output(output);
    if map
        .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
        .is_some()
    {
        map.arrange();
        let layer = map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .unwrap();
        layer.layer_surface().send_pending_configure();
    }
}

pub fn layout(
    output: &Output,
    panel: &mut crate::panel::Panel,
    transaction: &mut crate::layout_transaction::LayoutTransaction<WlSurface>,
) {
    let map = layer_map_for_output(output);
    let scale = panel.pixels_per_logical;
    let zone = map.non_exclusive_zone();
    let app = panel.app;
    let mut above = false;
    for layer in map.layers() {
        let root = layer.wl_surface();
        if !matches!(layer.layer(), Layer::Top | Layer::Overlay)
            || map.layer_geometry(layer).is_none_or(|r| r.is_empty())
        {
            transaction.remove(root);
            continue;
        }
        above = true;
        let surface = layer.layer_surface();
        if let Some(target) = surface.with_pending_state(|s| s.size) {
            transaction.layer(root, target, surface.current_state().size);
        }
    }
    if above && zone.size.h > 0 {
        panel.layer_inset = (app.loc.y + app.size.h
            - (f64::from(zone.loc.y + zone.size.h) * scale).round() as i32)
            .max(0);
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
smithay::delegate_text_input_manager!(Server);
smithay::delegate_virtual_keyboard_manager!(Server);
