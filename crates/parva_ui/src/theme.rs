//! Colour tokens and icon colours: what `[c=bad]` and `[icon=gold]` of a translation, and the
//! `bg` and `text_color` of a style class, mean.
//!
//! The default theme has exactly the tokens of the fixed palette in `style::pal`;
//! a UI definition adds or overrides tokens in its `theme` section. A token nobody defines is
//! not an error at paint time: the text keeps its own colour.

use std::collections::BTreeMap;

use parva_gfx::Color;

use crate::style::pal;

/// Parses `#rrggbb` or `#rrggbbaa`.
pub fn parse_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if !hex.is_ascii() || !(hex.len() == 6 || hex.len() == 8) {
        return None;
    }
    let channel = |index: usize| u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok();
    let alpha = if hex.len() == 8 { channel(3)? } else { 255 };
    Some(Color::from_rgba8(
        channel(0)?,
        channel(1)?,
        channel(2)?,
        alpha,
    ))
}

/// The tokens a UI can name.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    colors: BTreeMap<String, Color>,
    icons: BTreeMap<String, String>,
}

impl Default for Theme {
    fn default() -> Self {
        let colors = [
            ("bg", pal::BG),
            ("panel", pal::PANEL),
            ("row_alt", pal::ROW_ALT),
            ("header", pal::HEADER),
            ("border", pal::BORDER),
            ("text", pal::TEXT),
            ("muted", pal::MUTED),
            ("accent", pal::ACCENT),
            ("hover", pal::HOVER),
            ("tip_bg", pal::TIP_BG),
        ]
        .into_iter()
        .map(|(name, color)| (name.to_owned(), color))
        .collect();
        Self {
            colors,
            icons: BTreeMap::new(),
        }
    }
}

impl Theme {
    /// The colour of `token`.
    pub fn color(&self, token: &str) -> Option<Color> {
        self.colors.get(token).copied()
    }

    /// Defines or replaces a colour token.
    pub fn set_color(&mut self, token: impl Into<String>, color: Color) {
        self.colors.insert(token.into(), color);
    }

    /// The colour an inline icon (or an `icon` node) is drawn in: the colour of the token the
    /// icon is mapped to.
    pub fn icon_color(&self, name: &str) -> Option<Color> {
        self.color(self.icons.get(name)?)
    }

    /// Whether an icon of this name is defined.
    pub fn has_icon(&self, name: &str) -> bool {
        self.icons.contains_key(name)
    }

    /// Maps an icon name to a colour token.
    pub fn set_icon(&mut self, name: impl Into<String>, token: impl Into<String>) {
        self.icons.insert(name.into(), token.into());
    }

    /// The token names, sorted.
    pub fn color_tokens(&self) -> impl Iterator<Item = &str> {
        self.colors.keys().map(String::as_str)
    }
}
