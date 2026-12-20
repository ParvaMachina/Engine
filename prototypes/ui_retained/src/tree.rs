//! Retained node tree.
//!
//! The tree is a thin layer over `taffy::TaffyTree`: every node owns its taffy
//! style (layout input) and a [`NodeData`] payload (what to paint). Widgets
//! mutate nodes in place; only mutations that change something mark taffy
//! dirty, so an idle frame costs a cache hit instead of a layout pass.

use taffy::{Display, NodeId, Style, TaffyTree, TraversePartialTree};

/// Straight (non-premultiplied) RGBA color, 0..=1 per channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub [f32; 4]);

impl Color {
    /// Opaque color from 8-bit sRGB channels.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    /// Color from 8-bit sRGB channels with alpha.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            a as f32 / 255.0,
        ])
    }
}

/// Axis-aligned rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// An effectively unbounded rectangle (no clipping).
    pub const INFINITE: Rect = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn intersect(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        Rect::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

/// How a node looks, independent of its text.
#[derive(Clone, Debug, Default)]
pub struct Visual {
    pub bg: Option<Color>,
    /// Painted instead of `bg` while the pointer is over the node.
    pub hover_bg: Option<Color>,
    pub border: Option<(Color, f32)>,
    pub radius: f32,
    /// Clip descendants (and this node's own text) to the node rectangle.
    pub clip: bool,
}

/// A run of single-style text.
#[derive(Clone, Debug)]
pub struct TextSpec {
    pub text: String,
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    /// Maximum line width in pixels; `None` keeps the text on one line.
    pub wrap: Option<f32>,
    /// Horizontal inset from the node's left edge; text is centered vertically.
    pub inset_x: f32,
}

/// What a node paints besides its box.
#[derive(Clone, Debug)]
pub enum Content {
    None,
    Text(TextSpec),
}

/// Per-node payload stored in the taffy tree as node context.
#[derive(Clone, Debug)]
pub struct NodeData {
    pub visual: Visual,
    pub content: Content,
}

/// The retained tree: taffy for layout, [`NodeData`] for painting.
pub struct Tree {
    taffy: TaffyTree<NodeData>,
    root: NodeId,
}

impl Tree {
    /// Creates a tree with a single root box.
    pub fn new(root_style: Style, visual: Visual) -> Self {
        let mut taffy = TaffyTree::new();
        let root = taffy
            .new_leaf_with_context(
                root_style,
                NodeData {
                    visual,
                    content: Content::None,
                },
            )
            .expect("root node");
        Self { taffy, root }
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Total nodes currently alive in the tree (the "virtualization" metric).
    pub fn node_count(&self) -> usize {
        self.taffy.total_node_count()
    }

    pub(crate) fn taffy_mut(&mut self) -> &mut TaffyTree<NodeData> {
        &mut self.taffy
    }

    /// Adds a box child at the end of `parent`.
    pub fn add_box(&mut self, parent: NodeId, style: Style, visual: Visual) -> NodeId {
        self.add(
            parent,
            style,
            NodeData {
                visual,
                content: Content::None,
            },
        )
    }

    /// Adds a text child at the end of `parent`.
    pub fn add_text(
        &mut self,
        parent: NodeId,
        style: Style,
        visual: Visual,
        spec: TextSpec,
    ) -> NodeId {
        self.add(
            parent,
            style,
            NodeData {
                visual,
                content: Content::Text(spec),
            },
        )
    }

    fn add(&mut self, parent: NodeId, style: Style, data: NodeData) -> NodeId {
        let id = self
            .taffy
            .new_leaf_with_context(style, data)
            .expect("new node");
        self.taffy.add_child(parent, id).expect("add child");
        id
    }

    /// Removes `node` and its whole subtree.
    pub fn remove(&mut self, node: NodeId) {
        let kids = self.taffy.children(node).unwrap_or_default();
        for kid in kids {
            self.remove(kid);
        }
        if let Some(parent) = self.taffy.parent(node) {
            let _ = self.taffy.remove_child(parent, node);
        }
        let _ = self.taffy.remove(node);
    }

    pub fn child_count(&self, node: NodeId) -> usize {
        self.taffy.child_count(node)
    }

    pub fn child_at(&self, node: NodeId, index: usize) -> Option<NodeId> {
        self.taffy.child_at_index(node, index).ok()
    }

    pub fn data(&self, node: NodeId) -> Option<&NodeData> {
        self.taffy.get_node_context(node)
    }

    pub fn style(&self, node: NodeId) -> &Style {
        self.taffy.style(node).expect("style")
    }

    /// Replaces the taffy style when it differs; marks layout dirty only then.
    pub fn set_style(&mut self, node: NodeId, style: Style) -> bool {
        if self.taffy.style(node).map(|s| s == &style).unwrap_or(false) {
            return false;
        }
        let _ = self.taffy.set_style(node, style);
        true
    }

    /// Shows or hides a node (`display: none`) without touching other style.
    pub fn set_visible(&mut self, node: NodeId, visible: bool) -> bool {
        let want = if visible {
            Display::Flex
        } else {
            Display::None
        };
        let mut style = self.style(node).clone();
        if style.display == want {
            return false;
        }
        style.display = want;
        let _ = self.taffy.set_style(node, style);
        true
    }

    /// Replaces the text of a text node. Returns `true` (and marks layout
    /// dirty) only when the string actually changed.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        let changed = match self.taffy.get_node_context_mut(node) {
            Some(NodeData {
                content: Content::Text(spec),
                ..
            }) if spec.text != text => {
                spec.text.clear();
                spec.text.push_str(text);
                true
            }
            _ => false,
        };
        if changed {
            let _ = self.taffy.mark_dirty(node);
        }
        changed
    }

    /// Changes the text color of a text node (paint only).
    pub fn set_text_color(&mut self, node: NodeId, color: Color) {
        if let Some(NodeData {
            content: Content::Text(spec),
            ..
        }) = self.taffy.get_node_context_mut(node)
        {
            spec.color = color;
        }
    }

    /// Changes the background of a node (paint only).
    pub fn set_bg(&mut self, node: NodeId, bg: Option<Color>) {
        if let Some(data) = self.taffy.get_node_context_mut(node) {
            data.visual.bg = bg;
        }
    }

    /// Node rectangle relative to its parent (taffy output).
    pub fn local_rect(&self, node: NodeId) -> Rect {
        match self.taffy.layout(node) {
            Ok(l) => Rect::new(l.location.x, l.location.y, l.size.width, l.size.height),
            Err(_) => Rect::default(),
        }
    }

    /// Node rectangle in root coordinates (sum of parent offsets).
    pub fn abs_rect(&self, node: NodeId) -> Rect {
        let mut rect = self.local_rect(node);
        let mut cur = node;
        while let Some(parent) = self.taffy.parent(cur) {
            let p = self.local_rect(parent);
            rect.x += p.x;
            rect.y += p.y;
            cur = parent;
        }
        rect
    }
}
