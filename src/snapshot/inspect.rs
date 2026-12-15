//! Optional ancestry for diagnostics. Freeze parentage before the next
//! dispatch, including commits which only replace the input map.
use super::{Coordinates, LayerTree, Node, Rect, SceneSnapshot, WlSurface};
use serde_json::{Value, json};
use smithay::{
    reexports::wayland_server::Resource,
    utils::Rectangle,
    wayland::{
        compositor::{RectangleKind, get_parent, with_states},
        shell::xdg::{
            XDG_POPUP_ROLE, XDG_TOPLEVEL_ROLE, XdgPopupSurfaceData, XdgToplevelSurfaceData,
        },
    },
};
use std::sync::atomic::{AtomicU64, Ordering};

struct Identity(u64);

/// A wl_surface object id alone can collide between clients and be reused.
pub fn id(surface: &WlSurface) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    with_states(surface, |state| {
        state
            .data_map
            .get_or_insert(|| Identity(NEXT.fetch_add(1, Ordering::Relaxed)))
            .0
    })
}

pub(super) struct Link {
    role: Option<&'static str>,
    parent: Option<u64>,
    id: u64,
    protocol_id: u32,
}

impl Link {
    fn new(surface: &WlSurface) -> Self {
        let (role, parent) = with_states(surface, |state| {
            let parent = match state.role {
                Some(XDG_POPUP_ROLE) => state
                    .data_map
                    .get::<XdgPopupSurfaceData>()
                    .and_then(|d| d.lock().ok()?.parent.clone()),
                Some(XDG_TOPLEVEL_ROLE) => state
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().ok()?.parent.clone()),
                _ => None,
            };
            (state.role, parent)
        });
        Self {
            role,
            parent: parent.or_else(|| get_parent(surface)).as_ref().map(id),
            id: id(surface),
            protocol_id: surface.id().protocol_id(),
        }
    }
}

struct Group<'a> {
    plane: &'static str,
    task: Option<i32>,
    root: &'a WlSurface,
    coords: Coordinates,
    clip: Rect,
    nodes: &'a [Node<WlSurface>],
    modal: Option<usize>,
}
fn bounds(r: Rect) -> [i32; 4] {
    [r.loc.x, r.loc.y, r.size.w, r.size.h]
}

impl Group<'_> {
    fn area(&self, n: &Node<WlSurface>) -> Rect {
        let mut area = n.bounds.to_physical_precise_round(self.coords.scale);
        area.loc += self.coords.origin;
        area
    }

    fn report(&self, n: &Node<WlSurface>, index: usize, link: &Link) -> Value {
        let content = &n.content;
        let src = content.source;
        let area = self.area(n);
        let local = n.bounds;
        let input = n.region.as_ref().map(|region| {
            region
                .rects
                .iter()
                .map(|(op, r)| {
                    let op = match op {
                        RectangleKind::Add => "add",
                        RectangleKind::Subtract => "subtract",
                    };
                    json!([op, r.loc.x, r.loc.y, r.size.w, r.size.h])
                })
                .collect::<Vec<_>>()
        });
        json!({
            "id":link.id, "parent":link.parent, "role":link.role, "object":link.protocol_id,
            "plane":self.plane,"task":self.task,"root":id(self.root),
            "bounds":bounds(area), "clip":area.intersection(self.clip).map(bounds),
            "logical":[local.loc.x,local.loc.y,local.size.w,local.size.h],
            "origin":[self.coords.origin.x,self.coords.origin.y],"scale":self.coords.scale,
            "source":[src.loc.x,src.loc.y,src.size.w,src.size.h],
            "buffer_scale":content.scale, "buffer_transform":format!("{:?}",content.transform),
            "version":n.version, "visible":n.visible, "opaque":n.opaque,
            "modal_blocked":self.modal.is_some_and(|count|index>=count),
            "input":input
        })
    }
}

impl SceneSnapshot {
    fn groups(&self) -> impl Iterator<Item = Group<'_>> {
        let output = self
            .shell
            .as_ref()
            .map_or_else(Rect::default, |f| Rectangle::from_size(f.panel.output_size));
        fn layer(tree: &LayerTree<WlSurface>, clip: Rect) -> Option<Group<'_>> {
            use smithay::wayland::shell::wlr_layer::Layer;
            let plane = match tree.plane {
                Layer::Background => "background",
                Layer::Bottom => "bottom",
                Layer::Top => "top",
                Layer::Overlay => "overlay",
            };
            tree.trees.last().map(|root| Group {
                plane,
                task: None,
                root,
                coords: tree.coords,
                clip,
                nodes: &tree.nodes,
                modal: None,
            })
        }
        let windows = self.windows.iter().map(move |window| {
            let coords = window.placement.coords;
            let clip = Rectangle::new(
                coords.origin,
                window
                    .placement
                    .clip
                    .to_physical_precise_round(coords.scale),
            );
            let app = self
                .shell
                .as_ref()
                .map_or_else(Rect::default, |f| f.panel.app);
            Group {
                plane: "window",
                task: window.task.map(|t| t.0),
                root: &window.root,
                coords,
                clip: clip.intersection(app).unwrap_or_default(),
                nodes: &window.nodes,
                modal: window.modal.as_ref().map(|(_, i)| *i),
            }
        });
        self.above
            .iter()
            .filter_map(move |l| layer(l, output))
            .chain(windows)
            .chain(self.below.iter().filter_map(move |l| layer(l, output)))
    }

    pub(super) fn collect_links(&self) -> Vec<Link> {
        self.groups()
            .flat_map(|group| group.nodes.iter().map(|node| Link::new(&node.surface)))
            .collect()
    }

    pub fn describe_surfaces(&self) -> Vec<Value> {
        let mut links = self.links.iter();
        let mut nodes = Vec::new();
        for group in self.groups() {
            for (index, n) in group.nodes.iter().enumerate() {
                if let Some(link) = links.next() {
                    nodes.push(group.report(n, index, link));
                }
            }
        }
        nodes
    }

    pub fn surface_boxes(&self) -> Vec<(Rect, bool)> {
        let mut boxes = Vec::new();
        for group in self.groups() {
            for n in group.nodes {
                if let Some(area) = group.area(n).intersection(group.clip) {
                    boxes.push((area, n.visible));
                }
            }
        }
        boxes
    }
}
