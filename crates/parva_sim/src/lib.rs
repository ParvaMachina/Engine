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
//! Storage extensions (all ordinary tables and columns, so they hash, save and
//! snapshot like the rest):
//!
//! - [`PairIndex`]: `kind = Pair` tables, relations keyed by two ids;
//! - [`Ring`], [`history_systems`]: `#[history]` columns, a column's recent past kept in the state;
//! - [`Query`], [`World::query`]: a reflection-based query over table names and [`CellValue`]s;
//! - [`diff()`]: the cells that differ between two worlds, found by descending the Merkle tree;
//! - [`World::dirty_chunks`], [`AnyColumn::chunk_hash`]: the chunk hashes and dirty flags behind them.
//!
//! - [`knowledge`]: what an actor knows, as opposed to what is (ADR-031): frames of
//!   the `#[observed]` columns in an ordinary table, [`Known`] values with their
//!   age, [`ActorView`] and [`PlayerView`], which have no way to a table.
//!
//! On top of storage sit the tick and the ways to drive it (ADR-009, ADR-011):
//!
//! - [`Sim`] / [`SimBuilder`]: the deterministic tick loop (commands, scheduled
//!   events, Observe -> Decide -> Apply systems, invariants, tick hash);
//! - [`SystemSpec`], [`Access`], [`Schedule`]: systems with declared read/write
//!   sets and daily/monthly/yearly frequencies, optionally staggered by entity;
//!   a decide system may run row by row ([`SystemSpec::decide_each`]), each row
//!   with its own output, [`WorkBudget`] and command limit, so that a failing
//!   row loses only its own, and [`Sim::counters`] says what every system
//!   decided;
//! - [`Command`], [`Denial`], [`CommandLog`]: the only way to change state from
//!   outside, validated twice and replayable; a decide system asks for commands
//!   too ([`EffectSink::command`]) and they take the same road, one boundary later;
//! - [`EventQueue`]: the scheduled-event queue, part of the world state; events
//!   are published ([`ApplyCtx::publish`]), a kind has any number of
//!   [`Subscriber`]s with optional [`FilterFn`]s, and a kind can declare which
//!   bytes of its payload are content or row references ([`payload`]);
//! - [`bus`]: the `event_history` and `pending_choice` tables and the
//!   [`ChooseOption`] command (a choice is a command);
//! - [`notify`]: [`Notification`]s, the simulation's output to the presentation,
//!   which are not state;
//! - [`Resource`]: shared, immutable game data (compiled content, a map) that
//!   systems declare and read, carried by the world and its snapshots but not
//!   part of the state;
//! - [`Calendar`], [`DayCalendar`], [`Clock`]: the game-provided time mapping;
//! - [`TickObserver`], [`ChunkHashes`]: read-only observation of the tick (phase
//!   and system boundaries for a host's timings, chunk changes between two
//!   moments);
//! - [`Sim::memory`], [`World::memory`]: bytes per table, index, queue and log.
//!
//! A framework of engine tables that games share, none of it present until a game
//! adds it ([`add_framework_tables`], [`register_processes`]):
//!
//! - [`process`]: durations and progression (`process` table, lazy progress, a
//!   scheduled completion that is planned again when the rate changes) and
//!   cooldowns (`cooldown` pair table);
//! - [`group`]: entity groups (`group` table, `group_member` pair table);
//! - [`ledger`]: balances, `#[balance]` columns that change only by a posting
//!   ([`ledger::post`]), with an external account, monthly lines and a
//!   conservation invariant (`ledger_external` and `ledger_line` tables);
//! - [`contribution`]: who put how much on a value of a row, with fading, an
//!   end and a cap (`contribution` table), what an explanation lists;
//! - [`template`]: where a row came from (`template_origin` pair table);
//! - [`preview`]: [`Sim::preview`], what a command would do, run on a copy of the
//!   world and reported as a diff;
//! - [`tag`]: [`TableTag`] and [`TaggedRow`], how these tables name a row of any
//!   table, and [`RowRefColumn`], which declares those references for a save.
//!
//! Development tools, in the observer layer around [`Sim`] and never in the world
//! (the world, its hash and its saves are the same with each on and off):
//!
//! - [`attribution`]: who wrote each cell last ([`Sim::last_writer`]);
//! - [`causality`]: a ring of what every command and event subscriber decided,
//!   with the whole denial of a refusal, and one of what every row of a row
//!   system decided ([`CausalityLog`]);
//! - [`shuffle`]: effects and exclusive systems in a random order that keeps the
//!   declared conflicts ([`Shuffle`]), to find a dependence the declarations miss;
//! - [`verify`]: every cache recomputed from scratch and compared ([`Verifiable`]);
//! - [`Sim::set_threads`]: the decide systems on several threads, with the same
//!   results and hashes as on one;
//! - [`Sim::rewind_to`]: back to an earlier state, which a host's timeline seeks with.
//!
//! The crate root enforces the determinism rules of ADR-010: no floating-point
//! arithmetic here, and `clippy.toml` bans `f32`, `f64`, `HashMap`, `HashSet`,
//! `Instant` and `SystemTime`.

#![deny(clippy::float_arithmetic)]

// The derive expands to `::parva_sim::...` paths; this makes them resolve inside the crate too.
extern crate self as parva_sim;

pub mod arena;
pub mod attribution;
pub mod bus;
pub mod calendar;
pub mod causality;
pub mod column;
pub mod command;
pub mod contribution;
pub mod diff;
pub mod effect;
pub mod events;
pub mod framework;
pub mod group;
pub mod hash;
pub mod history;
pub mod id;
pub mod invariant;
pub mod knowledge;
pub mod ledger;
pub mod log;
pub mod notify;
pub mod observe;
pub mod pair;
mod parallel;
pub mod payload;
pub mod preview;
pub mod process;
pub mod query;
pub mod reflect;
pub mod resource;
pub mod restore;
pub mod schedule;
pub mod shuffle;
pub mod system;
pub mod table;
pub mod tag;
pub mod template;
pub mod tick;
pub mod verify;
pub mod visit;
pub mod world;

pub use arena::{Arena, ArenaError, MAX_SLOTS, Slot};
pub use attribution::{MAX_ATTRIBUTED_CELLS, Writer};
pub use bus::{
    ChooseOption, Chosen, EVENT_NONE_OPTION, EventHistory, EventHistoryId, EventHistoryTable,
    MAX_CHOICE_OPTIONS, OPTION_COLUMNS, OpenChoice, OptionColumn, OptionEncoding, PendingChoice,
    PendingChoiceId, PendingChoiceTable, choose_in_history, chosen_layout, close_choice,
    decode_chosen, encode_chosen, event_history_id, open_choice, pending_choice_id, record_event,
    row_columns, timeout_layout,
};
pub use calendar::{
    Calendar, CalendarError, Clock, Date, Day, DayCalendar, Era, MAX_YEAR, TickInfo,
    UniformCalendar,
};
pub use causality::{
    AiDecision, AiOrder, AiOutcome, AiRecord, CausalityLog, ChosenOption, CommandDecision,
    DEFAULT_CAUSALITY_CAPACITY, Decision, DecisionNote, DecisionOutcome, DecisionRecord,
    EventDecision, EventFiring, MAX_CAUSALITY_CAPACITY, PostingRecord,
};
pub use column::{
    AnyColumn, Cell, Column, ColumnWriter, DEFAULT_CHUNK_SHIFT, MAX_CHUNK_SHIFT, MIN_CHUNK_SHIFT,
};
pub use command::{
    ByteReader, CONTENT_SWAP_KIND, Command, CommandRegistry, CommandRegistryError, CommandTicket,
    DecodeError, Denial, DenialValue, DynCommand, ENGINE_ISSUER, InternalEnvelope, Issuer,
    IssuerMapFn, SubmitError, content_swap_payload, parse_content_swap_payload,
};
pub use contribution::{
    CONTRIBUTION_INVARIANT, Contribution, ContributionId, ContributionItem, ContributionOutcome,
    ContributionSpec, ContributionTable, FADE_INTERVAL, Layer, LayerSums, Layered, NO_END,
    SUBJECT_LIMIT, check_contribution, contribution_invariant, name_collision, name_tag,
};
pub use diff::{CellChange, Change, WorldDiff, diff};
pub use effect::{ApplyCtx, Effect, EffectSink, Probe, RngCoord};
pub use events::{
    EventAccessError, EventError, EventFn, EventHandle, EventHandler, EventHandlers, EventKind,
    EventQueue, FilterFn, ScheduledEvent, Subscriber,
};
pub use framework::{add_framework_tables, register_processes};
pub use group::{
    Group, GroupId, GroupMember, GroupMemberId, GroupMemberTable, GroupTable, NO_DEF, group_id,
};
pub use hash::HashVisitor;
pub use history::{
    HistoryEvery, HistorySampler, HistoryTable, MAX_HISTORY_LEN, Ring, history_systems,
};
pub use id::RowId;
pub use invariant::{
    Invariant, InvariantFn, InvariantRegistry, InvariantViolation, LEDGER_CONSERVATION,
    LEDGER_LINES,
};
pub use knowledge::{
    ActorView, ColumnKey, FRAME_COUNT, FRAME_INTERVAL, FromCellValue, KnowledgeError,
    KnowledgePolicy, KnowledgeView, Known, Observed, ObservedColumn, Observer, PlayerView,
    RelationKey, Source, TruthView, ViewCell, ensure_frames, knowledge_system,
};
pub use ledger::{
    ApportionError, BalanceCell, BalanceMeta, BalanceTable, Batch, Ledger, LedgerError,
    LedgerExternal, LedgerExternalId, LedgerExternalTable, LedgerKey, LedgerLine, LedgerLineId,
    LedgerLineTable, Line, Party, Posting, Reason, Unit, UnitMember, apportion,
};
pub use log::{CommandLog, CommandOutcome, CommandRecord, CommandSource, TickHash, TickHashLog};
pub use notify::{AnyRowId, Notification, NotificationBatch};
pub use observe::{
    Boundary, ChunkHashes, ChunkIdentities, DirtyChunk, IndexMemory, LogMemory, QueueMemory,
    SimMemory, Stage, SystemCounters, SystemSpan, TableMemory, TickObserver, TickPhase,
    WorldMemory,
};
pub use pair::{PairError, PairIndex};
pub use parallel::{MAX_THREADS, ThreadsError, WORKER_THREAD_PREFIX};
pub use parva_det::{ByteSink, CanonWriter, Fx};
pub use parva_table_derive::Table;
pub use payload::{
    FieldKind, KeyHalf, LayoutError, NO_REFERENCE, PayloadError, PayloadLayout, PayloadSchema,
    RefMapper, RowColumn, RowTable,
};
pub use preview::{DEFAULT_PREVIEW_LIMIT, PreviewEnv, PreviewReport, preview_on};
pub use process::{
    Completed, Cooldown, CooldownId, CooldownTable, DonePayload, NO_DUE, Process, ProcessId,
    ProcessInfo, ProcessSpec, ProcessTable, check_cooldown, completed_layout, cooldown_sweep,
    done_layout, on_process_completed, on_process_done, process_access, process_id,
    prune_cooldowns,
};
pub use query::{
    CmpOp, DEFAULT_QUERY_LIMIT, Dir, Filter, MAX_QUERY_LIMIT, Query, QueryError, QueryResult,
    QueryRow,
};
pub use reflect::{
    CellValue, ColumnMeta, HistoryMeta, PairMeta, Reflect, TableKind, TableMeta, ValueKind,
};
pub use resource::{
    ContentSwap, Resource, ResourceError, ResourceSet, ResourceSetError, SwapError,
};
pub use restore::{ColumnParts, RestoreError, TableParts};
pub use schedule::{Frequency, Schedule, ScheduleError, Slice};
pub use shuffle::Shuffle;
pub use system::{
    Access, AccessConflict, AccessError, AccessMode, DecideCtx, DecideFn, DecideRowFn, ExclusiveFn,
    LiveRows, Phase, ROW_COMMAND_LIMIT, ROW_FAILED_NOTIFICATION, ROW_FAILED_NOTIFICATION_LIMIT,
    RegisteredSystem, RegistryError, RowFailure, SystemError, SystemKey, SystemRegistry,
    SystemSpec, TableAccessError, WorkBudget,
};
pub use table::{AnyTable, RelationIndex, Table};
pub use tag::{RawRef, RowRefColumn, TableTag, TagReader, TagSource, TaggedRow};
pub use template::{TemplateOrigin, TemplateOriginId, TemplateOriginTable};
pub use tick::{RewindError, Sim, SimBuilder, SimConfig, SimError, TickError, TickReport};
pub use verify::{CacheMismatch, Verifiable, VerifyFn};
pub use visit::{CanonDump, TableVisitor, canonical_bytes};
pub use world::{Snapshot, World, WorldError};
