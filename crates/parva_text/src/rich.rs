//! Multi-style text: the input of [`FontSystem::shape_rich`](crate::FontSystem::shape_rich).
//!
//! A [`RichText`] is a string, styled byte ranges over it, and inline boxes (icons) at marked
//! positions. It knows nothing about markup: the UI turns the translator's tags into these
//! ranges and resolves colour tokens and icon names into colours and sizes.

use std::hash::{Hash, Hasher};
use std::ops::Range;

use parva_gfx::Color;

/// The character an inline box stands on in the text. Shaping places the box at that
/// character; it must be exactly at the box's `index`.
pub const INLINE_BOX_CHAR: char = '\u{FFFC}';

/// How one span of a [`RichText`] differs from the base [`TextStyle`](crate::TextStyle).
/// Spans may overlap; where they do, a later span's colour, weight and link win over an
/// earlier one's, and the flags add up.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpanStyle {
    /// Glyph colour. `None` keeps whatever colour the caller draws the text with.
    pub color: Option<Color>,
    /// Weight on the CSS scale, replacing the base weight.
    pub weight: Option<u16>,
    /// Italic (an oblique is synthesised when the family has none).
    pub italic: bool,
    /// An underline under the span, see [`ShapedText::underlines`](crate::ShapedText::underlines).
    pub underline: bool,
    /// A link the span belongs to; the shaped text reports where it ended up
    /// ([`ShapedText::link_rects`](crate::ShapedText::link_rects)). The meaning of the number
    /// is the caller's.
    pub link: Option<u32>,
}

impl PartialEq for SpanStyle {
    fn eq(&self, other: &Self) -> bool {
        self.color.map(|c| c.0.map(f32::to_bits)) == other.color.map(|c| c.0.map(f32::to_bits))
            && self.weight == other.weight
            && self.italic == other.italic
            && self.underline == other.underline
            && self.link == other.link
    }
}

impl Eq for SpanStyle {}

impl Hash for SpanStyle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.color.map(|c| c.0.map(f32::to_bits)).hash(state);
        self.weight.hash(state);
        self.italic.hash(state);
        self.underline.hash(state);
        self.link.hash(state);
    }
}

/// A box laid out in the line like a character: an icon. Sizes are logical pixels (scaled with
/// the text).
#[derive(Clone, Copy, Debug)]
pub struct InlineBox {
    /// An identifier of the caller's, copied to [`PlacedBox::id`](crate::PlacedBox::id).
    pub id: u32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels; the box sits on the baseline.
    pub height: f32,
}

impl PartialEq for InlineBox {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.width.to_bits() == other.width.to_bits()
            && self.height.to_bits() == other.height.to_bits()
    }
}

impl Eq for InlineBox {}

impl Hash for InlineBox {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.width.to_bits().hash(state);
        self.height.to_bits().hash(state);
    }
}

/// Text with several styles in it.
///
/// Spans and boxes that do not fit the text (a range past the end, not on character
/// boundaries, or empty; a box whose index is not on an [`INLINE_BOX_CHAR`]) are ignored when
/// shaping, so malformed input degrades to less styling and never fails.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RichText {
    /// The text. Inline boxes occupy one [`INLINE_BOX_CHAR`] each.
    pub text: String,
    /// Styled byte ranges.
    pub spans: Vec<(Range<u32>, SpanStyle)>,
    /// Inline boxes by byte index into `text`.
    pub inline: Vec<(u32, InlineBox)>,
}

impl RichText {
    /// An empty text, to be built with [`RichText::plain`], [`RichText::bold`] and friends.
    pub fn new() -> Self {
        Self::default()
    }

    /// Unstyled text.
    pub fn from_text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Appends unstyled text.
    #[must_use]
    pub fn plain(mut self, text: &str) -> Self {
        self.text.push_str(text);
        self
    }

    /// Appends text with a style.
    #[must_use]
    pub fn styled(mut self, text: &str, style: SpanStyle) -> Self {
        let start = to_u32(self.text.len());
        self.text.push_str(text);
        let end = to_u32(self.text.len());
        if start < end {
            self.spans.push((start..end, style));
        }
        self
    }

    /// Appends bold text.
    #[must_use]
    pub fn bold(self, text: &str) -> Self {
        self.styled(
            text,
            SpanStyle {
                weight: Some(700),
                ..SpanStyle::default()
            },
        )
    }

    /// Appends italic text.
    #[must_use]
    pub fn italic(self, text: &str) -> Self {
        self.styled(
            text,
            SpanStyle {
                italic: true,
                ..SpanStyle::default()
            },
        )
    }

    /// Appends coloured text.
    #[must_use]
    pub fn colored(self, text: &str, color: Color) -> Self {
        self.styled(
            text,
            SpanStyle {
                color: Some(color),
                ..SpanStyle::default()
            },
        )
    }

    /// Appends underlined text that belongs to link number `link`.
    #[must_use]
    pub fn link(self, text: &str, link: u32) -> Self {
        self.styled(
            text,
            SpanStyle {
                underline: true,
                link: Some(link),
                ..SpanStyle::default()
            },
        )
    }

    /// Appends an inline box.
    #[must_use]
    pub fn inline_box(mut self, inline_box: InlineBox) -> Self {
        let index = to_u32(self.text.len());
        self.text.push(INLINE_BOX_CHAR);
        self.inline.push((index, inline_box));
        self
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
