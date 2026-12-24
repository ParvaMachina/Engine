//! Layout driver and tree walks: runs taffy over the retained tree, visits the result and
//! probes it with a pointer position.

use parva_gfx::Rect;
use parva_text::{LinkRect, TextStyle, TextSystem};
use taffy::{AvailableSpace, Display, NodeId, Size};

use crate::rich::RichSpec;
use crate::style::TextSpec;
use crate::tree::{Content, NodeData, Tree};

/// A rectangle large enough to stand for "no clipping".
pub const NO_CLIP: Rect = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);

/// Measures text for taffy leaf nodes. [`TextSystem`] implements it for the real thing; tests
/// use a fixed-advance fake so they need no fonts.
pub trait TextMeasure {
    /// Size in physical pixels the text occupies (wrapped at `spec.wrap` if set).
    fn measure_text(&mut self, spec: &TextSpec) -> (f32, f32);

    /// Size in physical pixels of rich text. A measurer that cannot shape styled text measures
    /// the visible text as one plain run.
    fn measure_rich(&mut self, spec: &RichSpec) -> (f32, f32) {
        self.measure_text(&spec.as_plain())
    }

    /// Where each link of `spec` ended up after line breaking, relative to the top-left corner
    /// of the text block. A measurer that cannot shape styled text reports none, which leaves
    /// the links unreachable.
    fn rich_links(&mut self, _spec: &RichSpec) -> Vec<LinkRect> {
        Vec::new()
    }
}

/// The shaping style of a text node. Sizes in a [`TextSpec`] are physical pixels, so text is
/// shaped at scale 1. The family is the system UI font; layout and painting replace it with
/// [`TextSystem::ui_family`].
pub fn text_style(spec: &TextSpec) -> TextStyle {
    let style = TextStyle::system_ui(spec.size);
    if spec.bold { style.bold() } else { style }
}

/// The shaping style of a rich text node (the spans modify it).
pub fn rich_style(spec: &RichSpec) -> TextStyle {
    let style = TextStyle::system_ui(spec.size);
    if spec.bold { style.bold() } else { style }
}

impl TextMeasure for TextSystem {
    fn measure_text(&mut self, spec: &TextSpec) -> (f32, f32) {
        if spec.text.is_empty() {
            return (0.0, 0.0);
        }
        let style = text_style(spec).with_family(self.ui_family().clone());
        self.measure(&spec.text, &style, spec.wrap, 1.0)
    }

    fn measure_rich(&mut self, spec: &RichSpec) -> (f32, f32) {
        if spec.rich.text.is_empty() {
            return (0.0, 0.0);
        }
        let style = rich_style(spec).with_family(self.ui_family().clone());
        self.measure_rich(&spec.rich, &style, spec.wrap, 1.0)
    }

    fn rich_links(&mut self, spec: &RichSpec) -> Vec<LinkRect> {
        if spec.rich.text.is_empty() || !spec.has_links() {
            return Vec::new();
        }
        let style = rich_style(spec).with_family(self.ui_family().clone());
        self.shape_rich(&spec.rich, &style, spec.wrap, 1.0)
            .link_rects()
            .to_vec()
    }
}

/// Computes layout for the whole tree in a viewport of `width` x `height` pixels.
///
/// Taffy caches per node, so clean subtrees are skipped; a frame in which no node was mutated
/// returns almost immediately.
pub fn compute(tree: &mut Tree, width: f32, height: f32, measure: &mut dyn TextMeasure) {
    profiling::scope!("parva_ui::layout");
    let root = tree.root();
    let space = Size {
        width: AvailableSpace::Definite(width),
        height: AvailableSpace::Definite(height),
    };
    let result = tree.taffy_mut().compute_layout_with_measure(
        root,
        space,
        |inputs, _id, context: Option<&mut NodeData>, style| {
            taffy::compute_leaf_layout(
                inputs,
                style,
                |_, _| 0.0,
                |known, _available| {
                    if let (Some(w), Some(h)) = (known.width, known.height) {
                        return Size {
                            width: w,
                            height: h,
                        };
                    }
                    match context {
                        Some(NodeData {
                            content: Content::Text(spec),
                            ..
                        }) => {
                            let (w, h) = measure.measure_text(spec);
                            Size {
                                width: known.width.unwrap_or(w),
                                height: known.height.unwrap_or(h),
                            }
                        }
                        Some(NodeData {
                            content: Content::Rich(spec),
                            ..
                        }) => {
                            let (w, h) = measure.measure_rich(spec);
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
    );
    if let Err(error) = result {
        tracing::warn!(%error, "layout failed");
    }
}

/// Pre-order walk over the visible nodes with absolute rectangles.
///
/// `f` receives the node, its rectangle in root coordinates, the clip rectangle inherited from
/// ancestors, and its payload. `display: none` subtrees are skipped entirely.
pub fn visit(tree: &Tree, f: &mut impl FnMut(NodeId, Rect, Rect, &NodeData)) {
    walk(tree, tree.root(), 0.0, 0.0, NO_CLIP, f);
}

fn walk(
    tree: &Tree,
    node: NodeId,
    ox: f32,
    oy: f32,
    clip: Rect,
    f: &mut impl FnMut(NodeId, Rect, Rect, &NodeData),
) {
    if !tree.is_visible(node) {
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
    for index in 0..tree.child_count(node) {
        if let Some(child) = tree.child_at(node, index) {
            walk(tree, child, rect.x, rect.y, child_clip, f);
        }
    }
}

/// What lies under a pointer position. A node that swallows pointer input hides everything
/// painted before it (below it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The topmost node that reacts to the pointer (a target, a tooltip or a highlight).
    pub interactive: Option<NodeId>,
    /// The topmost node that carries a tooltip.
    pub tooltip: Option<NodeId>,
    /// Some node under the pointer swallows pointer input.
    pub blocked: bool,
}

/// Probes the tree at `(x, y)` in root coordinates, honouring ancestor clipping. Later siblings
/// paint on top, so they win.
pub fn probe(tree: &Tree, x: f32, y: f32) -> Probe {
    let mut found = Probe::default();
    visit(tree, &mut |id, rect, clip, data| {
        if !rect.intersect(&clip).contains(x, y) {
            return;
        }
        if data.interact.blocking {
            // The topmost blocking node wins: whatever lies under it is not reachable.
            found.blocked = true;
            found.interactive = None;
            found.tooltip = None;
        }
        if data.interact.is_interactive() {
            found.interactive = Some(id);
        }
        if data.interact.tooltip.is_some() {
            found.tooltip = Some(id);
        }
    });
    found
}

/// Whether the node and every ancestor are laid out (not `display: none`).
pub fn is_displayed(tree: &Tree, node: NodeId) -> bool {
    if !tree.contains(node) {
        return false;
    }
    let mut current = Some(node);
    while let Some(id) = current {
        if tree.style(id).display == Display::None {
            return false;
        }
        current = tree.parent(id);
    }
    true
}
