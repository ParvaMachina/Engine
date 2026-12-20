//! A line or paragraph of text.

use parva_gfx::Color;
use taffy::{NodeId, Style};

use crate::style::{TextSpec, Visual, pal};
use crate::tree::Tree;

/// How a label looks. Sizes are logical pixels; the widget applies the scale factor.
#[derive(Clone, Debug)]
pub struct LabelSpec {
    /// The text.
    pub text: String,
    /// Font size in logical pixels.
    pub size: f32,
    /// Colour.
    pub color: Color,
    /// Bold weight.
    pub bold: bool,
    /// Wrap width in logical pixels; `None` keeps one line.
    pub wrap: Option<f32>,
}

impl LabelSpec {
    /// Regular 14 px primary-colour text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            size: 14.0,
            color: pal::TEXT,
            bold: false,
            wrap: None,
        }
    }

    /// The same label in the secondary colour.
    #[must_use]
    pub fn muted(mut self) -> Self {
        self.color = pal::MUTED;
        self
    }

    /// The same label in bold.
    #[must_use]
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// The same label at another size.
    #[must_use]
    pub fn sized(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// The same label wrapped at `width` logical pixels.
    #[must_use]
    pub fn wrapped(mut self, width: f32) -> Self {
        self.wrap = Some(width);
        self
    }
}

/// A text node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    node: NodeId,
}

impl Label {
    /// Adds a label at the end of `parent`.
    pub fn build(tree: &mut Tree, parent: NodeId, spec: &LabelSpec, scale: f32) -> Self {
        let mut text = TextSpec::new(spec.text.clone(), spec.size * scale, spec.color);
        text.bold = spec.bold;
        text.wrap = spec.wrap.map(|w| w * scale);
        Self {
            node: tree.add_text(parent, Style::default(), Visual::default(), text),
        }
    }

    /// The node.
    pub fn node(&self) -> NodeId {
        self.node
    }

    /// Replaces the text; layout is invalidated only when it differs.
    pub fn set_text(&self, tree: &mut Tree, text: &str) -> bool {
        tree.set_text(self.node, text)
    }

    /// Changes the colour.
    pub fn set_color(&self, tree: &mut Tree, color: Color) {
        tree.set_text_color(self.node, color);
    }
}
