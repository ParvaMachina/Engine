//! What checking the translations against Fluent's ceiling costs.
//!
//! [`Localization::over_limit`](crate::Localization::over_limit) formats a pattern to
//! learn whether it goes past the ceiling, and one formatting may copy tens of
//! megabytes. A small source can hold thousands of messages that each lead to the same
//! long chain, so the patterns are first read as text: an [`Estimate`] says how many
//! placeables one may reach and how many bytes formatting it may copy, both upper
//! bounds. Only those that may reach more than the ceiling are formatted, and they
//! share an allowance that grows with the sources.

use std::collections::BTreeMap;

use crate::guard::{MAX_CALL_ARGUMENTS, PatternCost};

/// Fluent's ceiling on the placeables of one formatting.
pub(crate) const CEILING: usize = 100;

/// The bytes one formatting cannot copy more than: the ceiling holds it to some
/// 100 × 32 × 16 KiB (see [`guard`](crate::guard)).
const MAX_FORMAT_WORK: u64 = 64 << 20;

/// What following a reference costs besides the text it leads to, in bytes of copying.
const REFERENCE_WORK: u64 = 256;

/// The work every check is allowed, four of the most costly formattings.
const CHECK_WORK: u64 = 4 * MAX_FORMAT_WORK;

/// The work allowed on top for every byte of the sources.
const CHECK_WORK_PER_BYTE: u64 = 64;

/// The work one check of sources of `bytes` is allowed, counted as bytes copied.
pub(crate) fn allowance(bytes: u64) -> u64 {
    CHECK_WORK.saturating_add(CHECK_WORK_PER_BYTE.saturating_mul(bytes))
}

/// What formatting one pattern may take at most, with everything it refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Estimate {
    /// Placeables, counted no further than one past [`CEILING`].
    pub(crate) placeables: usize,
    /// Bytes copied, counted no further than what Fluent can do.
    pub(crate) work: u64,
}

impl Estimate {
    /// For a pattern that leads back to itself, or one that nothing is known of.
    const UNBOUNDED: Self = Self {
        placeables: CEILING + 1,
        work: MAX_FORMAT_WORK,
    };

    fn add(&mut self, other: Self) {
        self.placeables = (self.placeables + other.placeables).min(CEILING + 1);
        self.work = (self.work.saturating_add(other.work)).min(MAX_FORMAT_WORK);
    }
}

/// Estimates the patterns of one locale, each once.
pub(crate) struct Estimator<'a> {
    patterns: &'a BTreeMap<String, PatternCost>,
    longest_literal: u64,
    /// What no formatting of these patterns can cost more than.
    most: u64,
    /// `None` while the pattern is being added up.
    known: BTreeMap<&'a str, Option<Estimate>>,
}

impl<'a> Estimator<'a> {
    /// `longest_literal` is what a variable may stand for, the argument of a term call;
    /// `longest_pattern` the bytes of the longest pattern.
    pub(crate) fn new(
        patterns: &'a BTreeMap<String, PatternCost>,
        longest_literal: usize,
        longest_pattern: usize,
    ) -> Self {
        // Every placeable up to the ceiling holding all the arguments it may, each the
        // longest text there is: what a pattern that leads back to itself is taken for.
        let text = longest_literal.max(longest_pattern) as u64 + REFERENCE_WORK;
        let most = (CEILING as u64 + 1)
            .saturating_mul(MAX_CALL_ARGUMENTS as u64 + 1)
            .saturating_mul(text)
            .min(MAX_FORMAT_WORK);
        Self {
            patterns,
            longest_literal: longest_literal as u64,
            most,
            known: BTreeMap::new(),
        }
    }

    fn own(&self, facts: &PatternCost) -> Estimate {
        let copied = (facts.variables as u64).saturating_mul(self.longest_literal);
        Estimate {
            placeables: facts.placeables.min(CEILING + 1),
            work: (facts.bytes as u64)
                .saturating_add(copied)
                .min(MAX_FORMAT_WORK),
        }
    }

    /// The estimate of the pattern `name` (`id`, `-id`, or either with `.attribute`).
    pub(crate) fn of(&mut self, name: &str) -> Estimate {
        let found = self.add_up(name);
        Estimate {
            work: found.work.min(self.most),
            ..found
        }
    }

    /// Walks the references on a stack of its own: a chain may be as long as a source.
    fn add_up(&mut self, name: &str) -> Estimate {
        let Some((name, facts)) = self.patterns.get_key_value(name) else {
            return Estimate::UNBOUNDED;
        };
        if let Some(Some(done)) = self.known.get(name.as_str()) {
            return *done;
        }
        self.known.insert(name, None);
        // The pattern, its next reference and what is added up so far.
        let mut path = vec![(name.as_str(), facts, 0, self.own(facts))];
        loop {
            let Some((_, facts, next, total)) = path.last_mut() else {
                return Estimate::UNBOUNDED;
            };
            if let Some(reference) = facts.references.get(*next) {
                *next += 1;
                total.add(Estimate {
                    placeables: 0,
                    work: REFERENCE_WORK,
                });
                // One that no source has is an error to Fluent, and costs no more.
                if let Some((name, facts)) = self.patterns.get_key_value(reference) {
                    match self.known.get(name.as_str()) {
                        Some(Some(done)) => total.add(*done),
                        Some(None) => total.add(Estimate::UNBOUNDED),
                        None => {
                            self.known.insert(name, None);
                            path.push((name, facts, 0, self.own(facts)));
                        }
                    }
                }
            } else if let Some((name, _, _, total)) = path.pop() {
                self.known.insert(name, Some(total));
                match path.last_mut() {
                    Some((_, _, _, parent)) => parent.add(total),
                    None => return total,
                }
            }
        }
    }
}
