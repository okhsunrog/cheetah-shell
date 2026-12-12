use crate::server::Server;
use smithay::{
    backend::renderer::{
        element::{
            Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
        },
        gles::GlesRenderer,
    },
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
        self.dirty = true;
    }
    fn layer_destroyed(&mut self, surface: ProtocolLayer) {
        if let Some(output) = self.output.as_ref() {
            let mut map = layer_map_for_output(output);
            let layer = map
                .layer_for_surface(surface.wl_surface(), WindowSurfaceType::TOPLEVEL)
                .cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        self.dirty = true;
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

pub fn layout(output: &Output, panel: &mut crate::panel::Panel, regions: &mut Vec<[f64; 4]>) {
    let map = layer_map_for_output(output);
    let scale = panel.pixels_per_logical;
    let zone = map.non_exclusive_zone();
    let app = panel.app;
    regions.clear();
    for plane in [Layer::Top, Layer::Overlay] {
        for layer in map.layers_on(plane) {
            if let Some(geo) = map.layer_geometry(layer).filter(|r| !r.is_empty()) {
                let x =
                    |v: i32| (f64::from(v) * scale - f64::from(app.loc.x)) / f64::from(app.size.w);
                let y =
                    |v: i32| (f64::from(v) * scale - f64::from(app.loc.y)) / f64::from(app.size.h);
                regions.push([
                    x(geo.loc.x),
                    y(geo.loc.y),
                    x(geo.loc.x + geo.size.w),
                    y(geo.loc.y + geo.size.h),
                ]);
            }
        }
    }
    if !regions.is_empty() && zone.size.h > 0 {
        panel.layer_inset = (app.loc.y + app.size.h
            - (f64::from(zone.loc.y + zone.size.h) * scale).round() as i32)
            .max(0);
    }
}

pub fn render(
    renderer: &mut GlesRenderer,
    output: &Output,
    planes: &[Layer],
) -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
    let map = layer_map_for_output(output);
    let scale = output.current_scale().fractional_scale();
    let mut elements = Vec::new();
    for &plane in planes {
        for layer in map.layers_on(plane).rev() {
            if let Some(geo) = map.layer_geometry(layer) {
                elements.extend(render_elements_from_surface_tree::<
                    _,
                    WaylandSurfaceRenderElement<_>,
                >(
                    renderer,
                    layer.wl_surface(),
                    geo.loc.to_physical_precise_round(scale),
                    scale,
                    1.,
                    Kind::Unspecified,
                ));
            }
        }
    }
    elements
}

pub fn under(output: &Output, p: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
    let map = layer_map_for_output(output);
    for plane in [Layer::Overlay, Layer::Top] {
        if let Some(layer) = map.layer_under(plane, p)
            && let Some(geo) = map.layer_geometry(layer)
            && let Some((surface, offset)) =
                layer.surface_under(p - geo.loc.to_f64(), WindowSurfaceType::ALL)
        {
            return Some((surface, (geo.loc + offset).to_f64()));
        }
    }
    None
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
        self.dirty = true;
    }
    fn popup_repositioned(&mut self, surface: PopupSurface) {
        let cursor = surface.text_input_rectangle();
        surface.set_location(cursor.loc + Point::from((0, cursor.size.h)));
        self.dirty = true;
    }
    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        crate::server::window_geometry(parent)
    }
}

smithay::delegate_layer_shell!(Server);
smithay::delegate_input_method_manager!(Server);
smithay::delegate_text_input_manager!(Server);
smithay::delegate_virtual_keyboard_manager!(Server);
