//! Layout driver: runs taffy over the retained tree and walks the result.

use taffy::{AvailableSpace, Display, NodeId, Size};

use crate::tree::{Content, NodeData, Rect, TextSpec, Tree};

/// Measures text for taffy leaf nodes. Implemented by the parley-backed text
/// system in the app and by a fixed-advance fake in tests.
pub trait TextMeasure {
    /// Size in pixels the text occupies (wrapped at `spec.wrap` if set).
    fn measure(&mut self, spec: &TextSpec) -> (f32, f32);
}

/// Computes layout for the whole tree at the given viewport size.
///
/// Taffy caches per node, so clean subtrees are skipped; a frame in which no
/// node was mutated returns almost immediately.
pub fn compute(tree: &mut Tree, width: f32, height: f32, measure: &mut dyn TextMeasure) {
    let root = tree.root();
    let space = Size {
        width: AvailableSpace::Definite(width),
        height: AvailableSpace::Definite(height),
    };
    tree.taffy_mut()
        .compute_layout_with_measure(
            root,
            space,
            |inputs, _id, ctx: Option<&mut NodeData>, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known, _avail| {
                        if let (Some(w), Some(h)) = (known.width, known.height) {
                            return Size {
                                width: w,
                                height: h,
                            };
                        }
                        match ctx {
                            Some(NodeData {
                                content: Content::Text(spec),
                                ..
                            }) => {
                                let (w, h) = measure.measure(spec);
                                Size {
                                    width: known.width.unwrap_or(w),
                                    height: known.height.unwrap_or(h),
                                }
                            }
                            _ => Size::ZERO,
                        }
                    },
                )
            },
        )
        .expect("layout");
}

/// Pre-order walk over the visible nodes with absolute rectangles.
///
/// `f` receives the node, its rectangle in root coordinates, the clip
/// rectangle inherited from ancestors, and its payload. `display: none`
/// subtrees are skipped entirely.
pub fn visit(tree: &Tree, f: &mut impl FnMut(NodeId, Rect, Rect, &NodeData)) {
    walk(tree, tree.root(), 0.0, 0.0, Rect::INFINITE, f);
}

fn walk(
    tree: &Tree,
    node: NodeId,
    ox: f32,
    oy: f32,
    clip: Rect,
    f: &mut impl FnMut(NodeId, Rect, Rect, &NodeData),
) {
    if tree.style(node).display == Display::None {
        return;
    }
    let local = tree.local_rect(node);
    let rect = Rect::new(ox + local.x, oy + local.y, local.w, local.h);
    let Some(data) = tree.data(node) else {
        return;
    };
    f(node, rect, clip, data);
    let child_clip = if data.visual.clip {
        clip.intersect(&rect)
    } else {
        clip
    };
    for i in 0..tree.child_count(node) {
        if let Some(child) = tree.child_at(node, i) {
            walk(tree, child, rect.x, rect.y, child_clip, f);
        }
    }
}

/// Deepest visible node under the point whose `pick` returns true, honoring
/// ancestor clipping. Later siblings win (they paint on top).
pub fn hit_test(tree: &Tree, x: f32, y: f32, pick: &impl Fn(&NodeData) -> bool) -> Option<NodeId> {
    let mut found = None;
    visit(tree, &mut |id, rect, clip, data| {
        if pick(data) && rect.intersect(&clip).contains(x, y) {
            found = Some(id);
        }
    });
    found
}
