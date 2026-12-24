//! A push button with enabled, selected, hover and pressed looks, and an optional tooltip.
//!
//! A disabled button keeps its tooltip, so the "why can't I" explanation of a refused command
//! (a [`DenialView`](crate::DenialView)) shows on hover.

use std::sync::Arc;

use taffy::{AlignItems, JustifyContent, NodeId, Style};

use crate::explain::TooltipContent;
use crate::input::{ActionId, Interact, Target};
use crate::style::{TextSpec, Visual, all_sides, border_width, flex_row, pal, sides};
use crate::tree::Tree;

/// Design constants in logical pixels.
const TEXT_SIZE: f32 = 14.0;
const RADIUS: f32 = 6.0;

/// What a button says and does.
#[derive(Clone, Debug)]
pub struct ButtonSpec {
    /// The label.
    pub label: String,
    /// What the application receives on click.
    pub action: ActionId,
    /// Width in logical pixels; `None` fits the label.
    pub width: Option<f32>,
}

impl ButtonSpec {
    /// A button that fits its label.
    pub fn new(label: impl Into<String>, action: ActionId) -> Self {
        Self {
            label: label.into(),
            action,
            width: None,
        }
    }

    /// The same button with a fixed width.
    #[must_use]
    pub fn with_width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
}

/// A button node and its label.
#[derive(Clone, Debug)]
pub struct Button {
    node: NodeId,
    label: NodeId,
    action: ActionId,
    target: Target,
    scale: f32,
    enabled: bool,
    selected: bool,
    tooltip: Option<Arc<TooltipContent>>,
}

impl Button {
    /// Adds a button at the end of `parent`.
    pub fn build(tree: &mut Tree, parent: NodeId, spec: &ButtonSpec, scale: f32) -> Self {
        let border = border_width(scale);
        let mut style = Style {
            align_items: AlignItems::CENTER,
            justify_content: JustifyContent::CENTER,
            padding: sides(12.0 * scale, 6.0 * scale, 12.0 * scale, 6.0 * scale),
            border: all_sides(border),
            flex_shrink: 0.0,
            ..flex_row()
        };
        if let Some(width) = spec.width {
            style.size.width = crate::style::px(width * scale);
        }
        let node = tree.add_box(parent, style, Visual::default());
        let label = tree.add_text(
            node,
            Style::default(),
            Visual::default(),
            TextSpec::new(spec.label.clone(), TEXT_SIZE * scale, pal::TEXT),
        );
        let mut button = Self {
            node,
            label,
            action: spec.action,
            target: Target::Action(spec.action),
            scale,
            enabled: true,
            selected: false,
            tooltip: None,
        };
        button.restyle(tree);
        button
    }

    /// The button node.
    pub fn node(&self) -> NodeId {
        self.node
    }

    /// The label node.
    pub fn label_node(&self) -> NodeId {
        self.label
    }

    /// The action the button emits.
    pub fn action(&self) -> ActionId {
        self.action
    }

    /// What a click means. A button built by hand emits [`Target::Action`] with its action id;
    /// a button of a UI definition points at the definition's action table.
    pub fn target(&self) -> Target {
        self.target
    }

    /// Changes what a click means.
    pub fn set_target(&mut self, tree: &mut Tree, target: Target) {
        if self.target != target {
            self.target = target;
            self.restyle(tree);
        }
    }

    /// Whether the button reacts to clicks.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether the button looks selected.
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Replaces the label text.
    pub fn set_label(&self, tree: &mut Tree, label: &str) -> bool {
        tree.set_text(self.label, label)
    }

    /// Enables or disables the button.
    pub fn set_enabled(&mut self, tree: &mut Tree, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.restyle(tree);
        }
    }

    /// Marks the button as the selected one of a group.
    pub fn set_selected(&mut self, tree: &mut Tree, selected: bool) {
        if self.selected != selected {
            self.selected = selected;
            self.restyle(tree);
        }
    }

    /// Sets or clears the tooltip (typically the explanation of a refusal).
    pub fn set_tooltip(&mut self, tree: &mut Tree, tooltip: Option<TooltipContent>) {
        let tooltip = tooltip.map(Arc::new);
        if tooltip == self.tooltip {
            return;
        }
        self.tooltip = tooltip;
        self.restyle(tree);
    }

    fn restyle(&mut self, tree: &mut Tree) {
        let border = border_width(self.scale);
        let (bg, hover, pressed, text) = match (self.enabled, self.selected) {
            (false, _) => (
                Some(pal::HEADER),
                None,
                None,
                pal::MUTED.with_alpha_scaled(0.55),
            ),
            (true, true) => (
                Some(pal::ACCENT),
                Some(pal::ACCENT),
                Some(pal::ACCENT),
                pal::BG,
            ),
            (true, false) => (
                Some(pal::HEADER),
                Some(pal::HOVER),
                Some(pal::BORDER),
                pal::TEXT,
            ),
        };
        let visual = Visual {
            bg,
            hover_bg: hover,
            pressed_bg: pressed,
            border: Some((pal::BORDER, border)),
            radius: RADIUS * self.scale,
            clip: false,
        };
        let interact = Interact {
            target: Some(self.target),
            tooltip: self.tooltip.clone(),
            hoverable: true,
            blocking: true,
            enabled: self.enabled,
        };
        tree.modify(self.node, |data| {
            data.visual = visual;
            data.interact = interact;
        });
        tree.set_text_color(self.label, text);
    }
}
