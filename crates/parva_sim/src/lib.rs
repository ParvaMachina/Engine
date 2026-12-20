//! Simulation core: storage layer.
//!
//! Simulation state lives in column tables declared with `#[derive(Table)]`
//! (ADR-007). Columns are chunked copy-on-write arrays, so a snapshot is a
//! pointer copy and the state hash is incremental (ADR-008):
//!
//! - [`Column`]: chunked CoW column with per-chunk dirty flags and cached hashes;
//! - [`Arena`]: generational slot allocator (LIFO free list, index-ordered iteration);
//! - [`Table`] / [`Reflect`]: the contract the derive implements, plus metadata;
//! - [`TableVisitor`]: the one canonical traversal saves and hashes are built on;
//! - [`World`] / [`Snapshot`]: all tables, and their pointer-copy snapshots;
//! - [`hash`]: the chunk -> column -> table -> world Merkle hash.
//!
//! The tick scheduler, commands and calendar arrive in a later phase. The
//! crate root enforces the determinism rules of ADR-010: no floating-point
//! arithmetic here, and `clippy.toml` bans `f32`, `f64`, `HashMap`, `HashSet`,
//! `Instant` and `SystemTime`.

#![deny(clippy::float_arithmetic)]

// The derive expands to `::parva_sim::...` paths; this makes them resolve inside the crate too.
extern crate self as parva_sim;

pub mod arena;
pub mod column;
pub mod hash;
pub mod id;
pub mod reflect;
pub mod table;
pub mod visit;
pub mod world;

pub use arena::{Arena, MAX_SLOTS, Slot};
pub use column::{
    AnyColumn, Cell, Column, ColumnWriter, DEFAULT_CHUNK_SHIFT, MAX_CHUNK_SHIFT, MIN_CHUNK_SHIFT,
};
pub use hash::HashVisitor;
pub use id::RowId;
pub use parva_det::{ByteSink, CanonWriter, Fx};
pub use parva_table_derive::Table;
pub use reflect::{ColumnMeta, Reflect, TableKind, TableMeta};
pub use table::{AnyTable, RelationIndex, Table};
pub use visit::{CanonDump, TableVisitor, canonical_bytes};
pub use world::{Snapshot, World, WorldError};
