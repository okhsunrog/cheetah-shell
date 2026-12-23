//! Classify content in the same order used for painting. Input keeps its
//! own regions, including transparent holes in visually opaque surfaces.
use super::{Coordinates, LayerTree, Node, Rect, SceneSnapshot};
use smithay::utils::{Logical, Rectangle};

// A single opaque rectangle is sufficient to prove occlusion. Partial
// coverage is conservative: never deny a callback based on a rounded edge.
#[derive(Default)]
struct Coverage {
    opaque: Vec<Rect>,
}

impl Coverage {
    fn visit<S>(
        &mut self,
        nodes: &mut [Node<S>],
        coords: Coordinates,
        clip: Option<Rectangle<i32, Logical>>,
        output: Rect,
    ) {
        // Within a tree both edges get the same rounding. Compare in
        // logical space so a fractional scale cannot create a phantom
        // one-pixel sliver between two identical surfaces.
        let mut local = Vec::<Rectangle<i32, Logical>>::new();
        for node in nodes {
            let bounds = match clip {
                Some(clip) => node.bounds.intersection(clip),
                None => Some(node.bounds),
            };
            let Some(bounds) = bounds else {
                node.visible = false;
                continue;
            };
            let mut extent = bounds.to_physical_precise_up(coords.scale);
            extent.loc += coords.origin;
            node.visible = !local.iter().any(|area| area.contains_rect(bounds))
                && extent.intersection(output).is_some_and(|visible| {
                    !self.opaque.iter().any(|area| area.contains_rect(visible))
                });
            if node.visible && node.opaque {
                local.push(bounds);
                let mut covered = bounds.to_physical_precise_down(coords.scale);
                covered.loc += coords.origin;
                if !covered.is_empty() {
                    self.opaque.push(covered);
                }
            }
        }
    }

    fn layers<S>(&mut self, layers: &mut [LayerTree<S>], output: Rect) {
        for layer in layers {
            self.visit(&mut layer.nodes, layer.coords, None, output);
        }
    }
}

impl<S> SceneSnapshot<S> {
    pub(super) fn classify(&mut self, output: Rect) {
        let mut coverage = Coverage::default();
        if let Some(frame) = &self.shell {
            if !frame.panel.status.is_empty() {
                coverage.opaque.push(frame.panel.status);
            }
            // The shade is glass. Once it is open it keeps the picture it has,
            // and what is behind it may rest.
            if frame.shade_position >= 1. {
                coverage.opaque.push(frame.shade);
            }
        }
        coverage.layers(&mut self.above, output);
        for window in &mut self.windows {
            coverage.visit(
                &mut window.nodes,
                window.placement.coords,
                Some(Rectangle::from_size(window.placement.clip)),
                output,
            );
        }
        coverage.layers(&mut self.below, output);
    }
}
