//! Localization for the presentation layer and the tools: Fluent messages, locale fallback,
//! locale-aware number formatting, case mapping and the rich-text tag language.
//!
//! This crate sits outside the simulation layers on purpose. Fluent carries numbers as `f64`
//! and formatting needs the locale, neither of which may reach deterministic code, so
//! `cargo xtask check-layers` rejects any layer 0-3 crate that depends on it. The simulation
//! only ever produces a message key and its parameters ([`Arg`]); turning them into text
//! happens here, after the snapshot has left the simulation.
//!
//! * [`Localization`] holds the Fluent bundles, one per locale, and formats a key with
//!   parameters through the fallback chain requested locale, its parents, base locale. It
//!   never fails: a missing message shows its key and is listed by
//!   [`Localization::missing`].
//! * Numbers are written by `icu_decimal` for the locale; [`Arg::Fx`] reaches the digits
//!   without a float conversion. Plural forms work for [`Arg::Int`] and [`Arg::Fx`].
//! * Letter case ([`casing`], also on [`Localization`]) follows the locale: Turkish `i` and
//!   `İ`, `ı` and `I`.
//! * [`markup`] is the tag language translators use for bold, colour, icons and links; the
//!   grammar is defined and checked here so that the UI and `validate` agree.
//! * [`check`] compares a locale with the base locale and validates syntax and markup.
//! * No source ends the process. One whose placeables and calls nest deeper than
//!   [`MAX_PLACEABLE_DEPTH`] is reported and skipped whole (the Fluent parser is
//!   recursive); a message past Fluent's ceiling of 100 placeables shows as a missing
//!   one does, and is listed by [`Localization::format_errors`] with its position. An
//!   entry over [`MAX_ENTRY_BYTES`], a call over [`MAX_CALL_ARGUMENTS`] or a named
//!   argument that is not a string or a number is left out, which holds what one
//!   formatting can ask for to about 50 MB.
//! * A content text key is dotted and a Fluent id cannot be: [`message_id`] turns the
//!   dots into hyphens, and every lookup applies it.
//!
//! Dates are not formatted by ICU: the game calendar is its own, so a date is spelled out by
//! messages (see [`DateParts`]). Unicode isolation marks around parameters are off, which is
//! right until a right-to-left locale arrives.
//!
//! The crate reads no files. Callers pass `(locale, layer, path, text)` to
//! [`Localization::add_source`] in layer order.

mod arg;
mod budget;
pub mod casing;
mod check;
mod error;
mod guard;
mod locale;
mod localization;
pub mod markup;
mod numbers;
mod scan;
mod text_key;

pub use arg::{Arg, DateParts, MessageRef};
pub use check::{Report, check};
pub use error::{DiagKind, L10nDiag, L10nError};
pub use guard::{MAX_CALL_ARGUMENTS, MAX_ENTRY_BYTES, MAX_PLACEABLE_DEPTH};
pub use locale::Locale;
pub use localization::{Localization, MissingMode};
pub use text_key::message_id;
