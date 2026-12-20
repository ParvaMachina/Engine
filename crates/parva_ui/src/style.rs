//! Colours, the fixed palette, node visuals and small helpers for taffy styles.
//!
//! Every length in the tree is in **physical pixels**: widgets multiply their design constants
//! by the display scale factor once, when they build or restyle nodes. Theming is not part of
//! M1, so the palette is a set of constants.

use parva_gfx::Color;
use taffy::geometry::Rect as TaffyRect;
use taffy::style_helpers::length;
use taffy::{
    Dimension, Display, FlexDirection, LengthPercentage, LengthPercentageAuto, Position, Size,
    Style,
};

/// Opaque colour from 8-bit channels.
pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    rgba(r, g, b, 255)
}

/// Colour from 8-bit channels with alpha.
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::rgba(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    )
}

/// The fixed palette of the M1 widget set.
pub mod pal {
    use super::{Color, rgb, rgba};

    /// Screen background.
    pub const BG: Color = rgb(22, 24, 30);
    /// Panel and card background.
    pub const PANEL: Color = rgb(32, 35, 43);
    /// Alternate table row.
    pub const ROW_ALT: Color = rgb(37, 40, 49);
    /// Header and control background.
    pub const HEADER: Color = rgb(44, 48, 59);
    /// Borders and pressed controls.
    pub const BORDER: Color = rgb(66, 72, 88);
    /// Primary text.
    pub const TEXT: Color = rgb(230, 233, 240);
    /// Secondary text.
    pub const MUTED: Color = rgb(160, 167, 182);
    /// Accent: links, selection, the selected control.
    pub const ACCENT: Color = rgb(110, 168, 255);
    /// Hovered row or control.
    pub const HOVER: Color = rgb(58, 65, 84);
    /// Tooltip background.
    pub const TIP_BG: Color = rgb(46, 51, 64);
    /// Scroll thumb.
    pub const THUMB: Color = rgba(160, 167, 182, 150);
}

/// How a node looks, independent of its text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visual {
    /// Fill.
    pub bg: Option<Color>,
    /// Fill painted instead of `bg` while the pointer is over the node.
    pub hover_bg: Option<Color>,
    /// Fill painted instead of `hover_bg` while the node is pressed.
    pub pressed_bg: Option<Color>,
    /// Inner border `(colour, width)`.
    pub border: Option<(Color, f32)>,
    /// Corner radius.
    pub radius: f32,
    /// Clip descendants (and this node's own text) to the node rectangle.
    pub clip: bool,
}

impl Visual {
    /// A plain filled node.
    pub fn filled(bg: Color) -> Self {
        Self {
            bg: Some(bg),
            ..Self::default()
        }
    }
}

/// A run of single-style text. Sizes are physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct TextSpec {
    /// The text.
    pub text: String,
    /// Font size.
    pub size: f32,
    /// Colour.
    pub color: Color,
    /// Bold weight.
    pub bold: bool,
    /// Maximum line width; `None` keeps the text on one line.
    pub wrap: Option<f32>,
    /// Horizontal inset from the node's left edge; the text is centred vertically.
    pub inset_x: f32,
}

impl TextSpec {
    /// Single-line regular text.
    pub fn new(text: impl Into<String>, size: f32, color: Color) -> Self {
        Self {
            text: text.into(),
            size,
            color,
            bold: false,
            wrap: None,
            inset_x: 0.0,
        }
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
}

/// A length in pixels as a size.
pub fn px(value: f32) -> Dimension {
    length(value)
}

/// A length in pixels as padding, gap or border.
pub fn lp(value: f32) -> LengthPercentage {
    length(value)
}

/// A length in pixels as an inset or margin.
pub fn lpa(value: f32) -> LengthPercentageAuto {
    length(value)
}

/// Equal lengths on all four sides.
pub fn all_sides(value: f32) -> TaffyRect<LengthPercentage> {
    sides(value, value, value, value)
}

/// Left, top, right and bottom lengths.
pub fn sides(left: f32, top: f32, right: f32, bottom: f32) -> TaffyRect<LengthPercentage> {
    TaffyRect {
        left: lp(left),
        right: lp(right),
        top: lp(top),
        bottom: lp(bottom),
    }
}

/// A width and height in pixels.
pub fn size(width: f32, height: f32) -> Size<Dimension> {
    Size {
        width: px(width),
        height: px(height),
    }
}

/// A gap between flex children, columns and rows.
pub fn gap(columns: f32, rows: f32) -> Size<LengthPercentage> {
    Size {
        width: lp(columns),
        height: lp(rows),
    }
}

/// A flex container. `Relative` makes it the containing block of absolutely positioned
/// children (taffy follows CSS: a static box is not one).
pub fn flex(direction: FlexDirection) -> Style {
    Style {
        display: Display::Flex,
        position: Position::Relative,
        flex_direction: direction,
        ..Style::default()
    }
}

/// A flex container laying its children out in a row.
pub fn flex_row() -> Style {
    flex(FlexDirection::Row)
}

/// A flex container laying its children out in a column.
pub fn flex_column() -> Style {
    flex(FlexDirection::Column)
}

/// The border width that stays visible at fractional scale factors (at least one pixel).
pub fn border_width(scale: f32) -> f32 {
    scale.max(1.0)
}
