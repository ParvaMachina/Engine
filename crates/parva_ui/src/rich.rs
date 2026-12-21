//! Rich text as a node's content: the translator's tags turned into styled spans.
//!
//! `parva_l10n::markup` owns the grammar and `parva_text` shapes styled text; this module is
//! the glue the UI owns (ADR-014): colour tokens become theme colours, icon names become
//! inline boxes drawn in the icon's colour, and every link target gets a number the shaped text
//! reports back after line breaking.

use parva_gfx::Color;
use parva_l10n::markup::{Marked, SpanKind};
use parva_text::{InlineBox, RichText, SpanStyle};

use crate::style::TextSpec;
use crate::theme::Theme;

/// Weight of bold spans on the CSS scale.
const BOLD_WEIGHT: u16 = 700;

/// Rich text and how it is drawn. Sizes are physical pixels, like [`TextSpec`].
#[derive(Clone, Debug, PartialEq)]
pub struct RichSpec {
    /// The styled text.
    pub rich: RichText,
    /// Link targets; the number in a span's `link` is an index into this list. A target that
    /// occurs twice has one number, so every piece of it reacts alike.
    pub links: Vec<String>,
    /// Inline icons by box id: the name and the colour it resolved to.
    pub icons: Vec<(String, Option<Color>)>,
    /// Font size.
    pub size: f32,
    /// Colour of text that no span colours.
    pub color: Color,
    /// Bold base weight.
    pub bold: bool,
    /// Maximum line width; `None` keeps the text on one line.
    pub wrap: Option<f32>,
    /// Horizontal inset from the node's left edge; the block is centred vertically.
    pub inset_x: f32,
    /// Colour of links and of the highlight under the hovered one.
    pub link_color: Color,
}

impl RichSpec {
    /// Unstyled text.
    pub fn plain(text: impl Into<String>, size: f32, color: Color, link_color: Color) -> Self {
        Self {
            rich: RichText::from_text(text),
            links: Vec::new(),
            icons: Vec::new(),
            size,
            color,
            bold: false,
            wrap: None,
            inset_x: 0.0,
            link_color,
        }
    }

    /// Parsed markup with its tags resolved against `theme`.
    pub fn from_marked(marked: &Marked, theme: &Theme, size: f32, color: Color) -> Self {
        let link_color = theme.color("accent").unwrap_or(color);
        let mut spec = Self::plain("", size, color, link_color);
        spec.set_marked(marked, theme);
        spec
    }

    /// Replaces the text, keeping size, colour and the other looks.
    pub fn set_marked(&mut self, marked: &Marked, theme: &Theme) {
        self.link_color = theme.color("accent").unwrap_or(self.color);
        self.links.clear();
        self.icons.clear();
        let mut rich = RichText::from_text(marked.text.clone());
        for span in &marked.spans {
            let (Ok(start), Ok(end)) = (
                u32::try_from(span.range.start),
                u32::try_from(span.range.end),
            ) else {
                continue;
            };
            let style = match &span.kind {
                SpanKind::Bold => SpanStyle {
                    weight: Some(BOLD_WEIGHT),
                    ..SpanStyle::default()
                },
                SpanKind::Italic => SpanStyle {
                    italic: true,
                    ..SpanStyle::default()
                },
                SpanKind::Color(token) => SpanStyle {
                    color: theme.color(token),
                    ..SpanStyle::default()
                },
                SpanKind::Link(target) => {
                    let number = match self.links.iter().position(|known| known == target) {
                        Some(number) => number,
                        None => {
                            self.links.push(target.clone());
                            self.links.len() - 1
                        }
                    };
                    SpanStyle {
                        color: Some(self.link_color),
                        underline: true,
                        link: u32::try_from(number).ok(),
                        ..SpanStyle::default()
                    }
                }
            };
            rich.spans.push((start..end, style));
        }
        for icon in &marked.icons {
            let Ok(index) = u32::try_from(icon.offset) else {
                continue;
            };
            let id = u32::try_from(self.icons.len()).unwrap_or(u32::MAX);
            self.icons
                .push((icon.name.clone(), theme.icon_color(&icon.name)));
            rich.inline.push((
                index,
                InlineBox {
                    id,
                    width: self.size,
                    height: self.size,
                },
            ));
        }
        self.rich = rich;
    }

    /// The same text in bold.
    #[must_use]
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// The same text wrapped at `width` pixels.
    #[must_use]
    pub fn wrapped(mut self, width: f32) -> Self {
        self.wrap = Some(width);
        self
    }

    /// The same text inset from the left edge.
    #[must_use]
    pub fn inset(mut self, inset_x: f32) -> Self {
        self.inset_x = inset_x;
        self
    }

    /// The visible text (icons are one object-replacement character each).
    pub fn text(&self) -> &str {
        &self.rich.text
    }

    /// Whether the text has a link in it.
    pub fn has_links(&self) -> bool {
        !self.links.is_empty()
    }

    /// The target of link number `number`.
    pub fn link_target(&self, number: u32) -> Option<&str> {
        self.links
            .get(usize::try_from(number).ok()?)
            .map(String::as_str)
    }

    /// The text as a plain [`TextSpec`], for measurers that cannot shape rich text.
    pub fn as_plain(&self) -> TextSpec {
        TextSpec {
            text: self.rich.text.clone(),
            size: self.size,
            color: self.color,
            bold: self.bold,
            wrap: self.wrap,
            inset_x: self.inset_x,
        }
    }
}
