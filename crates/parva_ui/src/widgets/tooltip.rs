//! Nested, lockable tooltips.
//!
//! Hovering a node that carries tooltip content opens level 1 under it. Hovering a line of that
//! tooltip that carries nested content opens level 2 beside it, and so on up to
//! [`MAX_TOOLTIP_DEPTH`]. Neighbouring levels overlap by two pixels so the pointer never crosses
//! a gap on its way in. Clicking inside a level locks it and every level below it: a locked
//! chain survives the pointer leaving and can be walked. `Esc` closes the deepest level; a click
//! anywhere else dismisses everything; hovering another anchor replaces a locked chain.

use std::sync::Arc;

use parva_gfx::Rect;
use taffy::style_helpers::auto;
use taffy::{NodeId, Position, Style};

use crate::explain::{MAX_TOOLTIP_DEPTH, TooltipContent};
use crate::input::Interact;
use crate::localize::parse_markup;
use crate::rich::RichSpec;
use crate::style::{
    TextSpec, Visual, all_sides, border_width, flex_column, flex_row, gap, lpa, pal, px, sides,
};
use crate::theme::Theme;
use crate::tree::{Content, NodeData, Tree};

/// Design constants in logical pixels.
const WIDTH: f32 = 290.0;
const OVERLAP: f32 = 2.0;
const PADDING: f32 = 10.0;
const TEXT_SIZE: f32 = 13.0;
const TITLE_SIZE: f32 = 14.0;
const HINT_SIZE: f32 = 11.0;
const INDENT: f32 = 12.0;

/// The two states of the small hint at the top of a tooltip.
#[derive(Clone, Debug)]
pub struct TooltipLabels {
    /// Shown while the level is not locked.
    pub unlocked: String,
    /// Shown while the level is locked.
    pub locked: String,
}

impl Default for TooltipLabels {
    fn default() -> Self {
        Self {
            unlocked: "click to lock".to_owned(),
            locked: "locked - Esc closes".to_owned(),
        }
    }
}

/// What a tooltip level hangs off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooltipAnchor {
    /// A node of the tree that carries tooltip content.
    Node(NodeId),
    /// The nested line `line` of the level at index `level` (0-based).
    Line {
        /// Index of the level the line belongs to.
        level: usize,
        /// Index of the line in that level's content.
        line: usize,
    },
}

struct NestedRow {
    line: usize,
    node: NodeId,
}

struct Level {
    anchor: TooltipAnchor,
    content: Arc<TooltipContent>,
    node: NodeId,
    hint: NodeId,
    rows: Vec<NestedRow>,
}

/// The open tooltip levels.
pub struct TooltipStack {
    levels: Vec<Level>,
    locked: usize,
    labels: TooltipLabels,
    theme: Theme,
}

impl Default for TooltipStack {
    fn default() -> Self {
        Self::new(TooltipLabels::default())
    }
}

impl TooltipStack {
    /// An empty stack.
    pub fn new(labels: TooltipLabels) -> Self {
        Self {
            levels: Vec::new(),
            locked: 0,
            labels,
            theme: Theme::default(),
        }
    }

    /// The theme colour tokens and icons of markup content resolve against.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// The node of the level at `depth` (1-based).
    pub fn level_node(&self, depth: usize) -> Option<NodeId> {
        self.levels.get(depth.checked_sub(1)?).map(|l| l.node)
    }

    /// Replaces the hint texts.
    pub fn set_labels(&mut self, tree: &mut Tree, labels: TooltipLabels) {
        self.labels = labels;
        self.refresh_hints(tree);
    }

    /// Number of open levels.
    pub fn depth(&self) -> usize {
        self.levels.len()
    }

    /// Number of locked levels (the first `locked` levels).
    pub fn locked(&self) -> usize {
        self.locked
    }

    /// The anchor of the level at `depth` (1-based).
    pub fn anchor(&self, depth: usize) -> Option<TooltipAnchor> {
        self.levels.get(depth.checked_sub(1)?).map(|l| l.anchor)
    }

    /// The content of the level at `depth` (1-based).
    pub fn content(&self, depth: usize) -> Option<&TooltipContent> {
        self.levels
            .get(depth.checked_sub(1)?)
            .map(|l| l.content.as_ref())
    }

    /// The rectangle of the level at `depth` (1-based).
    pub fn level_rect(&self, tree: &Tree, depth: usize) -> Option<Rect> {
        let level = self.levels.get(depth.checked_sub(1)?)?;
        Some(tree.abs_rect(level.node))
    }

    /// The rectangle of the nested line `line` of the level at `depth` (1-based).
    pub fn line_rect(&self, tree: &Tree, depth: usize, line: usize) -> Option<Rect> {
        let level = self.levels.get(depth.checked_sub(1)?)?;
        let row = level.rows.iter().find(|row| row.line == line)?;
        Some(tree.abs_rect(row.node))
    }

    /// The hint text node of the level at `depth` (1-based).
    pub fn hint_node(&self, depth: usize) -> Option<NodeId> {
        self.levels.get(depth.checked_sub(1)?).map(|l| l.hint)
    }

    /// Follows the pointer: opens, keeps or closes levels. `anchor` is the topmost node under
    /// the pointer that carries tooltip content.
    pub fn update(
        &mut self,
        tree: &mut Tree,
        scale: f32,
        pointer: (f32, f32),
        anchor: Option<NodeId>,
    ) {
        let anchor = anchor.and_then(|node| {
            let content = tree.data(node)?.interact.tooltip.clone()?;
            Some((node, content))
        });
        self.update_with(tree, scale, pointer, anchor);
    }

    /// [`TooltipStack::update`] with the content given by the caller: the node the tooltip
    /// hangs off and what it shows. A link in rich text uses this, because the content belongs
    /// to the link and not to the whole node. The caller keeps the `Arc` stable while the
    /// pointer stays on the same link, otherwise the level reopens every frame.
    pub fn update_with(
        &mut self,
        tree: &mut Tree,
        scale: f32,
        pointer: (f32, f32),
        anchor: Option<(NodeId, Arc<TooltipContent>)>,
    ) {
        self.prune(tree);
        let (x, y) = pointer;
        let mut inside = 0;
        for (index, level) in self.levels.iter().enumerate() {
            if tree.abs_rect(level.node).contains(x, y) {
                inside = index + 1;
            }
        }
        // Which anchor is the pointer on? A nested line of an open level wins over a node.
        let mut want: Option<(usize, TooltipAnchor, Arc<TooltipContent>)> = None;
        'levels: for (index, level) in self.levels.iter().enumerate().rev() {
            for row in &level.rows {
                if tree.abs_rect(row.node).contains(x, y)
                    && let Some(nested) = level
                        .content
                        .lines
                        .get(row.line)
                        .and_then(|line| line.nested.clone())
                {
                    let anchor = TooltipAnchor::Line {
                        level: index,
                        line: row.line,
                    };
                    want = Some((index + 1, anchor, nested));
                    break 'levels;
                }
            }
        }
        if want.is_none()
            && let Some((node, content)) = anchor
        {
            if inside == 0 {
                want = Some((0, TooltipAnchor::Node(node), content));
            } else if let Some(owner) = self.level_of(tree, node) {
                // A link in the text of an open level opens its concept as the next one.
                want = Some((owner + 1, TooltipAnchor::Node(node), content));
            }
        }

        let mut keep = inside;
        if let Some((owner, anchor, content)) = want {
            let same = self
                .levels
                .get(owner)
                .is_some_and(|l| l.anchor == anchor && Arc::ptr_eq(&l.content, &content));
            if same {
                keep = keep.max(owner + 1);
            } else if owner < MAX_TOOLTIP_DEPTH {
                self.close_from(tree, owner);
                self.open(tree, scale, anchor, content);
                keep = keep.max(owner + 1);
            }
        }
        self.close_from(tree, keep.max(self.locked));
    }

    /// Moves the levels hanging off `old` to `new`: the same logical node after a reloaded
    /// definition rebuilt it. The content stays what it was until the pointer moves; a locked
    /// chain keeps its place.
    pub fn reanchor(&mut self, old: NodeId, new: NodeId) {
        for level in &mut self.levels {
            if level.anchor == TooltipAnchor::Node(old) {
                level.anchor = TooltipAnchor::Node(new);
            }
        }
    }

    /// The node the first level hangs off, if it hangs off a node.
    pub fn root_anchor(&self) -> Option<NodeId> {
        match self.levels.first()?.anchor {
            TooltipAnchor::Node(node) => Some(node),
            TooltipAnchor::Line { .. } => None,
        }
    }

    /// The index of the level whose card contains `node`.
    fn level_of(&self, tree: &Tree, node: NodeId) -> Option<usize> {
        let mut current = Some(node);
        while let Some(id) = current {
            if let Some(index) = self.levels.iter().position(|level| level.node == id) {
                return Some(index);
            }
            current = tree.parent(id);
        }
        None
    }

    /// Closes the first level whose anchor node was removed or hidden (a rebuilt panel took it
    /// away) and every level below it. Without this, placement would chase a node that is gone.
    pub fn prune(&mut self, tree: &mut Tree) {
        let gone = self.levels.iter().position(|level| match level.anchor {
            TooltipAnchor::Node(node) => !crate::layout::is_displayed(tree, node),
            TooltipAnchor::Line { .. } => false,
        });
        if let Some(index) = gone {
            self.close_from(tree, index);
        }
    }

    /// A press at `pointer`. Returns `true` when it landed inside a level, which then locks
    /// together with every level below it. A press anywhere else dismisses all levels and
    /// returns `false`.
    pub fn press(&mut self, tree: &mut Tree, pointer: (f32, f32)) -> bool {
        let mut inside = 0;
        for (index, level) in self.levels.iter().enumerate() {
            if tree.abs_rect(level.node).contains(pointer.0, pointer.1) {
                inside = index + 1;
            }
        }
        if inside > 0 {
            self.locked = self.locked.max(inside);
            self.refresh_hints(tree);
            return true;
        }
        self.close_from(tree, 0);
        false
    }

    /// `Esc`: closes the deepest level. Returns whether a level was open.
    pub fn escape(&mut self, tree: &mut Tree) -> bool {
        if self.levels.is_empty() {
            return false;
        }
        let keep = self.levels.len() - 1;
        self.close_from(tree, keep);
        true
    }

    /// The pointer left the window: unlocked levels close.
    pub fn pointer_left(&mut self, tree: &mut Tree) {
        self.close_from(tree, self.locked);
    }

    /// Closes every level at index `keep` and deeper (`keep` levels stay).
    pub fn close_from(&mut self, tree: &mut Tree, keep: usize) {
        while self.levels.len() > keep {
            if let Some(level) = self.levels.pop() {
                tree.remove(level.node);
            }
        }
        self.locked = self.locked.min(self.levels.len());
        self.refresh_hints(tree);
    }

    fn open(
        &mut self,
        tree: &mut Tree,
        scale: f32,
        anchor: TooltipAnchor,
        content: Arc<TooltipContent>,
    ) {
        let border = border_width(scale);
        let text_width = (WIDTH - 2.0 * PADDING) * scale;
        let root = tree.root();
        let node = tree.add(
            root,
            Style {
                position: Position::Absolute,
                inset: taffy::Rect {
                    left: lpa(0.0),
                    right: auto(),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                size: taffy::Size {
                    width: px(WIDTH * scale),
                    height: auto(),
                },
                padding: sides(
                    PADDING * scale,
                    8.0 * scale,
                    PADDING * scale,
                    PADDING * scale,
                ),
                border: all_sides(border),
                gap: gap(0.0, 6.0 * scale),
                ..flex_column()
            },
            NodeData {
                visual: Visual {
                    bg: Some(pal::TIP_BG),
                    border: Some((pal::ACCENT, border)),
                    radius: 8.0 * scale,
                    ..Visual::default()
                },
                content: Content::None,
                interact: Interact::blocking(),
            },
        );
        let hint = tree.add_text(
            node,
            Style::default(),
            Visual::default(),
            TextSpec::new(self.labels.unlocked.clone(), HINT_SIZE * scale, pal::MUTED),
        );
        // One text of the content: markup when the content says so, plain text otherwise.
        let theme = self.theme.clone();
        let add = |tree: &mut Tree,
                   parent: NodeId,
                   text: &str,
                   size: f32,
                   color: parva_gfx::Color,
                   bold: bool,
                   wrap: f32,
                   inset: f32| {
            if content.markup {
                let mut spec =
                    RichSpec::from_marked(&parse_markup(text), &theme, size * scale, color)
                        .wrapped(wrap)
                        .inset(inset);
                spec.bold = bold;
                tree.add_rich(parent, Style::default(), Visual::default(), spec);
            } else {
                let mut spec = TextSpec::new(text, size * scale, color)
                    .wrapped(wrap)
                    .inset(inset);
                spec.bold = bold;
                tree.add_text(parent, Style::default(), Visual::default(), spec);
            }
        };
        if !content.title.is_empty() {
            add(
                tree,
                node,
                &content.title,
                TITLE_SIZE,
                pal::TEXT,
                true,
                text_width,
                0.0,
            );
        }
        if let Some(body) = &content.body {
            add(
                tree,
                node,
                body,
                TEXT_SIZE,
                pal::TEXT,
                false,
                text_width,
                0.0,
            );
        }
        let mut rows = Vec::new();
        for (index, line) in content.lines.iter().enumerate() {
            let inset = INDENT * scale * f32::from(line.indent);
            if line.nested.is_some() {
                let row = tree.add(
                    node,
                    Style {
                        padding: sides(8.0 * scale, 5.0 * scale, 8.0 * scale, 5.0 * scale),
                        ..flex_row()
                    },
                    NodeData {
                        visual: Visual {
                            bg: Some(pal::HEADER),
                            hover_bg: Some(pal::HOVER),
                            radius: 4.0 * scale,
                            ..Visual::default()
                        },
                        content: Content::None,
                        interact: Interact {
                            hoverable: true,
                            blocking: true,
                            ..Interact::default()
                        },
                    },
                );
                add(
                    tree,
                    row,
                    &format!("{} \u{203a}", line.text),
                    TEXT_SIZE,
                    pal::ACCENT,
                    false,
                    text_width - 16.0 * scale,
                    0.0,
                );
                rows.push(NestedRow {
                    line: index,
                    node: row,
                });
            } else {
                add(
                    tree,
                    node,
                    &line.text,
                    TEXT_SIZE,
                    pal::TEXT,
                    false,
                    text_width - inset,
                    inset,
                );
            }
        }
        self.levels.push(Level {
            anchor,
            content,
            node,
            hint,
            rows,
        });
        self.refresh_hints(tree);
    }

    fn refresh_hints(&self, tree: &mut Tree) {
        for (index, level) in self.levels.iter().enumerate() {
            let locked = index < self.locked;
            let (label, color) = if locked {
                (&self.labels.locked, pal::ACCENT)
            } else {
                (&self.labels.unlocked, pal::MUTED)
            };
            tree.set_text(level.hint, label);
            tree.set_text_color(level.hint, color);
        }
    }

    /// Positions the levels next to their anchors using the last layout. Levels whose anchor is gone close first. Returns whether any
    /// level moved (the caller lays out again then). `size` is the viewport in pixels.
    pub fn place(&mut self, tree: &mut Tree, size: (f32, f32), scale: f32) -> bool {
        self.prune(tree);
        let (viewport_w, viewport_h) = size;
        let tip_w = WIDTH * scale;
        let mut moved = false;
        for level in &self.levels {
            let own = tree.abs_rect(level.node);
            let (x, y) = match level.anchor {
                TooltipAnchor::Node(node) => {
                    let rect = tree.abs_rect(node);
                    (rect.x, rect.bottom())
                }
                TooltipAnchor::Line { level: owner, line } => {
                    let Some(parent) = self.levels.get(owner) else {
                        continue;
                    };
                    let parent_rect = tree.abs_rect(parent.node);
                    let row_y = parent
                        .rows
                        .iter()
                        .find(|row| row.line == line)
                        .map_or(parent_rect.y, |row| tree.abs_rect(row.node).y);
                    let right = parent_rect.right() - OVERLAP * scale;
                    let x = if right + tip_w > viewport_w {
                        parent_rect.x - tip_w + OVERLAP * scale
                    } else {
                        right
                    };
                    (x, row_y - 8.0 * scale)
                }
            };
            let x = x.clamp(0.0, (viewport_w - tip_w).max(0.0));
            let y = y.clamp(0.0, (viewport_h - own.h).max(0.0));
            let mut style = tree.style(level.node);
            let (left, top) = (lpa(x), lpa(y));
            if style.inset.left != left || style.inset.top != top {
                style.inset.left = left;
                style.inset.top = top;
                moved |= tree.set_style(level.node, style);
            }
        }
        moved
    }
}
