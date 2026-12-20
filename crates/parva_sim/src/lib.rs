//! Simulation core: storage, tick and commands.
//!
//! Simulation state lives in column tables declared with `#[derive(Table)]`
//! (ADR-007). Columns are chunked copy-on-write arrays, so a snapshot is a
//! pointer copy and the state hash is incremental (ADR-008):
//!
//! - [`Column`]: chunked CoW column with per-chunk dirty flags and cached hashes;
//! - [`Arena`]: generational slot allocator (LIFO free list, index-ordered iteration);
//! - [`Table`] / [`Reflect`]: the contract the derive implements, plus metadata;
//! - [`TableVisitor`]: the one canonical traversal saves and hashes are built on;
//! - [`TableParts`] / [`Table::restore`]: the way back, rebuilding a table from saved state;
//! - [`World`] / [`Snapshot`]: all tables, and their pointer-copy snapshots;
//! - [`hash`]: the chunk -> column -> table -> world Merkle hash.
//!
//! On top of storage sit the tick and the ways to drive it (ADR-009, ADR-011):
//!
//! - [`Sim`] / [`SimBuilder`]: the deterministic tick loop (commands, scheduled
//!   events, Observe -> Decide -> Apply systems, invariants, tick hash);
//! - [`SystemSpec`], [`Access`], [`Schedule`]: systems with declared read/write
//!   sets and daily/monthly/yearly frequencies, optionally staggered by entity;
//! - [`Command`], [`Denial`], [`CommandLog`]: the only way to change state from
//!   outside, validated twice and replayable; a decide system asks for commands
//!   too ([`EffectSink::command`]) and they take the same road, one boundary later;
//! - [`EventQueue`]: the scheduled-event queue, part of the world state;
//! - [`Resource`]: shared, immutable game data (compiled content, a map) that
//!   systems declare and read, carried by the world and its snapshots but not
//!   part of the state;
//! - [`Calendar`], [`DayCalendar`], [`Clock`]: the game-provided time mapping;
//! - [`TickObserver`], [`ChunkHashes`]: read-only observation of the tick (system
//!   boundaries for a host's timings, chunk changes between two moments).
//!
//! The crate root enforces the determinism rules of ADR-010: no floating-point
//! arithmetic here, and `clippy.toml` bans `f32`, `f64`, `HashMap`, `HashSet`,
//! `Instant` and `SystemTime`.

#![deny(clippy::float_arithmetic)]

// The derive expands to `::parva_sim::...` paths; this makes them resolve inside the crate too.
extern crate self as parva_sim;

pub mod arena;
pub mod calendar;
pub mod column;
pub mod command;
pub mod effect;
pub mod events;
pub mod hash;
pub mod id;
pub mod invariant;
pub mod log;
pub mod observe;
pub mod reflect;
pub mod resource;
pub mod restore;
pub mod schedule;
pub mod system;
pub mod table;
pub mod tick;
pub mod visit;
pub mod world;

pub use arena::{Arena, ArenaError, MAX_SLOTS, Slot};
pub use calendar::{
    Calendar, CalendarError, Clock, Date, Day, DayCalendar, Era, MAX_YEAR, TickInfo,
    UniformCalendar,
};
pub use column::{
    AnyColumn, Cell, Column, ColumnWriter, DEFAULT_CHUNK_SHIFT, MAX_CHUNK_SHIFT, MIN_CHUNK_SHIFT,
};
pub use command::{
    ByteReader, Command, CommandRegistry, CommandRegistryError, CommandTicket, DecodeError, Denial,
    DenialValue, DynCommand, Issuer, SubmitError,
};
pub use effect::{ApplyCtx, Effect, EffectSink};
pub use events::{
    EventAccessError, EventError, EventFn, EventHandle, EventHandler, EventHandlers, EventKind,
    EventQueue, ScheduledEvent,
};
pub use hash::HashVisitor;
pub use id::RowId;
pub use invariant::{Invariant, InvariantFn, InvariantRegistry, InvariantViolation};
pub use log::{CommandLog, CommandOutcome, CommandRecord, CommandSource, TickHash, TickHashLog};
pub use observe::{Boundary, ChunkHashes, Stage, TickObserver};
pub use parva_det::{ByteSink, CanonWriter, Fx};
pub use parva_table_derive::Table;
pub use reflect::{ColumnMeta, Reflect, TableKind, TableMeta};
pub use resource::{Resource, ResourceError, ResourceSet, ResourceSetError};
pub use restore::{ColumnParts, RestoreError, TableParts};
pub use schedule::{Frequency, Schedule, ScheduleError, Slice};
pub use system::{
    Access, AccessConflict, AccessError, AccessMode, DecideCtx, DecideFn, ExclusiveFn, Phase,
    RegisteredSystem, RegistryError, SystemError, SystemRegistry, SystemSpec, TableAccessError,
};
pub use table::{AnyTable, RelationIndex, Table};
pub use tick::{Sim, SimBuilder, SimConfig, SimError, TickError, TickReport};
pub use visit::{CanonDump, TableVisitor, canonical_bytes};
pub use world::{Snapshot, World, WorldError};
