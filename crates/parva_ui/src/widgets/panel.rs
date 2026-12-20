//! A bordered panel with an optional title, and a panel bound to the data layer.

use taffy::{NodeId, Style};

use crate::binding::{Binding, ColumnKey, Snapshot};
use crate::input::Interact;
use crate::style::{TextSpec, Visual, all_sides, border_width, flex_column, gap, pal, sides};
use crate::tree::{NodeData, Tree};

/// Design constants in logical pixels.
const PADDING: f32 = 10.0;
const GAP: f32 = 6.0;
const RADIUS: f32 = 8.0;
const TITLE_SIZE: f32 = 14.0;

/// How a panel is placed and titled.
#[derive(Clone, Debug)]
pub struct PanelSpec {
    /// Placement in the parent (size, position, flex behaviour). Display and direction are set
    /// by the panel.
    pub style: Style,
    /// Heading, if any.
    pub title: Option<String>,
}

impl PanelSpec {
    /// A panel with the given placement and no title.
    pub fn new(style: Style) -> Self {
        Self { style, title: None }
    }

    /// The same panel with a title.
    #[must_use]
    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

/// A panel: a card that swallows pointer input over its area, a title and a body for content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    root: NodeId,
    body: NodeId,
    title: Option<NodeId>,
}

impl Panel {
    /// Adds a panel at the end of `parent`.
    pub fn build(tree: &mut Tree, parent: NodeId, spec: &PanelSpec, scale: f32) -> Self {
        let border = border_width(scale);
        let mut style = Style {
            padding: all_sides(PADDING * scale),
            border: all_sides(border),
            gap: gap(0.0, GAP * scale),
            ..flex_column()
        };
        // The caller's placement wins for everything but display and direction.
        style.size = spec.style.size;
        style.min_size = spec.style.min_size;
        style.max_size = spec.style.max_size;
        style.position = spec.style.position;
        style.inset = spec.style.inset;
        style.margin = spec.style.margin;
        style.flex_grow = spec.style.flex_grow;
        style.flex_shrink = spec.style.flex_shrink;
        style.flex_basis = spec.style.flex_basis;
        style.align_self = spec.style.align_self;

        let root = tree.add(
            parent,
            style,
            NodeData {
                visual: Visual {
                    bg: Some(pal::PANEL),
                    border: Some((pal::BORDER, border)),
                    radius: RADIUS * scale,
                    clip: true,
                    ..Visual::default()
                },
                content: crate::tree::Content::None,
                interact: Interact::blocking(),
            },
        );
        let title = spec.title.as_ref().map(|text| {
            tree.add_text(
                root,
                Style {
                    flex_shrink: 0.0,
                    ..Style::default()
                },
                Visual::default(),
                TextSpec::new(text.clone(), TITLE_SIZE * scale, pal::TEXT).bold(),
            )
        });
        let body = tree.add_box(
            root,
            Style {
                flex_grow: 1.0,
                min_size: taffy::Size {
                    width: crate::style::lpa(0.0),
                    height: crate::style::lpa(0.0),
                },
                gap: gap(0.0, GAP * scale),
                padding: sides(0.0, 0.0, 0.0, 0.0),
                ..flex_column()
            },
            Visual::default(),
        );
        Self { root, body, title }
    }

    /// The panel card.
    pub fn node(&self) -> NodeId {
        self.root
    }

    /// The node content goes into.
    pub fn body(&self) -> NodeId {
        self.body
    }

    /// The title node.
    pub fn title_node(&self) -> Option<NodeId> {
        self.title
    }

    /// Replaces the title text.
    pub fn set_title(&self, tree: &mut Tree, title: &str) -> bool {
        self.title.is_some_and(|node| tree.set_text(node, title))
    }

    /// Removes everything from the body.
    pub fn clear_body(&self, tree: &mut Tree) {
        tree.clear_children(self.body);
    }
}

/// A panel whose content is a function of columns of the simulation. The body is rebuilt only
/// when a column the panel reads changed.
pub struct BoundPanel<T> {
    panel: Panel,
    binding: Binding<T>,
    rebuilds: u64,
}

impl<T> BoundPanel<T> {
    /// Binds `panel` to the columns in `reads`.
    pub fn new(panel: Panel, reads: impl Into<Vec<ColumnKey>>) -> Self {
        Self {
            panel,
            binding: Binding::new(reads),
            rebuilds: 0,
        }
    }

    /// The panel.
    pub fn panel(&self) -> &Panel {
        &self.panel
    }

    /// The binding (its read set and run counter).
    pub fn binding(&self) -> &Binding<T> {
        &self.binding
    }

    /// How many times the body was rebuilt.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    /// Re-runs `query` and rebuilds the body through `build` when a column the panel reads
    /// changed since the last call (or on the first call). The body is emptied before `build`
    /// runs. Returns whether the body was rebuilt.
    pub fn update<S: Snapshot + ?Sized>(
        &mut self,
        tree: &mut Tree,
        snapshot: &S,
        query: impl FnOnce(&S) -> T,
        build: impl FnOnce(&mut Tree, NodeId, &T),
    ) -> bool {
        let Some(value) = self.binding.refresh(snapshot, query) else {
            return false;
        };
        self.panel.clear_body(tree);
        build(tree, self.panel.body(), value);
        self.rebuilds += 1;
        true
    }
}
