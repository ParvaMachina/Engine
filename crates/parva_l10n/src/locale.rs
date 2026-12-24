//! Locale identifiers and the fallback chain.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use unic_langid::LanguageIdentifier;

use crate::L10nError;

/// A locale such as `en`, `tr` or `tr-TR`.
///
/// Wraps a validated, canonical BCP 47 language tag. Equality, ordering and hashing go by the
/// canonical tag, so a [`Locale`] can key a sorted map.
#[derive(Clone, Debug)]
pub struct Locale {
    tag: String,
    fluent: LanguageIdentifier,
    icu: icu_locale_core::LanguageIdentifier,
}

impl Locale {
    /// Parses a language tag. Underscores are accepted in place of hyphens (`tr_TR`).
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidLocale`] when the tag is not a well-formed language identifier.
    pub fn parse(tag: &str) -> Result<Self, L10nError> {
        let invalid = || L10nError::InvalidLocale(tag.to_owned());
        let fluent: LanguageIdentifier = tag.parse().map_err(|_| invalid())?;
        let canonical = fluent.to_string();
        let icu =
            icu_locale_core::LanguageIdentifier::try_from_str(&canonical).map_err(|_| invalid())?;
        Ok(Self {
            tag: canonical,
            fluent,
            icu,
        })
    }

    /// The canonical tag.
    pub fn as_str(&self) -> &str {
        &self.tag
    }

    /// The next less specific locale: `tr-TR` becomes `tr`, `zh-Hans-CN` becomes `zh-Hans`.
    /// A bare language has no parent.
    pub fn parent(&self) -> Option<Locale> {
        let (parent, _) = self.tag.rsplit_once('-')?;
        Locale::parse(parent).ok()
    }

    pub(crate) fn fluent_id(&self) -> &LanguageIdentifier {
        &self.fluent
    }

    pub(crate) fn icu_id(&self) -> &icu_locale_core::LanguageIdentifier {
        &self.icu
    }
}

impl PartialEq for Locale {
    fn eq(&self, other: &Self) -> bool {
        self.tag == other.tag
    }
}

impl Eq for Locale {}

impl PartialOrd for Locale {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Locale {
    fn cmp(&self, other: &Self) -> Ordering {
        self.tag.cmp(&other.tag)
    }
}

impl Hash for Locale {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.tag.hash(state);
    }
}

impl fmt::Display for Locale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.tag)
    }
}

impl std::str::FromStr for Locale {
    type Err = L10nError;

    fn from_str(tag: &str) -> Result<Self, Self::Err> {
        Locale::parse(tag)
    }
}

/// The lookup order for a request: each requested locale followed by its parents, then the base
/// locale, without repeats.
pub(crate) fn fallback_chain(base: &Locale, requested: &[Locale]) -> Vec<Locale> {
    let mut chain: Vec<Locale> = Vec::new();
    let mut push = |locale: Locale| {
        if !chain.contains(&locale) {
            chain.push(locale);
        }
    };
    for locale in requested {
        let mut next = Some(locale.clone());
        while let Some(current) = next {
            next = current.parent();
            push(current);
        }
    }
    let mut next = Some(base.clone());
    while let Some(current) = next {
        next = current.parent();
        push(current);
    }
    chain
}
