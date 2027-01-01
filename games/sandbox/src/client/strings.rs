//! Text for people: the client's localisation (ADR-015) and the few values it formats itself.
//!
//! The simulation only knows tags, keys and fixed-point numbers. Everything a player reads comes
//! from Fluent files (`<layer>/l10n/<locale>/**/*.ftl`), with English as the base locale: the
//! client's own texts from the built-in UI layer, the texts of the content from the content
//! layers. Which message names a definition is what its data declares (`name`, `title`,
//! `description`, `label`), so a namespaced mod names its own messages.

use std::path::PathBuf;

use parva_app::{FtlLayer, FtlLayers};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_l10n::{Arg, DateParts, Locale, Localization, MessageRef, MissingMode};
use parva_rules::ModifierSource;

use super::numbers::{province_title, sentence};
use crate::sim::calendar::date_of;
use crate::sim::content::{
    KIND_COUNTRY, KIND_EVENT, KIND_GOOD, KIND_MODIFIER, KIND_PRICE_MODIFIER, KIND_STRATUM,
    SOURCE_CONTENT_MODIFIER, SOURCE_PRICE_MODIFIER,
};
use crate::sim::setup::unpack_tag;

/// The locales the sandbox ships, the base one first.
pub const LOCALES: [&str; 2] = ["en", "tr"];

/// The directory of the built-in UI layer: `ui/` and the client's `l10n/` live below it.
pub fn builtin_layer() -> PathBuf {
    crate::data_dir().join("content")
}

/// The index of `locale` in [`LOCALES`], if the sandbox ships it.
pub fn locale_index(locale: &str) -> Option<usize> {
    LOCALES.iter().position(|shipped| *shipped == locale)
}

/// The localisation of the client for the locale at `index` in [`LOCALES`], still empty.
///
/// # Errors
///
/// Fails when a shipped locale tag does not parse (a bug in [`LOCALES`]).
pub fn localization(index: usize) -> Result<Localization, String> {
    let base = Locale::parse(LOCALES[0]).map_err(|error| error.to_string())?;
    let requested = Locale::parse(LOCALES[index % LOCALES.len()]).map_err(|e| e.to_string())?;
    let mut l10n = Localization::new(base, &[requested]);
    if cfg!(debug_assertions) {
        l10n.set_missing_mode(MissingMode::Development);
    }
    Ok(l10n)
}

/// Asks for the locale at `index` in [`LOCALES`].
pub fn request_locale(l10n: &mut Localization, index: usize) {
    if let Ok(locale) = Locale::parse(LOCALES[index % LOCALES.len()]) {
        l10n.set_requested(&[locale]);
    }
}

/// The translation layers of the built-in UI layer and of every directory of `layers` (content
/// and UI layers) that has an `l10n` directory, later ones winning.
///
/// # Errors
///
/// Fails when a directory cannot be opened.
pub fn translation_layers(layers: &[PathBuf]) -> Result<FtlLayers, String> {
    let mut translations = Vec::new();
    let builtin = builtin_layer();
    let dirs = std::iter::once(&builtin).chain(layers.iter());
    for (index, dir) in dirs.enumerate() {
        if !dir.join("l10n").is_dir() {
            continue;
        }
        let layer = FtlLayer::from_dir(format!("l10n-{index}"), dir)
            .map_err(|error| error.to_string())
            .and_then(|layer| layer.at("l10n").map_err(|error| error.to_string()))
            .map_err(|error| format!("translations of {}: {error}", dir.display()))?;
        translations.push(layer);
    }
    Ok(FtlLayers::new(translations))
}

/// The message of `key` without parameters.
pub fn text(l10n: &Localization, key: &str) -> String {
    l10n.format(key, &[])
}

/// The string at `field` of the data of the definition `id` of `kind`: a text key it declares.
fn declared<'a>(db: &'a ContentDb, kind: &str, id: &str, field: &str) -> Option<&'a str> {
    db.kind(kind)?.by_id(id)?.data().get(field)?.as_str()
}

/// The message key the definition of the country tagged `tag` declares as its name; the
/// conventional `country.<tag>.name` when the content has no such country.
pub fn country_key(db: &ContentDb, tag: u32) -> String {
    let tag = unpack_tag(tag);
    declared(db, KIND_COUNTRY, &tag, "name")
        .map_or_else(|| format!("country.{tag}.name"), str::to_owned)
}

/// The name of the country tagged `tag`; the tag in capitals when there is no message for it.
pub fn country_name(l10n: &Localization, db: &ContentDb, tag: u32) -> String {
    let key = country_key(db, tag);
    if l10n.has_message(&key) {
        text(l10n, &key)
    } else {
        unpack_tag(tag).to_ascii_uppercase()
    }
}

/// The name of the province with the map key `key`.
pub fn province_name(l10n: &Localization, key: &str) -> String {
    let message = format!("province-{key}");
    if l10n.has_message(&message) {
        text(l10n, &message)
    } else {
        province_title(key)
    }
}

/// The name of the definition at `index` of `kind`: the message it declares as `name`, else its
/// id as a sentence; `None` when there is no such definition.
fn indexed_name(l10n: &Localization, db: &ContentDb, kind: &str, index: u32) -> Option<String> {
    let definition = db.kind(kind)?.iter().nth(usize::try_from(index).ok()?)?;
    Some(
        definition
            .data()
            .get("name")
            .and_then(|key| key.as_str())
            .filter(|key| l10n.has_message(key))
            .map_or_else(|| sentence(definition.id()), |key| text(l10n, key)),
    )
}

/// The name of whatever contributed to a modifier breakdown: a modifier of a country or of a
/// price.
pub fn modifier_name(l10n: &Localization, db: &ContentDb, source: ModifierSource) -> String {
    let kind = match source.kind {
        SOURCE_CONTENT_MODIFIER => Some(KIND_MODIFIER),
        SOURCE_PRICE_MODIFIER => Some(KIND_PRICE_MODIFIER),
        _ => None,
    };
    kind.and_then(|kind| indexed_name(l10n, db, kind, source.id))
        .unwrap_or_else(|| format!("{}:{}", source.kind, source.id))
}

/// The name of the good at `index` of the content.
pub fn good_name(l10n: &Localization, db: &ContentDb, index: u32) -> String {
    indexed_name(l10n, db, KIND_GOOD, index).unwrap_or_else(|| UNKNOWN_MARK.to_owned())
}

/// The name of the stratum at `index` of the content.
pub fn stratum_name(l10n: &Localization, db: &ContentDb, index: u32) -> String {
    indexed_name(l10n, db, KIND_STRATUM, index).unwrap_or_else(|| UNKNOWN_MARK.to_owned())
}

/// The name of the map region with the key `key`.
pub fn region_name(l10n: &Localization, key: &str) -> String {
    let message = format!("region-{key}");
    if l10n.has_message(&message) {
        text(l10n, &message)
    } else {
        sentence(key)
    }
}

/// A text of an event definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventText<'a> {
    /// The key at `title`.
    Title,
    /// The key at `description`; `event.<id>.body` for a definition that declares none.
    Body,
    /// The key at `label` of the option with this id.
    Option(&'a str),
}

/// The message key the event definition `id` declares for `part`.
fn event_key(db: &ContentDb, id: &str, part: EventText<'_>) -> Option<String> {
    let key = match part {
        EventText::Title => declared(db, KIND_EVENT, id, "title"),
        EventText::Body => declared(db, KIND_EVENT, id, "description"),
        EventText::Option(option) => db
            .kind(KIND_EVENT)?
            .by_id(id)?
            .data()
            .get("options")?
            .as_array()?
            .iter()
            .find(|candidate| candidate.get("id").and_then(|id| id.as_str()) == Some(option))?
            .get("label")?
            .as_str(),
    };
    key.map(str::to_owned)
        .or_else(|| (part == EventText::Body).then(|| format!("event.{id}.body")))
}

/// The title of the event `id` as a message argument, so that it reads in the language shown
/// when it is rendered.
pub fn event_title_arg(l10n: &Localization, db: &ContentDb, id: &str) -> Arg {
    event_key(db, id, EventText::Title)
        .filter(|key| l10n.has_message(key))
        .map_or_else(
            || Arg::Text(sentence(id)),
            |key| Arg::Key(MessageRef::new(key)),
        )
}

/// The text `part` of the event `id`; its id (or the option's) as a sentence when the definition
/// declares no key or there is no message for it. A missing body is empty.
pub fn event_text(
    l10n: &Localization,
    db: &ContentDb,
    id: &str,
    part: EventText<'_>,
    args: &[(&str, Arg)],
) -> String {
    match event_key(db, id, part).filter(|key| l10n.has_message(key)) {
        Some(key) => l10n.format(&key, args),
        None => match part {
            EventText::Title => sentence(id),
            EventText::Body => String::new(),
            EventText::Option(option) => sentence(option),
        },
    }
}

/// The date of `tick` as the message parameter the calendar messages format.
pub fn date_parts(tick: u64) -> DateParts {
    let date = date_of(tick);
    DateParts {
        era_year: i64::from(date.year),
        month: u32::from(date.month),
        day: u32::from(date.day),
    }
}

/// The date of `tick` in the player's language.
pub fn date_text(l10n: &Localization, tick: u64) -> String {
    l10n.format("date-value", &[("when", Arg::Date(date_parts(tick)))])
}

/// `value` with at most `decimals` digits after the point, in the locale's digits.
pub fn number(l10n: &Localization, value: Fx, decimals: u8) -> String {
    let step = 10i64.pow(u32::from(4 - decimals.min(4)));
    let truncated = Fx::from_raw(value.raw() / step * step);
    l10n.format_fx(truncated, 0, decimals)
}

/// The word joiner: no line break at this point.
const WORD_JOINER: char = '\u{2060}';

/// A share as a percentage with one decimal: `0.2` as `20%` (`%20` in Turkish). The sign of a
/// negative share goes before the whole text (`-%15`), joined to it so that no line breaks
/// between them.
pub fn percent(l10n: &Localization, share: Fx) -> String {
    let hundred = share.saturating_mul_int(100);
    let truncated = Fx::from_raw(hundred.raw() / 1000 * 1000);
    let magnitude = Fx::from_raw(truncated.raw().saturating_abs());
    let text = l10n.format("value-percent", &[("value", Arg::Fx(magnitude))]);
    if truncated < Fx::ZERO {
        format!("-{WORD_JOINER}{text}")
    } else {
        text
    }
}

/// A signed percentage: `+10%`, `-15%`.
pub fn signed_percent(l10n: &Localization, share: Fx) -> String {
    let text = percent(l10n, share);
    if share >= Fx::ZERO {
        format!("+{WORD_JOINER}{text}")
    } else {
        text
    }
}

/// What stands for a value nothing is known of.
pub const UNKNOWN_MARK: &str = "?";

/// The argument of a message that puts a unit or a hint around its value, when nothing is known
/// of the value: it picks the message's variant `[unknown]`.
pub const UNKNOWN_VARIANT: &str = "unknown";

/// `written`, a value already in words, with the age of the news it comes from. News of age `0`
/// is current and says nothing about its age.
pub fn aged(l10n: &Localization, written: String, age: u64) -> String {
    if age == 0 {
        return written;
    }
    let days = i64::try_from(age).unwrap_or(i64::MAX);
    l10n.format(
        "value-aged",
        &[("value", Arg::Text(written)), ("days", Arg::Int(days))],
    )
}

/// `value` in the locale's digits, as a message writes a number it is given.
pub fn plain_number(l10n: &Localization, value: Fx) -> String {
    l10n.format("value-number", &[("value", Arg::Fx(value))])
}
