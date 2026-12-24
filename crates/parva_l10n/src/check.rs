//! The static check of translations against the base locale.

use std::collections::BTreeSet;

use crate::{L10nDiag, Localization, message_id};

/// What [`check`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Messages (`key`) and attributes (`key.attribute`) the base locale defines and the other
    /// locale does not. The other locale falls back to the base text for these.
    pub missing_in_other: Vec<String>,
    /// Messages and attributes the other locale defines and the base locale does not. They are
    /// unreachable when the base locale is the fallback.
    pub extra_in_other: Vec<String>,
    /// Keys the content uses that the base locale lacks. An error: nothing can show them.
    pub used_missing_in_base: Vec<String>,
    /// Keys the content uses that the other locale lacks. A warning: the base text shows.
    pub used_missing_in_other: Vec<String>,
    /// FTL syntax errors and markup errors of both localizations.
    pub diagnostics: Vec<L10nDiag>,
}

impl Report {
    /// Whether anything makes the content unfit to ship: a syntax or markup error, or a used
    /// key the base locale does not define.
    pub fn has_errors(&self) -> bool {
        !self.diagnostics.is_empty() || !self.used_missing_in_base.is_empty()
    }

    /// Whether there are only gaps: untranslated or unreachable messages.
    pub fn has_warnings(&self) -> bool {
        !self.missing_in_other.is_empty()
            || !self.extra_in_other.is_empty()
            || !self.used_missing_in_other.is_empty()
    }
}

/// Compares the messages `other` defines (its first requested locale and that locale's parents,
/// not the base locale it falls back to) with the messages `base` defines in its base locale
/// (`base`'s requested locales are not read), and checks `used_keys` (the keys the content
/// refers to, e.g. `ContentDb::text_keys`) against both; a key is looked up as its
/// [`message_id`].
///
/// Syntax and markup diagnostics of both localizations are collected into the report.
pub fn check(base: &Localization, other: &Localization, used_keys: &[&str]) -> Report {
    let base_names: BTreeSet<String> = base.base_names();
    let other_names: BTreeSet<String> = other.requested_names();
    let mut report = Report {
        missing_in_other: base_names.difference(&other_names).cloned().collect(),
        extra_in_other: other_names.difference(&base_names).cloned().collect(),
        ..Report::default()
    };
    let used: BTreeSet<&str> = used_keys.iter().copied().collect();
    for key in used {
        // The report names the key as the content writes it.
        let id = message_id(key);
        if !base_names.contains(id.as_ref()) {
            report.used_missing_in_base.push(key.to_owned());
        }
        if !other_names.contains(id.as_ref()) {
            report.used_missing_in_other.push(key.to_owned());
        }
    }
    report
        .diagnostics
        .extend(base.diagnostics().iter().cloned());
    report
        .diagnostics
        .extend(other.diagnostics().iter().cloned());
    report
}
