//! Content pipeline: layered VFS, JSONC parsing, schema generation and validation, string ID to index resolution (layer 2).
//!
//! Games are data-driven (ADR-016, ADR-017): what exists in the world (events,
//! technologies, provinces' starting state, ...) is written as JSONC files in
//! layers, a base and any number of mods on top. This crate turns those files
//! into an immutable, validated [`ContentDb`] or into a list of precise
//! diagnostics. It never produces a half-valid database.
//!
//! ```text
//!  layer dirs --scan--> files --parse--> JSONC trees --merge--> definitions
//!      (vfs)            (jsonc)           (layer)                    |
//!                                                 validate (schema)  v
//!  ContentDb <--link-- numbered, resolved, compiled <---------- valid defs
//!   (db)    (resolve, compile: ids -> indices, parva_rules programs)
//! ```
//!
//! # Using it
//!
//! 1. Describe each kind of definition as a Rust type deriving
//!    `serde::Deserialize` and `schemars::JsonSchema`, and register it
//!    ([`KindRegistry::register`]). Mark references, expressions, effect lists
//!    and text keys with the field types of [`types`].
//! 2. Put the layers in a [`Vfs`] ([`DiskSource`] for directories).
//! 3. Build a [`ContentCompiler`] from the kinds and the rule
//!    [`Schema`](parva_rules::Schema), then call [`ContentCompiler::build`] (or
//!    [`build_cached`](ContentCompiler::build_cached)).
//!
//! The schema export ([`KindRegistry::export`]) gives editors completion and
//! checking of content files. Diagnostics carry stable codes
//! ([`diag::catalogue`]), `file:line:column` and a suggested fix.
//!
//! Layers may declare a **namespace** in `layer.jsonc` so mods cannot collide
//! ([`namespace`]), definitions may extend abstract **templates**
//! ([`template`]), and the places where layers override each other come as a
//! [`ConflictReport`]. [`KindRegistry::describe`] documents the fields of a
//! kind from its schema. A [`ContentBundle`] captures the sources of a build
//! to embed in a replay, and [`LiveContent`] rebuilds content for a swap
//! without ever replacing a good database with a broken one.
//!
//! Hot reload itself (file watching, the tick-boundary swap) and the
//! localisation tables are built on this crate but are not part of it;
//! localisation keys are collected ([`ContentDb::text_keys`]) and can be
//! checked against any table through a hook
//! ([`ContentCompiler::with_text_key_check`]).
//!
//! The crate root enforces the determinism rules of ADR-010.

#![deny(clippy::float_arithmetic)]

pub mod bundle;
pub mod cache;
pub mod compile;
pub mod db;
pub mod describe;
pub mod diag;
pub mod events;
pub mod fingerprint;
pub mod jsonc;
pub mod layer;
pub mod limits;
pub mod live;
pub mod namespace;
pub mod report;
pub mod resolve;
pub mod schema;
pub mod template;
pub mod types;
pub mod vfs;

mod fork;
mod validate;
mod walk;

pub use bundle::{BundleError, BundleFile, BundleLayer, ContentBundle};
pub use cache::{BuildStore, CacheError, DbCache, DiskStore, MemoryStore};
pub use compile::{Build, ContentCompiler, ContentError, TextKeyCheck};
pub use db::{Compiled, ContentDb, Definition, KindTable, TextKeyRef};
pub use describe::{FieldDoc, FieldRole, KindDoc};
pub use diag::{
    Code, Diagnostic, Diagnostics, Location, Related, Severity, SourceMap, Span, catalogue,
};
pub use events::{
    EVENT_KIND, EventContent, EventKinds, EventOptionContent, QuantifierDef, RECURRING_KIND,
    RecurringContent, ScopeScanDef, ScopeSwitchDef, TriggerDef,
};
pub use fingerprint::Fingerprint;
pub use layer::{Conflict, ConflictReason, OpKind};
pub use limits::Limits;
pub use live::{ContentDiff, KindDiff, LiveContent, PreparedSwap, StaleSwap, SwapOutcome};
pub use report::{ConflictReport, DefinitionConflicts, LayerPairConflicts};
pub use resolve::DefRef;
pub use schema::{KindRegistry, SchemaError};
pub use types::{
    AcyclicRef, AnyExpr, ConditionExpr, EffectDef, EffectList, KindName, NumberExpr, Ref, RefTo,
    TextKey,
};
pub use vfs::{DiskSource, FileSource, MemorySource, UI_DIR, VPath, Vfs, VfsError};
