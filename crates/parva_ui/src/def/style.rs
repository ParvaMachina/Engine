//! Style fields: their JSON forms and how they land on a taffy style, a node's look and its text.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use taffy::style_helpers::{auto, length, percent};
use taffy::{
    AlignItems, Dimension, Display, FlexDirection, JustifyContent, LengthPercentageAuto, Position,
    Style,
};

use super::StyleDef;
use crate::style::{Visual, all_sides, border_width, gap, sides};
use crate::theme::Theme;
use crate::tree::Content;

/// A length: pixels, `"auto"` or a percentage of the parent (`"50%"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Length {
    /// Logical pixels.
    Px(f32),
    /// `"auto"` or `"<n>%"`.
    Word(String),
}

/// Four sides: one number for all of them or `[left, top, right, bottom]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Sides {
    /// The same on every side.
    All(f32),
    /// Left, top, right, bottom.
    Each([f32; 4]),
}

/// A gap: one number for both axes or `[column, row]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Gap {
    /// The same on both axes.
    Both(f32),
    /// Column gap, row gap.
    Pair([f32; 2]),
}

/// Largest length (or similar number) a definition may give, in logical pixels.
pub(crate) const MAX_NUMBER: f32 = 100_000.0;

/// Checks a number from a definition: finite and within `min..=MAX_NUMBER`. A definition is
/// untrusted, and a zero row height or an infinite width would reach the layout as it is.
pub(crate) fn number(name: &str, value: f32, min: f32) -> Result<f32, String> {
    if value.is_finite() && value >= min && value <= MAX_NUMBER {
        Ok(value)
    } else {
        Err(format!(
            "`{name}` must be a number from {min} to {MAX_NUMBER}, not {value}"
        ))
    }
}

fn percentage(word: &str) -> Result<f32, String> {
    word.strip_suffix('%')
        .and_then(|number| number.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite() && value.abs() <= MAX_NUMBER)
        .map(|value| value / 100.0)
        .ok_or_else(|| {
            format!(
                "`{word}` is not a length: write pixels, \"auto\" or a percentage such as \"50%\""
            )
        })
}

fn dimension(name: &str, value: &Length, scale: f32) -> Result<Dimension, String> {
    match value {
        Length::Px(pixels) => Ok(length(number(name, *pixels, 0.0)? * scale)),
        Length::Word(word) if word == "auto" => Ok(auto()),
        Length::Word(word) => Ok(percent(percentage(word)?)),
    }
}

fn inset(name: &str, value: &Length, scale: f32, min: f32) -> Result<LengthPercentageAuto, String> {
    match value {
        Length::Px(pixels) => Ok(length(number(name, *pixels, min)? * scale)),
        Length::Word(word) if word == "auto" => Ok(auto()),
        Length::Word(word) => Ok(percent(percentage(word)?)),
    }
}

fn four(name: &str, value: &Sides, scale: f32, min: f32) -> Result<[f32; 4], String> {
    let [l, t, r, b] = match value {
        Sides::All(all) => [*all; 4],
        Sides::Each(each) => *each,
    };
    Ok([
        number(name, l, min)? * scale,
        number(name, t, min)? * scale,
        number(name, r, min)? * scale,
        number(name, b, min)? * scale,
    ])
}

fn align(word: &str) -> Result<AlignItems, String> {
    Ok(match word {
        "start" => AlignItems::FLEX_START,
        "end" => AlignItems::FLEX_END,
        "center" => AlignItems::CENTER,
        "stretch" => AlignItems::STRETCH,
        "baseline" => AlignItems::BASELINE,
        other => {
            return Err(format!(
                "`{other}` is not an alignment: use start, end, center, stretch or baseline"
            ));
        }
    })
}

fn justify(word: &str) -> Result<JustifyContent, String> {
    Ok(match word {
        "start" => JustifyContent::FLEX_START,
        "end" => JustifyContent::FLEX_END,
        "center" => JustifyContent::CENTER,
        "space_between" => JustifyContent::SPACE_BETWEEN,
        "space_around" => JustifyContent::SPACE_AROUND,
        "space_evenly" => JustifyContent::SPACE_EVENLY,
        other => {
            return Err(format!(
                "`{other}` is not a justification: use start, end, center, space_between, \
                 space_around or space_evenly"
            ));
        }
    })
}

/// Writes the layout fields `def` sets onto `style`; fields it leaves out are not touched.
pub(crate) fn apply_layout(def: &StyleDef, style: &mut Style, scale: f32) -> Result<(), String> {
    if let Some(direction) = &def.direction {
        style.flex_direction = match direction.as_str() {
            "row" => FlexDirection::Row,
            "column" => FlexDirection::Column,
            other => return Err(format!("`{other}` is not a direction: use row or column")),
        };
    }
    if let Some(grow) = def.grow {
        style.flex_grow = number("grow", grow, 0.0)?;
    }
    if let Some(shrink) = def.shrink {
        style.flex_shrink = number("shrink", shrink, 0.0)?;
    }
    if let Some(value) = &def.width {
        style.size.width = dimension("width", value, scale)?;
    }
    if let Some(value) = &def.height {
        style.size.height = dimension("height", value, scale)?;
    }
    if let Some(value) = &def.min_width {
        style.min_size.width = inset("min_width", value, scale, 0.0)?;
    }
    if let Some(value) = &def.min_height {
        style.min_size.height = inset("min_height", value, scale, 0.0)?;
    }
    if let Some(value) = &def.max_width {
        style.max_size.width = inset("max_width", value, scale, 0.0)?;
    }
    if let Some(value) = &def.max_height {
        style.max_size.height = inset("max_height", value, scale, 0.0)?;
    }
    if let Some(value) = &def.padding {
        let [l, t, r, b] = four("padding", value, scale, 0.0)?;
        style.padding = sides(l, t, r, b);
    }
    if let Some(value) = &def.margin {
        let [l, t, r, b] = four("margin", value, scale, -MAX_NUMBER)?;
        style.margin = taffy::Rect {
            left: length(l),
            top: length(t),
            right: length(r),
            bottom: length(b),
        };
    }
    if let Some(value) = &def.gap {
        style.gap = match value {
            Gap::Both(both) => {
                let both = number("gap", *both, 0.0)? * scale;
                gap(both, both)
            }
            Gap::Pair([column, row]) => gap(
                number("gap", *column, 0.0)? * scale,
                number("gap", *row, 0.0)? * scale,
            ),
        };
    }
    if let Some(word) = &def.align_items {
        style.align_items = align(word)?;
    }
    if let Some(word) = &def.align_self {
        style.align_self = Some(align(word)?);
    }
    if let Some(word) = &def.justify_content {
        style.justify_content = justify(word)?;
    }
    if let Some(word) = &def.position {
        style.position = match word.as_str() {
            "relative" => Position::Relative,
            "absolute" => Position::Absolute,
            other => {
                return Err(format!(
                    "`{other}` is not a position: use relative or absolute"
                ));
            }
        };
    }
    if let Some(value) = &def.left {
        style.inset.left = inset("left", value, scale, -MAX_NUMBER)?;
    }
    if let Some(value) = &def.top {
        style.inset.top = inset("top", value, scale, -MAX_NUMBER)?;
    }
    if let Some(value) = &def.right {
        style.inset.right = inset("right", value, scale, -MAX_NUMBER)?;
    }
    if let Some(value) = &def.bottom {
        style.inset.bottom = inset("bottom", value, scale, -MAX_NUMBER)?;
    }
    if let Some(shown) = def.shown {
        style.display = if shown { Display::Flex } else { Display::None };
    }
    if let Some(width) = def.border_width {
        style.border = all_sides(number("border_width", width, 0.0)? * scale);
    }
    Ok(())
}

fn token(theme: &Theme, name: &str) -> Result<parva_gfx::Color, String> {
    theme
        .color(name)
        .ok_or_else(|| format!("`{name}` is not a colour token of the theme"))
}

/// Writes the look fields `def` sets onto `visual`.
pub(crate) fn apply_visual(
    def: &StyleDef,
    visual: &mut Visual,
    theme: &Theme,
    scale: f32,
) -> Result<(), String> {
    if let Some(name) = &def.bg {
        visual.bg = if name == "none" {
            None
        } else {
            Some(token(theme, name)?)
        };
    }
    if def.border_color.is_some() || def.border_width.is_some() {
        let (old_color, old_width) = visual
            .border
            .unwrap_or((crate::style::pal::BORDER, border_width(scale)));
        let color = match &def.border_color {
            Some(name) => token(theme, name)?,
            None => old_color,
        };
        let width = match def.border_width {
            Some(width) => number("border_width", width, 0.0)? * scale,
            None => old_width,
        };
        visual.border = Some((color, width));
    }
    if let Some(radius) = def.radius {
        visual.radius = number("radius", radius, 0.0)? * scale;
    }
    if let Some(clip) = def.clip {
        visual.clip = clip;
    }
    Ok(())
}

/// Writes the text fields `def` sets onto a text or rich text node.
pub(crate) fn apply_text(
    def: &StyleDef,
    content: &mut Content,
    theme: &Theme,
    scale: f32,
) -> Result<(), String> {
    let color = def
        .text_color
        .as_deref()
        .map(|name| token(theme, name))
        .transpose()?;
    let text_size = def
        .text_size
        .map(|size| number("text_size", size, 1.0))
        .transpose()?;
    let wrap = def.wrap.map(|wrap| number("wrap", wrap, 1.0)).transpose()?;
    match content {
        Content::Text(spec) => {
            if let Some(size) = text_size {
                spec.size = size * scale;
            }
            if let Some(color) = color {
                spec.color = color;
            }
            if let Some(bold) = def.bold {
                spec.bold = bold;
            }
            if let Some(wrap) = wrap {
                spec.wrap = Some(wrap * scale);
            }
        }
        Content::Rich(spec) => {
            if let Some(size) = text_size {
                spec.size = size * scale;
                // Inline icons are as tall as the text.
                for (_, inline) in &mut spec.rich.inline {
                    inline.width = spec.size;
                    inline.height = spec.size;
                }
            }
            if let Some(color) = color {
                spec.color = color;
            }
            if let Some(bold) = def.bold {
                spec.bold = bold;
            }
            if let Some(wrap) = wrap {
                spec.wrap = Some(wrap * scale);
            }
        }
        Content::None => {}
    }
    Ok(())
}
