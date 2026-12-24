//! The localization: a stack of Fluent bundles behind one lookup.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use fluent_bundle::resolver::ResolverError;
use fluent_bundle::types::{FluentNumber, FluentNumberOptions};
use fluent_bundle::{FluentArgs, FluentBundle, FluentError, FluentResource, FluentValue};
use parva_det::Fx;

use crate::arg::{Arg, MessageRef};
use crate::budget::{self, Estimator};
use crate::casing;
use crate::guard::{self, Fault, LITERAL_FUNCTION, MAX_PLACEABLE_DEPTH, PatternCost, PatternFacts};
use crate::locale::fallback_chain;
use crate::markup;
use crate::message_id;
use crate::numbers::{
    ActiveFormat, DigitOptions, NumberFormat, exact_number, fluent_number_formatter, fx_decimal,
    int_decimal, number_function,
};
use crate::scan::{self, LineIndex};
use crate::{DiagKind, L10nDiag, Locale};

/// Nested [`Arg::Key`] references deeper than this show their key instead of recursing.
const MAX_NESTING: u8 = 4;

/// What a message nobody has shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissingMode {
    /// The key itself: the game still reads sensibly.
    #[default]
    Release,
    /// The key between `⟦` and `⟧`, so a missing translation cannot be overlooked.
    Development,
}

/// What a locale defines for one message key.
#[derive(Clone, Debug)]
pub(crate) struct KeyInfo {
    pub(crate) has_value: bool,
    pub(crate) attributes: BTreeSet<String>,
    origin: Origin,
}

/// Where the message that is in use was defined.
#[derive(Clone, Debug)]
struct Origin {
    layer: Rc<str>,
    path: Rc<str>,
    line: u32,
    col: u32,
}

/// Fluent stopped a message at its ceiling of placeables.
fn over_the_ceiling(errors: &[FluentError]) -> bool {
    errors.iter().any(|error| {
        matches!(
            error,
            FluentError::ResolverError(ResolverError::TooManyPlaceables)
        )
    })
}

/// Takes a formatted text nobody reads.
struct Discard;

impl std::fmt::Write for Discard {
    fn write_str(&mut self, _: &str) -> std::fmt::Result {
        Ok(())
    }
}

struct LocaleData {
    bundle: FluentBundle<FluentResource>,
    number: Rc<NumberFormat>,
    keys: BTreeMap<String, KeyInfo>,
    /// What the text of each pattern says of its cost, by `id` or `id.attribute`.
    patterns: BTreeMap<String, PatternCost>,
    /// The bytes of the longest string literal in a placeable of any source.
    longest_literal: usize,
    /// The bytes of the longest pattern of any source.
    longest_pattern: usize,
    /// The bytes of the sources.
    source_bytes: u64,
}

impl LocaleData {
    fn new(locale: &Locale) -> Self {
        let mut bundle = FluentBundle::new(vec![locale.fluent_id().clone()]);
        // Isolation marks only matter next to right-to-left text; M2 has none.
        bundle.set_use_isolating(false);
        bundle.set_formatter(Some(fluent_number_formatter));
        // Registering functions into a fresh bundle cannot clash.
        let _ = bundle.add_function("NUMBER", number_function);
        let _ = bundle.add_function(LITERAL_FUNCTION, |positional, _| {
            positional.first().cloned().unwrap_or(FluentValue::Error)
        });
        Self {
            bundle,
            number: Rc::new(NumberFormat::new(locale)),
            keys: BTreeMap::new(),
            patterns: BTreeMap::new(),
            longest_literal: 0,
            longest_pattern: 0,
            source_bytes: 0,
        }
    }

    /// Keeps the facts of the entries a source added; `chars` is what is left of it.
    fn note_patterns(&mut self, found: Vec<PatternFacts>, chars: &[char]) {
        for PatternFacts {
            entry,
            name,
            mut cost,
        } in found
        {
            // An entry that was taken out is blank by now.
            if chars.get(entry).is_none_or(|c| c.is_whitespace()) {
                continue;
            }
            // Its value comes first: what an earlier definition had goes with it.
            if !name.contains('.') {
                self.patterns.remove(&name);
                let attributes = format!("{name}.")..format!("{name}/");
                let gone: Vec<String> = self
                    .patterns
                    .range(attributes)
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in gone {
                    self.patterns.remove(&name);
                }
            }
            self.longest_pattern = self.longest_pattern.max(cost.bytes);
            match self.patterns.get_mut(&name) {
                // An attribute written twice: Fluent takes the first, so both count.
                Some(kept) => kept.add(cost),
                None => {
                    cost.references.shrink_to_fit();
                    self.patterns.insert(name, cost);
                }
            }
        }
    }
}

/// Reads a source for Fluent: what `guard` found in the text it accepts, and that text
/// as a resource. `chars` is left blank where an entry was taken out, and `report` is
/// told why, at which character. `Err` is where the source nests too deeply.
fn read(
    chars: &mut [char],
    mut report: impl FnMut(usize, String),
) -> Result<(guard::Findings, FluentResource), usize> {
    let first = guard::inspect(chars)?;
    let skipped = |fault: Fault| format!("{fault}; the entry is skipped");
    // Of the faults, only a cut escape stops the parser itself.
    for &(index, fault) in &first.faults {
        if fault == Fault::CutEscape {
            report(index, skipped(fault));
        }
    }
    let cut = first
        .faults
        .iter()
        .any(|(_, fault)| *fault == Fault::CutEscape);
    first.blank_faulted(chars, |fault| fault == Fault::CutEscape);

    // What is broken is read off the text as written: the rewriting below would hide
    // an error in a brace, and move the others.
    let findings = match FluentResource::try_new(chars.iter().collect()) {
        // Nothing went and there is nothing to rewrite: what was read holds.
        Ok(resource) if !cut && first.nothing_to_change() => return Ok((first, resource)),
        Ok(_) if !cut => first,
        parsed => {
            drop(first);
            if let Err((resource, errors)) = parsed {
                let text = resource.source();
                let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
                let index = |byte: usize| starts.partition_point(|start| *start < byte);
                for error in errors {
                    report(index(error.pos.start), error.to_string());
                    if let Some(broken) = error.slice {
                        guard::blank(chars, index(broken.start)..index(broken.end));
                    }
                }
            }
            // The limits and the costs are read off what is left, so that a broken
            // line does not count for the entry before it.
            guard::inspect(chars)?
        }
    };
    for &(index, fault) in &findings.faults {
        report(index, skipped(fault));
    }
    findings.blank_faulted(chars, |_| true);
    // Only what Fluent accepted is left, so this parses.
    let resource = match FluentResource::try_new(findings.fluent_source(chars)) {
        Ok(resource) => resource,
        Err((resource, errors)) => {
            for error in errors {
                report(0, error.to_string());
            }
            resource
        }
    };
    Ok((findings, resource))
}

/// A pattern that may go past the ceiling.
struct Candidate<'a> {
    /// What formatting it may take, see [`budget::Estimate`].
    work: u64,
    locale: &'a Locale,
    data: &'a LocaleData,
    info: &'a KeyInfo,
    key: &'a str,
    attribute: Option<&'a str>,
    name: String,
}

impl Candidate<'_> {
    /// Formats it without parameters.
    fn is_over(&self) -> bool {
        let Some(message) = self.data.bundle.get_message(self.key) else {
            return false;
        };
        let pattern = match self.attribute {
            Some(attribute) => message.get_attribute(attribute).map(|found| found.value()),
            None => message.value(),
        };
        let Some(pattern) = pattern else {
            return false;
        };
        let _active = ActiveFormat::enter(Rc::clone(&self.data.number));
        let mut errors = Vec::new();
        // `Discard` never fails.
        let _ = self
            .data
            .bundle
            .write_pattern(&mut Discard, pattern, None, &mut errors);
        over_the_ceiling(&errors)
    }

    fn diag(&self, message: String) -> L10nDiag {
        L10nDiag {
            kind: DiagKind::Syntax,
            locale: self.locale.clone(),
            layer: self.info.origin.layer.to_string(),
            path: self.info.origin.path.to_string(),
            line: self.info.origin.line,
            col: self.info.origin.col,
            message,
        }
    }
}

/// Fluent messages for a requested locale, with fallback.
///
/// A message is looked up in the requested locales, each followed by its parents (`tr-TR`, then
/// `tr`), and finally in the base locale; the first bundle that has it formats it. Sources are
/// added per locale and per content layer, later ones overriding earlier ones. Nothing here
/// reads the disk: the caller hands in `(locale, layer, path, text)`.
///
/// A localization belongs to one thread (the ICU number formatters it holds are not `Send`);
/// the presentation layer is single-threaded.
///
/// Formatting never fails and never panics. A message nobody has shows its key (see
/// [`MissingMode`]) and is recorded once in [`Localization::missing`].
pub struct Localization {
    base: Locale,
    requested: Vec<Locale>,
    chain: Vec<Locale>,
    locales: BTreeMap<Locale, LocaleData>,
    active_number: Rc<NumberFormat>,
    diagnostics: Vec<L10nDiag>,
    mode: MissingMode,
    version: u64,
    missing: RefCell<BTreeSet<(Locale, String)>>,
    format_errors: RefCell<BTreeSet<(Locale, String, String)>>,
}

impl Localization {
    /// A localization with no sources. `base` is the locale every message exists in;
    /// `requested` is what the player asked for, most preferred first.
    pub fn new(base: Locale, requested: &[Locale]) -> Self {
        let chain = fallback_chain(&base, requested);
        let active = requested.first().unwrap_or(&base);
        let active_number = Rc::new(NumberFormat::new(active));
        Self {
            base,
            requested: requested.to_vec(),
            chain,
            locales: BTreeMap::new(),
            active_number,
            diagnostics: Vec::new(),
            mode: MissingMode::default(),
            version: 0,
            missing: RefCell::new(BTreeSet::new()),
            format_errors: RefCell::new(BTreeSet::new()),
        }
    }

    /// The base locale.
    pub fn base(&self) -> &Locale {
        &self.base
    }

    /// The locales the player asked for.
    pub fn requested(&self) -> &[Locale] {
        &self.requested
    }

    /// The lookup order: requested locales and their parents, then the base locale.
    pub fn chain(&self) -> &[Locale] {
        &self.chain
    }

    /// The locale text is cased and numbers are formatted for: the first requested locale, or
    /// the base locale when none was requested.
    pub fn active(&self) -> &Locale {
        self.requested.first().unwrap_or(&self.base)
    }

    /// Changes the requested locales. Bumps [`Localization::version`].
    pub fn set_requested(&mut self, requested: &[Locale]) {
        self.requested = requested.to_vec();
        self.chain = fallback_chain(&self.base, requested);
        self.active_number = Rc::new(NumberFormat::new(self.active()));
        self.version += 1;
    }

    /// Chooses what an unknown message shows.
    pub fn set_missing_mode(&mut self, mode: MissingMode) {
        self.mode = mode;
    }

    /// A counter that changes whenever what a key formats to can change: a source was added or
    /// removed, or the requested locales changed. Cache formatted text against it.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Adds a Fluent source for `locale`. Sources are added in layer order; a message that a
    /// later source defines again replaces the earlier one entirely.
    ///
    /// A syntax error skips the broken entry and keeps the rest of the source; markup errors
    /// leave the message in place (the renderer shows it unstyled). Both come back as
    /// diagnostics and are also kept for [`Localization::diagnostics`].
    ///
    /// A source that nests placeables and calls deeper than [`MAX_PLACEABLE_DEPTH`] adds
    /// no message at all: it is a syntax diagnostic where the ceiling is crossed. An entry
    /// longer than [`MAX_ENTRY_BYTES`](crate::MAX_ENTRY_BYTES), with a call of more than
    /// [`MAX_CALL_ARGUMENTS`](crate::MAX_CALL_ARGUMENTS), with a reference or a call as the
    /// value of a named argument, with a number of more than 18
    /// decimals, or with a `\u` escape cut short by a character of more than one byte, is
    /// left out as a broken one is.
    pub fn add_source(
        &mut self,
        locale: &Locale,
        layer: &str,
        path: &str,
        text: &str,
    ) -> Vec<L10nDiag> {
        let text_len = text.len() as u64;
        let chars: Vec<char> = text.chars().collect();
        let lines = LineIndex::new(&chars);
        let make = |kind: DiagKind, (line, col): (u32, u32), message: String| L10nDiag {
            kind,
            locale: locale.clone(),
            layer: layer.to_owned(),
            path: path.to_owned(),
            line,
            col,
            message,
        };
        let mut diags = Vec::new();
        let too_deep_message = || {
            format!("placeables and calls are nested more than {MAX_PLACEABLE_DEPTH} levels deep")
        };

        // Before Fluent reads the text: neither a stack overflow nor a panic can be
        // left to happen (see `guard`).
        let mut chars = chars;
        let (findings, resource) = match read(&mut chars, |index, message| {
            diags.push(make(DiagKind::Syntax, lines.position(index), message));
        }) {
            Ok(read) => read,
            Err(index) => {
                diags.push(make(
                    DiagKind::Syntax,
                    lines.position(index),
                    format!("{}; the whole file is skipped", too_deep_message()),
                ));
                self.diagnostics.extend(diags.iter().cloned());
                self.version += 1;
                return diags;
            }
        };

        let data = self
            .locales
            .entry(locale.clone())
            .or_insert_with(|| LocaleData::new(locale));
        data.bundle.add_resource_overriding(resource);
        data.source_bytes += text_len;
        data.longest_literal = data.longest_literal.max(findings.longest_literal);
        data.note_patterns(findings.patterns, &chars);

        let scanned = scan::scan(&chars);
        let layer: Rc<str> = Rc::from(layer);
        let path: Rc<str> = Rc::from(path);
        for entry in &scanned {
            if entry.id.starts_with('-') {
                continue;
            }
            if let Some(message) = data.bundle.get_message(&entry.id) {
                let (line, col) = lines.position(entry.start);
                data.keys.insert(
                    entry.id.clone(),
                    KeyInfo {
                        origin: Origin {
                            layer: Rc::clone(&layer),
                            path: Rc::clone(&path),
                            line,
                            col,
                        },
                        has_value: message.value().is_some(),
                        attributes: message
                            .attributes()
                            .map(|attribute| attribute.id().to_owned())
                            .collect(),
                    },
                );
            }
        }
        for entry in &scanned {
            // Only in an entry Fluent refused: the scanner does not stop where it does.
            if let Some(index) = entry.too_deep {
                diags.push(make(
                    DiagKind::Syntax,
                    lines.position(index),
                    too_deep_message(),
                ));
            }
            for pattern in &entry.patterns {
                for diag in markup::validate(&pattern.text) {
                    let place = lines.position_of_byte(diag.offset, &pattern.origins);
                    let mut name = entry.id.clone();
                    if let Some(attribute) = &pattern.attribute {
                        name.push('.');
                        name.push_str(attribute);
                    }
                    if let Some(variant) = &pattern.variant {
                        name.push_str(&format!(" [{variant}]"));
                    }
                    diags.push(make(
                        DiagKind::Markup,
                        place,
                        format!("in `{name}`: {}", diag.message),
                    ));
                }
            }
        }

        self.diagnostics.extend(diags.iter().cloned());
        self.version += 1;
        diags
    }

    /// The messages that go past Fluent's ceiling of 100 placeables when formatted
    /// without parameters, references and all. One that only goes past it for some
    /// parameters shows in [`Localization::format_errors`] when it does.
    ///
    /// The work is in proportion to the sources: only a message whose text allows it to
    /// go past the ceiling is formatted, the cheapest first, and when the allowance for
    /// sources of this size is spent one diagnostic says which were not checked.
    pub fn over_limit(&self) -> Vec<L10nDiag> {
        self.check_ceiling().0
    }

    /// [`Localization::over_limit`], and how many patterns were formatted for it.
    fn check_ceiling(&self) -> (Vec<L10nDiag>, usize) {
        let mut candidates = Vec::new();
        for (locale, data) in &self.locales {
            let mut estimator =
                Estimator::new(&data.patterns, data.longest_literal, data.longest_pattern);
            for (key, info) in &data.keys {
                let Some(message) = data.bundle.get_message(key) else {
                    continue;
                };
                let value = message.value().map(|_| None);
                let attributes = message.attributes().map(|found| Some(found.id()));
                for attribute in value.into_iter().chain(attributes) {
                    let name = match attribute {
                        Some(attribute) => format!("{key}.{attribute}"),
                        None => key.clone(),
                    };
                    let estimate = estimator.of(&name);
                    if estimate.placeables > budget::CEILING {
                        candidates.push(Candidate {
                            work: estimate.work,
                            locale,
                            data,
                            info,
                            key,
                            attribute,
                            name,
                        });
                    }
                }
            }
        }

        let bytes = self.locales.values().map(|data| data.source_bytes).sum();
        let mut left = budget::allowance(bytes);
        let mut cheapest: Vec<usize> = (0..candidates.len()).collect();
        cheapest.sort_by_key(|at| candidates[*at].work);
        let mut over = BTreeSet::new();
        let mut checked = 0;
        for &at in &cheapest {
            let candidate = &candidates[at];
            let Some(rest) = left.checked_sub(candidate.work) else {
                break;
            };
            left = rest;
            checked += 1;
            if candidate.is_over() {
                over.insert(at);
            }
        }
        let mut diags: Vec<L10nDiag> = over
            .iter()
            .map(|&at| {
                let candidate = &candidates[at];
                candidate.diag(format!(
                    "`{}` has more than 100 placeables with what it refers to when formatted \
                     without parameters; it is then not shown",
                    candidate.name
                ))
            })
            .collect();
        if let Some(&first) = cheapest[checked..].iter().min() {
            let candidate = &candidates[first];
            diags.push(candidate.diag(format!(
                "the ceiling of 100 placeables was not checked for {} patterns, `{}` among \
                 them: they ask for more work than sources of this size are given (a \
                 message that leads back to itself counts as the most costly)",
                cheapest.len() - checked,
                candidate.name
            )));
        }
        (diags, checked)
    }

    /// Drops every source and diagnostic, keeping the locale settings. Add the sources again
    /// to reload them (hot reload goes this way, in the same layer order as at start).
    pub fn clear_sources(&mut self) {
        self.locales.clear();
        self.diagnostics.clear();
        self.version += 1;
    }

    /// Every diagnostic [`Localization::add_source`] produced since the last
    /// [`Localization::clear_sources`].
    pub fn diagnostics(&self) -> &[L10nDiag] {
        &self.diagnostics
    }

    /// Formats the message `key`. Never fails: a missing message shows its key.
    pub fn format(&self, key: &str, args: &[(&str, Arg)]) -> String {
        self.format_inner(key, None, args, false)
    }

    /// Formats the attribute `attribute` of the message `key`.
    pub fn format_attr(&self, key: &str, attribute: &str, args: &[(&str, Arg)]) -> String {
        self.format_inner(key, Some(attribute), args, false)
    }

    /// Like [`Localization::format`] for a message that carries markup: text parameters, names
    /// and dates are escaped (see [`markup::escape`]), so only the translator's own tags are
    /// live. Parse the result with [`markup::parse_or_plain`].
    pub fn format_markup(&self, key: &str, args: &[(&str, Arg)]) -> String {
        self.format_inner(key, None, args, true)
    }

    /// Like [`Localization::format_markup`] for an attribute.
    pub fn format_markup_attr(&self, key: &str, attribute: &str, args: &[(&str, Arg)]) -> String {
        self.format_inner(key, Some(attribute), args, true)
    }

    /// Whether some locale in the chain defines a value for `key`, a message id or a
    /// content text key (see [`message_id`](crate::message_id)).
    pub fn has_message(&self, key: &str) -> bool {
        let id = message_id(key);
        self.chain.iter().any(|locale| {
            self.locales
                .get(locale)
                .and_then(|data| data.keys.get(id.as_ref()))
                .is_some_and(|info| info.has_value)
        })
    }

    /// The `(locale, key)` pairs a lookup failed for, each once, in sorted order. An attribute
    /// is listed as `key.attribute`.
    pub fn missing(&self) -> Vec<(Locale, String)> {
        self.missing.borrow().iter().cloned().collect()
    }

    /// The `(locale, key, error)` triples where a message was found but could not be formatted
    /// cleanly, each once, in sorted order: a variable the message uses that the caller did not
    /// pass, a reference to a message or term that does not exist, a bad function call. The
    /// player sees the message with the broken part left as written (`{$value}`). An attribute
    /// is listed as `key.attribute`.
    pub fn format_errors(&self) -> Vec<(Locale, String, String)> {
        self.format_errors.borrow().iter().cloned().collect()
    }

    /// Forgets the recorded formatting errors.
    pub fn clear_format_errors(&self) {
        self.format_errors.borrow_mut().clear();
    }

    /// Forgets the recorded missing messages.
    pub fn clear_missing(&self) {
        self.missing.borrow_mut().clear();
    }

    /// Uppercases by the rules of the active locale.
    pub fn upper(&self, text: &str) -> String {
        casing::upper(self.active(), text)
    }

    /// Lowercases by the rules of the active locale.
    pub fn lower(&self, text: &str) -> String {
        casing::lower(self.active(), text)
    }

    /// Capitalizes the first letter by the rules of the active locale.
    pub fn capitalize_first(&self, text: &str) -> String {
        casing::capitalize_first(self.active(), text)
    }

    /// An integer in the active locale's digits and grouping.
    pub fn format_int(&self, value: i64) -> String {
        self.active_number
            .format(int_decimal(value), &DigitOptions::plain())
    }

    /// A fixed-point number in the active locale's digits and grouping, rounded half away from
    /// zero to at most `max_fraction` fraction digits and padded to at least `min_fraction`.
    /// The conversion is exact; no float is involved.
    pub fn format_fx(&self, value: Fx, min_fraction: u8, max_fraction: u8) -> String {
        self.active_number.format(
            fx_decimal(value),
            &DigitOptions::with_fraction_digits(
                usize::from(min_fraction),
                usize::from(max_fraction),
            ),
        )
    }

    /// The message keys `locale` itself defines (not its parents'), sorted.
    pub fn message_keys(&self, locale: &Locale) -> Vec<String> {
        self.locales.get(locale).map_or_else(Vec::new, |data| {
            data.keys
                .iter()
                .filter(|(_, info)| info.has_value || !info.attributes.is_empty())
                .map(|(key, _)| key.clone())
                .collect()
        })
    }

    /// What the base locale itself defines: `key` for a value and `key.attribute` for an
    /// attribute.
    pub(crate) fn base_names(&self) -> BTreeSet<String> {
        self.names_of(std::iter::once(&self.base))
    }

    /// Everything the requested locale and its parents define, without the base locale unless
    /// it is the requested one.
    pub(crate) fn requested_names(&self) -> BTreeSet<String> {
        let up_to_base = self.chain.iter().take_while(|locale| **locale != self.base);
        let base_itself = (self.active() == &self.base).then_some(&self.base);
        self.names_of(up_to_base.chain(base_itself))
    }

    fn names_of<'a>(&self, locales: impl Iterator<Item = &'a Locale>) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for locale in locales {
            let Some(data) = self.locales.get(locale) else {
                continue;
            };
            for (key, info) in &data.keys {
                if info.has_value {
                    names.insert(key.clone());
                }
                for attribute in &info.attributes {
                    names.insert(format!("{key}.{attribute}"));
                }
            }
        }
        names
    }

    fn format_inner(
        &self,
        key: &str,
        attribute: Option<&str>,
        args: &[(&str, Arg)],
        escape: bool,
    ) -> String {
        self.lookup(key, attribute, args, escape, 0, true)
            .unwrap_or_else(|| self.missing_text(key, attribute))
    }

    /// Formats from the first locale of the chain that has the message; `None` when none does.
    fn lookup(
        &self,
        key: &str,
        attribute: Option<&str>,
        args: &[(&str, Arg)],
        escape: bool,
        depth: u8,
        record: bool,
    ) -> Option<String> {
        if depth >= MAX_NESTING {
            return None;
        }
        let mut seen_bundle = false;
        for locale in &self.chain {
            let Some(data) = self.locales.get(locale) else {
                // A requested locale nothing was loaded for lacks every message.
                if record && self.requested.contains(locale) {
                    self.note_missing(locale, key, attribute);
                }
                continue;
            };
            seen_bundle = true;
            let message = data.bundle.get_message(&message_id(key));
            let pattern = message.as_ref().and_then(|message| match attribute {
                None => message.value(),
                Some(name) => message.get_attribute(name).map(|found| found.value()),
            });
            let Some(pattern) = pattern else {
                if record {
                    self.note_missing(locale, key, attribute);
                }
                continue;
            };
            let fluent_args = self.fluent_args(data, args, escape, depth);
            let mut errors = Vec::new();
            let _active = ActiveFormat::enter(Rc::clone(&data.number));
            let text = data
                .bundle
                .format_pattern(pattern, Some(&fluent_args), &mut errors)
                .into_owned();
            if over_the_ceiling(&errors) {
                // What Fluent wrote is cut off somewhere: the message counts as one this
                // locale does not have.
                if record {
                    let id = message_id(key);
                    let at = data.keys.get(id.as_ref()).map_or_else(String::new, |info| {
                        let origin = &info.origin;
                        format!(
                            " ({}:{}:{}, layer {})",
                            origin.path, origin.line, origin.col, origin.layer
                        )
                    });
                    let error = format!("{}{at}", ResolverError::TooManyPlaceables);
                    self.note_format_error(locale, key, attribute, error);
                }
                continue;
            }
            if record {
                for error in &errors {
                    self.note_format_error(locale, key, attribute, error.to_string());
                }
            }
            return Some(text);
        }
        if record && !seen_bundle {
            self.note_missing(&self.base, key, attribute);
        }
        None
    }

    fn note_format_error(
        &self,
        locale: &Locale,
        key: &str,
        attribute: Option<&str>,
        message: String,
    ) {
        let name = attribute.map_or_else(|| key.to_owned(), |a| format!("{key}.{a}"));
        self.format_errors
            .borrow_mut()
            .insert((locale.clone(), name, message));
    }

    fn note_missing(&self, locale: &Locale, key: &str, attribute: Option<&str>) {
        let name = attribute.map_or_else(|| key.to_owned(), |a| format!("{key}.{a}"));
        self.missing.borrow_mut().insert((locale.clone(), name));
    }

    fn missing_text(&self, key: &str, attribute: Option<&str>) -> String {
        let name = attribute.map_or_else(|| key.to_owned(), |a| format!("{key}.{a}"));
        match self.mode {
            MissingMode::Release => name,
            MissingMode::Development => format!("⟦{name}⟧"),
        }
    }

    /// The text of a nested message reference; what a missing message shows when nothing
    /// resolves it.
    fn resolve_ref(&self, reference: &MessageRef, depth: u8) -> String {
        let args: Vec<(&str, Arg)> = reference
            .args
            .iter()
            .map(|(name, value)| (name.as_str(), value.clone()))
            .collect();
        self.lookup(&reference.key, None, &args, false, depth + 1, true)
            .unwrap_or_else(|| self.missing_text(&reference.key, None))
    }

    fn fluent_args(
        &self,
        data: &LocaleData,
        args: &[(&str, Arg)],
        escape: bool,
        depth: u8,
    ) -> FluentArgs<'static> {
        let shield = |text: String| -> String { if escape { markup::escape(&text) } else { text } };
        let mut out = FluentArgs::new();
        for (name, arg) in args {
            let name = (*name).to_owned();
            match arg {
                Arg::Int(value) => out.set(name, number_value(data, &int_decimal(*value))),
                Arg::Fx(value) => out.set(name, number_value(data, &fx_decimal(*value))),
                Arg::Text(text) => {
                    out.set(name, FluentValue::String(Cow::Owned(shield(text.clone()))))
                }
                Arg::Key(reference) => {
                    let text = shield(self.resolve_ref(reference, depth));
                    out.set(name, FluentValue::String(Cow::Owned(text)));
                }
                Arg::Date(date) => {
                    let month_name = self
                        .lookup(
                            &format!("calendar-month-{}", date.month),
                            None,
                            &[],
                            false,
                            depth + 1,
                            false,
                        )
                        .unwrap_or_else(|| date.month.to_string());
                    let year = date.era_year.to_string();
                    let whole = self
                        .lookup(
                            "date-long",
                            None,
                            &[
                                ("day", Arg::Int(i64::from(date.day))),
                                ("month", Arg::Text(month_name.clone())),
                                ("year", Arg::Text(year.clone())),
                            ],
                            false,
                            depth + 1,
                            false,
                        )
                        .unwrap_or_else(|| format!("{} {month_name} {year}", date.day));
                    out.set(
                        format!("{name}-day"),
                        number_value(data, &int_decimal(i64::from(date.day))),
                    );
                    out.set(
                        format!("{name}-month-number"),
                        number_value(data, &int_decimal(i64::from(date.month))),
                    );
                    out.set(
                        format!("{name}-month"),
                        FluentValue::String(Cow::Owned(shield(month_name))),
                    );
                    out.set(
                        format!("{name}-year"),
                        FluentValue::String(Cow::Owned(year)),
                    );
                    out.set(name, FluentValue::String(Cow::Owned(shield(whole))));
                }
            }
        }
        out
    }
}

/// A number for Fluent: a real number when that is exact, so plural rules apply to it,
/// otherwise its already formatted text.
fn number_value(data: &LocaleData, decimal: &fixed_decimal::Decimal) -> FluentValue<'static> {
    match exact_number(decimal) {
        Some(value) => {
            FluentValue::Number(FluentNumber::new(value, FluentNumberOptions::default()))
        }
        None => FluentValue::String(Cow::Owned(
            data.number.format(decimal.clone(), &DigitOptions::plain()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A chain of `links` messages, each passing a long one to a call many times, and
    /// `heads` messages that lead to it.
    fn chain(links: usize, heads: usize) -> Localization {
        // One message over the ceiling that costs next to nothing, after all the others.
        let small = format!("y = y\nz = {}\n", "{ y }".repeat(101));
        let mut text = format!("t = {}\n", "x".repeat(16 * 1024 - 4));
        for at in 0..links {
            let next = if at + 1 == links {
                "t".to_owned()
            } else {
                format!("m{}", at + 1)
            };
            let _ = writeln!(text, "m{at} = {{ NUMBER({}{next}) }}", "t,".repeat(31));
        }
        for at in 0..heads {
            let _ = writeln!(text, "h{at} = {{ m0 }}");
        }
        let en = Locale::parse("en").unwrap();
        let mut l10n = Localization::new(en.clone(), &[]);
        assert_eq!(l10n.add_source(&en, "mod", "x.ftl", &text), []);
        if links > 98 {
            assert_eq!(l10n.add_source(&en, "mod", "z.ftl", &small), []);
        }
        l10n
    }

    #[test]
    fn what_cannot_reach_the_ceiling_is_not_formatted() {
        // 99 placeables from the head on: over two thousand heads took half a minute.
        let (diags, checked) = chain(98, 2000).check_ceiling();
        assert_eq!((diags, checked), (vec![], 0));
    }

    #[test]
    fn the_check_of_the_ceiling_has_an_allowance() {
        // 101 placeables from a head on: each costs some 50 MB to format.
        let (diags, checked) = chain(100, 100).check_ceiling();
        assert!((4..16).contains(&checked), "{checked}");
        assert_eq!(diags.len(), checked + 1, "{diags:?}");
        // The cheap one is found whatever the costly ones take.
        assert!(
            diags.iter().any(|diag| diag.message.starts_with("`z` has")),
            "{diags:?}"
        );
        let last = &diags[checked].message;
        assert!(last.contains("was not checked"), "{last}");
        let unchecked = format!("{} patterns", 101 - checked);
        assert!(last.contains(&unchecked), "{last}");
    }

    #[test]
    fn a_reference_that_leads_back_costs_what_the_sources_can_hold() {
        // A mistake many messages refer to, in short texts: all of them are checked.
        let mut text = "c = { c }\n".to_owned();
        for at in 0..100 {
            let _ = writeln!(text, "h{at} = {{ c }}");
        }
        let en = Locale::parse("en").unwrap();
        let mut l10n = Localization::new(en.clone(), &[]);
        assert_eq!(l10n.add_source(&en, "mod", "x.ftl", &text), []);
        assert_eq!(l10n.check_ceiling(), (vec![], 101));
    }
}
