//! The localization: a stack of Fluent bundles behind one lookup.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use fluent_bundle::types::{FluentNumber, FluentNumberOptions};
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use parva_det::Fx;

use crate::arg::{Arg, MessageRef};
use crate::casing;
use crate::locale::fallback_chain;
use crate::markup;
use crate::message_id;
use crate::numbers::{
    ActiveFormat, DigitOptions, NumberFormat, exact_number, fluent_number_formatter, fx_decimal,
    int_decimal,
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
#[derive(Clone, Debug, Default)]
pub(crate) struct KeyInfo {
    pub(crate) has_value: bool,
    pub(crate) attributes: BTreeSet<String>,
}

struct LocaleData {
    bundle: FluentBundle<FluentResource>,
    number: Rc<NumberFormat>,
    keys: BTreeMap<String, KeyInfo>,
}

impl LocaleData {
    fn new(locale: &Locale) -> Self {
        let mut bundle = FluentBundle::new(vec![locale.fluent_id().clone()]);
        // Isolation marks only matter next to right-to-left text; M2 has none.
        bundle.set_use_isolating(false);
        bundle.set_formatter(Some(fluent_number_formatter));
        // Registering the builtins into a fresh bundle cannot clash.
        let _ = bundle.add_builtins();
        Self {
            bundle,
            number: Rc::new(NumberFormat::new(locale)),
            keys: BTreeMap::new(),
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
    pub fn add_source(
        &mut self,
        locale: &Locale,
        layer: &str,
        path: &str,
        text: &str,
    ) -> Vec<L10nDiag> {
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

        let resource = match FluentResource::try_new(text.to_owned()) {
            Ok(resource) => resource,
            Err((resource, errors)) => {
                for error in errors {
                    let index = text
                        .get(..error.pos.start)
                        .map_or(0, |head| head.chars().count());
                    diags.push(make(
                        DiagKind::Syntax,
                        lines.position(index),
                        error.to_string(),
                    ));
                }
                resource
            }
        };

        let data = self
            .locales
            .entry(locale.clone())
            .or_insert_with(|| LocaleData::new(locale));
        data.bundle.add_resource_overriding(resource);

        let scanned = scan::scan(&chars);
        for entry in &scanned {
            if entry.id.starts_with('-') {
                continue;
            }
            if let Some(message) = data.bundle.get_message(&entry.id) {
                data.keys.insert(
                    entry.id.clone(),
                    KeyInfo {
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
