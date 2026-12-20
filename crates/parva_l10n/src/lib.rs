//! Localization for the presentation layer and the tools: Fluent messages, locale fallback,
//! locale-aware number formatting and case mapping.
//!
//! This crate sits outside the simulation layers on purpose. Fluent carries numbers as `f64`
//! and formatting needs the locale, neither of which may reach deterministic code, so
//! `cargo xtask check-layers` rejects any layer 0-3 crate that depends on it. The simulation
//! only ever produces a message key and its parameters; turning them into text happens here,
//! after the snapshot has left the simulation.
//!
//! The crate depends on `fluent-bundle` and `unic-langid` for messages and locale identifiers,
//! and on `icu_decimal`, `fixed_decimal` and `icu_casemap` for numbers and letter case.
