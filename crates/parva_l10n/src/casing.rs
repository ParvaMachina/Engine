//! Locale-aware letter case, through `icu_casemap`.

use icu_casemap::options::{TitlecaseOptions, TrailingCase};
use icu_casemap::{CaseMapper, TitlecaseMapper};

use crate::Locale;

/// Uppercases `text` by the rules of `locale` (`i` becomes `İ` in Turkish).
pub fn upper(locale: &Locale, text: &str) -> String {
    CaseMapper::new()
        .uppercase_to_string(text, locale.icu_id())
        .into_owned()
}

/// Lowercases `text` by the rules of `locale` (`I` becomes `ı` in Turkish).
pub fn lower(locale: &Locale, text: &str) -> String {
    CaseMapper::new()
        .lowercase_to_string(text, locale.icu_id())
        .into_owned()
}

/// Capitalizes the first letter by the rules of `locale` and leaves the rest alone: the case of
/// a sentence start. Leading punctuation is skipped (`«roma»` becomes `«Roma»`).
pub fn capitalize_first(locale: &Locale, text: &str) -> String {
    let mut options = TitlecaseOptions::default();
    options.trailing_case = Some(TrailingCase::Unchanged);
    TitlecaseMapper::new()
        .titlecase_segment_to_string(text, locale.icu_id(), options)
        .into_owned()
}
