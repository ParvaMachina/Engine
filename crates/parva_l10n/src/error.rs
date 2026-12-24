//! Errors and diagnostics.

use std::fmt;

use crate::Locale;

/// What can go wrong when setting the localization up. Formatting itself never fails: a missing
/// message shows its key and a bad message shows what could be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum L10nError {
    /// A language tag that is not a well-formed BCP 47 identifier.
    #[error("invalid locale tag `{0}`")]
    InvalidLocale(String),
}

/// Which check produced a [`L10nDiag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagKind {
    /// The FTL source does not parse, or goes past a limit: the broken entry or message is
    /// not used, and the rest is.
    Syntax,
    /// A message uses the rich-text tags wrongly (see the `markup` module).
    Markup,
}

/// A problem found in a translation source, with its position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L10nDiag {
    /// What kind of problem.
    pub kind: DiagKind,
    /// The locale the source was added for.
    pub locale: Locale,
    /// The content layer the source belongs to (`base`, a mod name, ...).
    pub layer: String,
    /// The path the caller gave the source.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in characters.
    pub col: u32,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for L10nDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.path, self.line, self.col, self.message
        )
    }
}
