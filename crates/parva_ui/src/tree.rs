//! The retained node tree.
//!
//! A thin layer over `taffy::TaffyTree`: every node owns its taffy style (layout input) and a
//! [`NodeData`] payload (what to paint and how the node reacts to input). Widgets mutate nodes
//! in place; only mutations that change something mark taffy dirty, so an idle frame costs a
//! cache hit instead of a layout pass.

use parva_gfx::{Color, Rect};
use taffy::{Display, NodeId, Style, TaffyTree, TraversePartialTree};

use crate::input::Interact;
use crate::rich::RichSpec;
use crate::style::{TextSpec, Visual};

/// What a node paints besides its box.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// Nothing.
    None,
    /// A run of text.
    Text(TextSpec),
    /// Text with several styles, inline icons and links.
    Rich(RichSpec),
}

/// Per-node payload stored in the taffy tree as node context.
#[derive(Clone, Debug)]
pub struct NodeData {
    /// Box appearance.
    pub visual: Visual,
    /// Text, if any.
    pub content: Content,
    /// How the node reacts to the pointer.
    pub interact: Interact,
}

impl NodeData {
    /// A box without text and without any reaction to input.
    pub fn boxed(visual: Visual) -> Self {
        Self {
            visual,
            content: Content::None,
            interact: Interact::default(),
        }
    }

    /// A text node without any reaction to input.
    pub fn text(visual: Visual, spec: TextSpec) -> Self {
        Self {
            visual,
            content: Content::Text(spec),
            interact: Interact::default(),
        }
    }

    /// A rich text node. It is hoverable when the text has links, so that the pointer reaches
    /// them (the topmost hoverable node under the pointer is the one a link is looked up in).
    pub fn rich(visual: Visual, spec: RichSpec) -> Self {
        let interact = Interact {
            hoverable: spec.has_links(),
            ..Interact::default()
        };
        Self {
            visual,
            content: Content::Rich(spec),
            interact,
        }
    }
}

/// The retained tree: taffy for layout, [`NodeData`] for painting and input.
pub struct Tree {
    taffy: TaffyTree<NodeData>,
    root: NodeId,
}

impl Tree {
    /// A tree with a single root box.
    pub fn new(root_style: Style, visual: Visual) -> Self {
        let mut taffy = TaffyTree::new();
        // Creating a leaf never fails; an empty tree is the only safe fallback otherwise.
        let root = taffy
            .new_leaf_with_context(root_style, NodeData::boxed(visual))
            .unwrap_or_else(|_| unreachable!("taffy leaf creation is infallible"));
        Self { taffy, root }
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Nodes currently alive (the virtualisation metric).
    pub fn node_count(&self) -> usize {
        self.taffy.total_node_count()
    }

    pub(crate) fn taffy_mut(&mut self) -> &mut TaffyTree<NodeData> {
        &mut self.taffy
    }

    /// Adds a box child at the end of `parent`.
    pub fn add_box(&mut self, parent: NodeId, style: Style, visual: Visual) -> NodeId {
        self.add(parent, style, NodeData::boxed(visual))
    }

    /// Adds a text child at the end of `parent`.
    pub fn add_text(
        &mut self,
        parent: NodeId,
        style: Style,
        visual: Visual,
        spec: TextSpec,
    ) -> NodeId {
        self.add(parent, style, NodeData::text(visual, spec))
    }

    /// Adds a rich text child at the end of `parent`.
    pub fn add_rich(
        &mut self,
        parent: NodeId,
        style: Style,
        visual: Visual,
        spec: RichSpec,
    ) -> NodeId {
        self.add(parent, style, NodeData::rich(visual, spec))
    }

    /// Moves `node` to position `index` among the children of its parent.
    pub fn move_child(&mut self, node: NodeId, index: usize) {
        let Some(parent) = self.parent(node) else {
            return;
        };
        let _ = self.taffy.remove_child(parent, node);
        let count = self.taffy.child_count(parent);
        let _ = self
            .taffy
            .insert_child_at_index(parent, index.min(count), node);
    }

    /// Whether `node` is alive in this tree. A handle to a removed node (a tooltip anchor in a
    /// rebuilt panel, a table in a cleared body) is not.
    ///
    /// taffy indexes its slot maps directly and panics on a removed handle, so every accessor
    /// below checks this first: they return neutral values (`None`, an empty rectangle, the
    /// default style) for a stale handle instead. Every node carries a payload, which is what
    /// makes the payload lookup a safe liveness test.
    pub fn contains(&self, node: NodeId) -> bool {
        self.taffy.get_node_context(node).is_some()
    }

    /// Adds a child with a ready payload at the end of `parent`. When `parent` is stale the new
    /// node is dropped and its (stale) handle returned.
    pub fn add(&mut self, parent: NodeId, style: Style, data: NodeData) -> NodeId {
        let id = self
            .taffy
            .new_leaf_with_context(style, data)
            .unwrap_or_else(|_| unreachable!("taffy leaf creation is infallible"));
        if !self.contains(parent) || self.taffy.add_child(parent, id).is_err() {
            tracing::warn!("parent node does not exist; the new node was dropped");
            let _ = self.taffy.remove(id);
        }
        id
    }

    /// Removes `node` and its whole subtree. The root cannot be removed.
    pub fn remove(&mut self, node: NodeId) {
        if node == self.root || !self.contains(node) {
            return;
        }
        for kid in self.taffy.children(node).unwrap_or_default() {
            self.remove(kid);
        }
        if let Some(parent) = self.taffy.parent(node) {
            let _ = self.taffy.remove_child(parent, node);
        }
        let _ = self.taffy.remove(node);
    }

    /// Removes every child of `node`.
    pub fn clear_children(&mut self, node: NodeId) {
        if !self.contains(node) {
            return;
        }
        for kid in self.taffy.children(node).unwrap_or_default() {
            self.remove(kid);
        }
    }

    /// Number of children.
    pub fn child_count(&self, node: NodeId) -> usize {
        if !self.contains(node) {
            return 0;
        }
        self.taffy.child_count(node)
    }

    /// The `index`-th child.
    pub fn child_at(&self, node: NodeId, index: usize) -> Option<NodeId> {
        if !self.contains(node) {
            return None;
        }
        self.taffy.child_at_index(node, index).ok()
    }

    /// The parent of `node`.
    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        if !self.contains(node) {
            return None;
        }
        self.taffy.parent(node)
    }

    /// The payload of `node`.
    pub fn data(&self, node: NodeId) -> Option<&NodeData> {
        self.taffy.get_node_context(node)
    }

    /// Changes the payload through `f`. Marks layout dirty when the text changes.
    pub fn modify(&mut self, node: NodeId, f: impl FnOnce(&mut NodeData)) {
        if let Some(data) = self.taffy.get_node_context_mut(node) {
            let before = data.content.clone();
            f(data);
            if data.content != before {
                let _ = self.taffy.mark_dirty(node);
            }
        }
    }

    /// The taffy style of `node` (default style for a stale handle).
    pub fn style(&self, node: NodeId) -> Style {
        if !self.contains(node) {
            return Style::default();
        }
        self.taffy.style(node).cloned().unwrap_or_default()
    }

    /// Whether the node is laid out and painted (not `display: none`).
    pub fn is_visible(&self, node: NodeId) -> bool {
        self.contains(node)
            && self
                .taffy
                .style(node)
                .is_ok_and(|style| style.display != Display::None)
    }

    /// Replaces the taffy style when it differs; marks layout dirty only then.
    pub fn set_style(&mut self, node: NodeId, style: Style) -> bool {
        if !self.contains(node) {
            return false;
        }
        if self
            .taffy
            .style(node)
            .is_ok_and(|current| current == &style)
        {
            return false;
        }
        let _ = self.taffy.set_style(node, style);
        true
    }

    /// Shows or hides a node without touching the rest of its style.
    pub fn set_visible(&mut self, node: NodeId, visible: bool) -> bool {
        if !self.contains(node) {
            return false;
        }
        let want = if visible {
            Display::Flex
        } else {
            Display::None
        };
        let mut style = self.style(node);
        if style.display == want {
            return false;
        }
        style.display = want;
        let _ = self.taffy.set_style(node, style);
        true
    }

    /// Replaces the text of a text node. Returns `true` (and marks layout dirty) only when the
    /// string actually changed.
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

    /// The text of a text node (the visible text of a rich one).
    pub fn text(&self, node: NodeId) -> Option<&str> {
        match &self.data(node)?.content {
            Content::Text(spec) => Some(&spec.text),
            Content::Rich(spec) => Some(spec.text()),
            Content::None => None,
        }
    }

    /// The rich text of a rich text node.
    pub fn rich(&self, node: NodeId) -> Option<&RichSpec> {
        match &self.data(node)?.content {
            Content::Rich(spec) => Some(spec),
            _ => None,
        }
    }

    /// Replaces the rich text of a rich text node. Returns `true` (and marks layout dirty) only
    /// when it actually changed.
    pub fn set_rich(&mut self, node: NodeId, spec: RichSpec) -> bool {
        let changed = match self.taffy.get_node_context_mut(node) {
            Some(data) if matches!(data.content, Content::Rich(_)) => {
                if matches!(&data.content, Content::Rich(old) if *old == spec) {
                    false
                } else {
                    data.interact.hoverable = spec.has_links();
                    data.content = Content::Rich(spec);
                    true
                }
            }
            _ => false,
        };
        if changed {
            let _ = self.taffy.mark_dirty(node);
        }
        changed
    }

    /// Changes the colour of a text node (paint only).
    pub fn set_text_color(&mut self, node: NodeId, color: Color) {
        if let Some(NodeData {
            content: Content::Text(spec),
            ..
        }) = self.taffy.get_node_context_mut(node)
        {
            spec.color = color;
        }
    }

    /// Changes the fill of a node (paint only).
    pub fn set_bg(&mut self, node: NodeId, bg: Option<Color>) {
        if let Some(data) = self.taffy.get_node_context_mut(node) {
            data.visual.bg = bg;
        }
    }

    /// Replaces how the node reacts to input.
    pub fn set_interact(&mut self, node: NodeId, interact: Interact) {
        if let Some(data) = self.taffy.get_node_context_mut(node) {
            data.interact = interact;
        }
    }

    /// Node rectangle relative to its parent (taffy output).
    pub fn local_rect(&self, node: NodeId) -> Rect {
        if !self.contains(node) {
            return Rect::default();
        }
        match self.taffy.layout(node) {
            Ok(l) => Rect::new(l.location.x, l.location.y, l.size.width, l.size.height),
            Err(_) => Rect::default(),
        }
    }

    /// Node rectangle in root coordinates (sum of parent offsets).
    pub fn abs_rect(&self, node: NodeId) -> Rect {
        if !self.contains(node) {
            return Rect::default();
        }
        let mut rect = self.local_rect(node);
        let mut current = node;
        while let Some(parent) = self.taffy.parent(current) {
            let p = self.local_rect(parent);
            rect.x += p.x;
            rect.y += p.y;
            current = parent;
        }
        rect
    }
}
