//! Localisation in the UI: the glue between `parva_l10n` and text nodes.

use parva_l10n::{Arg, Localization, markup};

use crate::explain::Localizer;

/// Where a node's text comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextSrc {
    /// Text that is shown as written.
    Literal(String),
    /// A message key of the localisation; the first update formats it, and every update after
    /// a change of locale or sources formats it again.
    Key(String),
}

/// Lets a [`DenialView`](crate::DenialView) speak the player's language: the key is a message of
/// the localisation and the parameters are its text arguments.
#[derive(Clone, Copy)]
pub struct L10nLocalizer<'a>(pub &'a Localization);

impl Localizer for L10nLocalizer<'_> {
    fn message(&self, key: &str, params: &[(String, String)]) -> String {
        let args: Vec<(&str, Arg)> = params
            .iter()
            .map(|(name, value)| (name.as_str(), Arg::Text(value.clone())))
            .collect();
        self.0.format(key, &args)
    }
}

/// Parses translation markup for display. A malformed string shows without styling and the
/// first problem is logged.
pub(crate) fn parse_markup(text: &str) -> markup::Marked {
    let (marked, diag) = markup::parse_or_plain(text);
    if let Some(diag) = diag {
        tracing::warn!(%diag, text, "malformed markup shown unstyled");
    }
    marked
}
