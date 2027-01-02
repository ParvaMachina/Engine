//! Observing the tick without touching it.
//!
//! A [`TickObserver`] is told where each phase of a tick and each system's work
//! begin and end. It gets the identity and the boundary, nothing else: no clock (the
//! simulation never reads one, ADR-010), no access to the world, and no way to
//! change what the tick does. A host that wants per-system timings reads its
//! own clock inside the callbacks; the simulation's state, tick results and
//! hashes are the same with an observer installed and without one.
//!
//! No observer is installed by default and the check for one is a single
//! `Option` test per boundary, so an unobserved simulation pays nothing else.
//!
//! With the decide phase on several threads ([`Sim::set_threads`](crate::Sim::set_threads))
//! an observer is told of the same stages in the same order as on one thread.
//! The difference is when: in a tick that goes to the workers, the calls for the
//! decide systems come on the simulation's thread after all of them have run. An
//! observer that times them hands out a [`SystemSpan`]
//! ([`TickObserver::decide_span`]).
//!
//! The other half of the module is [`ChunkHashes`]: the hash of every chunk of
//! every canonical column at one moment. Comparing two of them says how many
//! chunks changed between two points in time, which is what a host reports as
//! the per-tick dirty chunk count.
//!
//! [`SystemCounters`] count what each system decided and what became of it, for
//! a report on how an AI behaves; they are observation, not state.
//!
//! [`WorldMemory`] and [`SimMemory`] say how many bytes each table, index,
//! queue and log holds. They count what the data takes (cells, keys, records,
//! payloads) from how many there are, not the room set aside for them, the
//! allocator's overhead or the slack of the trees, so they sit below the
//! process's memory use and a world gives the same numbers however it was
//! built; they are reports, not state.
//!
//! [`ChunkIdentities`] answers a different question: which allocations hold the
//! chunks of a world, and how many bytes each is. Two worlds that share a chunk
//! share its allocation, so the set of allocations a collection of worlds
//! (keyframes of a timeline) keeps alive, and what they cost together, can be
//! counted without comparing a single cell.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::column::AnyColumn;
use crate::id::NONE_INDEX;
use crate::reflect::{CellValue, ColumnMeta};
use crate::table::AnyTable;
use crate::visit::TableVisitor;
use crate::world::World;

/// What one system did since its simulation was built or last rewound
/// ([`Sim::counters`](crate::Sim::counters)). Counted in every mode, with or
/// without an observer; never state: in neither the hash nor a save, and nothing
/// in a tick reads it. The same run counts the same on any number of threads.
/// All are `0` for an exclusive system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemCounters {
    /// Decisions taken: the rows run by a
    /// [row system](crate::SystemSpec::decide_each), failed ones included; the
    /// runs of any other decide system.
    pub decisions: u64,
    /// Commands asked for and queued for a tick boundary, the ones over the
    /// system's ceiling (which are refused there) included. What a row asked for
    /// past [`ROW_COMMAND_LIMIT`](crate::ROW_COMMAND_LIMIT) is not: it was never
    /// queued.
    pub commands: u64,
    /// Commands of the system refused at a tick boundary, one tick after they
    /// were asked for. A command that was waiting in a loaded or rewound state
    /// counts here when it is refused, though not in `commands`.
    pub rejected: u64,
    /// Rows cut short by their work budget or the command limit.
    pub truncated: u64,
    /// Rows that returned an error or panicked, whose output was dropped.
    pub row_errors: u64,
}

/// Where in a system's work a notification is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    /// The work is about to start.
    Begin,
    /// The work just finished (also reported when it failed).
    End,
}

/// Which part of a system's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// A decide system reading the snapshot and emitting effects.
    Decide,
    /// The effects a decide system emitted being applied.
    Effects,
    /// An exclusive system running.
    Exclusive,
}

/// A part of a tick. One tick runs each of them once, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TickPhase {
    /// The commands due at the boundary, external and internal.
    Commands,
    /// The events due, their subscribers included.
    Events,
    /// The snapshot taken and every due decide system reading it.
    Decide,
    /// The effects of the decide systems sorted and applied.
    Apply,
    /// The exclusive systems.
    Exclusive,
    /// The commands the decide systems asked for queued for the next boundary.
    Queue,
    /// The tick counter advanced and the invariants checked.
    Invariants,
    /// The world hash.
    Hash,
}

impl TickPhase {
    /// Every phase, in the order a tick runs them.
    pub const ALL: [TickPhase; 8] = [
        TickPhase::Commands,
        TickPhase::Events,
        TickPhase::Decide,
        TickPhase::Apply,
        TickPhase::Exclusive,
        TickPhase::Queue,
        TickPhase::Invariants,
        TickPhase::Hash,
    ];

    /// Lowercase name, for reports.
    pub const fn name(self) -> &'static str {
        match self {
            TickPhase::Commands => "commands",
            TickPhase::Events => "events",
            TickPhase::Decide => "decide",
            TickPhase::Apply => "apply",
            TickPhase::Exclusive => "exclusive",
            TickPhase::Queue => "queue",
            TickPhase::Invariants => "invariants",
            TickPhase::Hash => "hash",
        }
    }
}

/// Watches one decide system on the worker thread that runs it
/// ([`TickObserver::decide_span`]).
pub trait SystemSpan: Send {
    /// The system is about to run (`Begin`) or has just returned (`End`). Called
    /// on the worker.
    fn boundary(&mut self, boundary: Boundary);

    /// Hands over what was seen. Called on the simulation's thread once every
    /// decide system of the tick has run, system by system in registration
    /// order. A span is dropped without this call when a system of the tick
    /// failed: the phase then runs again on the simulation's thread and is told
    /// to [`TickObserver::system`] as usual.
    fn join(self: Box<Self>);
}

/// Told where each system's work begins and ends. See the [module docs](self).
///
/// Every method has an empty default; implement what you need. Callbacks run on
/// the simulation's thread, inside the tick, so keep them short.
pub trait TickObserver: Send {
    /// A tick is about to run (`Begin`) or has completed (`End`, only after a
    /// tick that succeeded).
    fn tick(&mut self, tick: u64, boundary: Boundary) {
        let _ = (tick, boundary);
    }

    /// One phase of the running tick. A phase that fails reports no `End`.
    fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
        let _ = (phase, boundary);
    }

    /// One stage of the system `system` (its registration id) named `name`.
    fn system(&mut self, system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        let _ = (system, name, stage, boundary);
    }

    /// Asked, only when decide systems are about to run on worker threads, for
    /// something that watches the [`Stage::Decide`] of `system` from its worker.
    /// The stage is then the span's to report, and [`system`](Self::system) is
    /// not called for it. With `None` (the default) `system` is told of both
    /// boundaries after the systems have run, with no time between them.
    fn decide_span(&mut self, system: u32, name: &'static str) -> Option<Box<dyn SystemSpan>> {
        let _ = (system, name);
        None
    }

    /// A decide system failed or panicked on a worker thread and then did not on
    /// the simulation's thread, where the phase, or only the rows of that row
    /// system, ran again: it breaks the contract of
    /// [`DecideFn`](crate::DecideFn), for one by depending on the thread it runs
    /// on. The tick is right, but that work was computed twice. Told after the
    /// phase, once for each such system; never on one thread. It is no part of
    /// the state.
    fn decide_repeated(&mut self, system: u32, name: &'static str) {
        let _ = (system, name);
    }
}

/// The observer slot of a simulation, with the one-branch fast path.
#[derive(Default)]
pub(crate) struct Observers {
    observer: Option<Box<dyn TickObserver>>,
}

impl Observers {
    pub(crate) fn replace(
        &mut self,
        observer: Option<Box<dyn TickObserver>>,
    ) -> Option<Box<dyn TickObserver>> {
        std::mem::replace(&mut self.observer, observer)
    }

    pub(crate) fn is_installed(&self) -> bool {
        self.observer.is_some()
    }

    #[inline]
    pub(crate) fn tick(&mut self, tick: u64, boundary: Boundary) {
        if let Some(observer) = self.observer.as_mut() {
            observer.tick(tick, boundary);
        }
    }

    #[inline]
    pub(crate) fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
        if let Some(observer) = self.observer.as_mut() {
            observer.phase(phase, boundary);
        }
    }

    #[inline]
    pub(crate) fn system(
        &mut self,
        system: u32,
        name: &'static str,
        stage: Stage,
        boundary: Boundary,
    ) {
        if let Some(observer) = self.observer.as_mut() {
            observer.system(system, name, stage, boundary);
        }
    }

    pub(crate) fn decide_span(
        &mut self,
        system: u32,
        name: &'static str,
    ) -> Option<Box<dyn SystemSpan>> {
        self.observer.as_mut()?.decide_span(system, name)
    }

    pub(crate) fn decide_repeated(&mut self, system: u32, name: &'static str) {
        if let Some(observer) = self.observer.as_mut() {
            observer.decide_repeated(system, name);
        }
    }
}

/// The hash of every chunk of every canonical column, taken at one moment.
///
/// Chunk hashes are cached by the columns (the world hash needs them anyway),
/// so taking one is a walk over the chunks, not a rehash of the state. A value
/// holds no reference to the world: keeping the previous one does not make the
/// next writes copy chunks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkHashes {
    columns: BTreeMap<(&'static str, &'static str), Vec<u64>>,
}

impl ChunkHashes {
    pub(crate) fn collector<'a>(
        table: &'static str,
        into: &'a mut ChunkHashes,
    ) -> ChunkCollector<'a> {
        ChunkCollector { table, into }
    }

    /// Chunks in all, over every column.
    pub fn total(&self) -> u64 {
        self.columns
            .values()
            .map(|chunks| chunks.len() as u64)
            .sum()
    }

    /// Chunks whose hash differs from `previous`: the chunks written since then
    /// with a different result. Chunks that exist only on one side (a column
    /// that grew, shrank or appeared) count as changed.
    pub fn changed_since(&self, previous: &ChunkHashes) -> u64 {
        let mut changed = 0u64;
        for (key, chunks) in &self.columns {
            match previous.columns.get(key) {
                Some(before) => {
                    changed += chunks
                        .iter()
                        .enumerate()
                        .filter(|(index, hash)| before.get(*index) != Some(*hash))
                        .count() as u64;
                    changed += before.len().saturating_sub(chunks.len()) as u64;
                }
                None => changed += chunks.len() as u64,
            }
        }
        for (key, before) in &previous.columns {
            if !self.columns.contains_key(key) {
                changed += before.len() as u64;
            }
        }
        changed
    }
}

pub(crate) struct ChunkCollector<'a> {
    table: &'static str,
    into: &'a mut ChunkHashes,
}

impl TableVisitor for ChunkCollector<'_> {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let hashes = (0..column.chunk_count())
            .map(|chunk| column.chunk_hash(chunk))
            .collect();
        self.into.columns.insert((self.table, meta.name), hashes);
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// One chunk written since the dirty flags were last cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DirtyChunk {
    /// The table.
    pub table: &'static str,
    /// The column (`$generations` and `$links` for the slot allocator).
    pub column: &'static str,
    /// The chunk index.
    pub chunk: usize,
}

pub(crate) struct DirtyCollector<'a> {
    table: &'static str,
    into: &'a mut Vec<DirtyChunk>,
}

impl<'a> DirtyCollector<'a> {
    pub(crate) fn new(table: &'static str, into: &'a mut Vec<DirtyChunk>) -> Self {
        DirtyCollector { table, into }
    }
}

impl TableVisitor for DirtyCollector<'_> {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        for chunk in 0..column.chunk_count() {
            if column.is_dirty(chunk) {
                self.into.push(DirtyChunk {
                    table: self.table,
                    column: meta.name,
                    chunk,
                });
            }
        }
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// Where one column of a table keeps its cells: the identities of its storage
/// and of every chunk, with no cell read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ColumnShape {
    pub(crate) name: &'static str,
    pub(crate) len: usize,
    pub(crate) chunk_rows: usize,
    pub(crate) storage: usize,
    pub(crate) chunks: Vec<usize>,
}

/// Collects the [`ColumnShape`] of every canonical column of a table.
#[derive(Default)]
pub(crate) struct ShapeCollector {
    pub(crate) columns: Vec<ColumnShape>,
}

impl TableVisitor for ShapeCollector {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        self.columns.push(ColumnShape {
            name: meta.name,
            len: column.len(),
            chunk_rows: column.chunk_rows(),
            storage: column.storage_addr(),
            chunks: (0..column.chunk_count())
                .map(|chunk| column.chunk_addr(chunk))
                .collect(),
        });
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// The allocations that hold the chunks of a world's canonical columns, and
/// their sizes.
///
/// An identity is meaningful only while something keeps the allocation alive:
/// the world the value was taken from does, a value alone does not. Compare
/// identities of worlds that are all still held (a timeline holds its
/// keyframes), never of one that was dropped, since an allocation address can
/// be handed out again once it is freed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkIdentities {
    chunks: BTreeMap<usize, usize>,
}

impl ChunkIdentities {
    /// The chunks of every canonical column of `world`. A walk over the chunk
    /// pointers: no cell is read and nothing is copied.
    pub fn of(world: &World) -> ChunkIdentities {
        let mut shapes = ChunkIdentities::default();
        for name in world.table_names() {
            if let Some(table) = world.any_table(name) {
                table.visit_dyn(&mut IdentityCollector { into: &mut shapes });
            }
        }
        shapes
    }

    /// Number of distinct chunk allocations.
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Whether the world has no chunk.
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Bytes the chunks hold, each allocation counted once.
    pub fn bytes(&self) -> u64 {
        self.chunks.values().map(|bytes| *bytes as u64).sum()
    }

    /// `(allocation, bytes)` of every chunk, in allocation order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.chunks.iter().map(|(addr, bytes)| (*addr, *bytes))
    }
}

struct IdentityCollector<'a> {
    into: &'a mut ChunkIdentities,
}

impl TableVisitor for IdentityCollector<'_> {
    fn column(&mut self, _meta: &ColumnMeta, column: &dyn AnyColumn) {
        for chunk in 0..column.chunk_count() {
            self.into
                .chunks
                .insert(column.chunk_addr(chunk), column.chunk_bytes(chunk));
        }
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// The reverse index of one relation column, or the pair index of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexMemory {
    /// The relation column; `$pair` for a pair table's index.
    pub name: &'static str,
    /// Rows the index lists (a symmetric pair counts once per orientation).
    pub entries: u64,
    /// Bytes of its keys, lists and entries.
    pub bytes: u64,
}

/// What one table holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableMemory {
    /// The table.
    pub table: &'static str,
    /// Live rows.
    pub rows: u64,
    /// Bytes of every column: the saved ones, the derived ones, history rings
    /// and the slot allocator.
    pub column_bytes: u64,
    /// The reverse and pair indexes, the columns' declaration order first.
    pub indexes: Vec<IndexMemory>,
}

impl TableMemory {
    /// Bytes of the indexes.
    pub fn index_bytes(&self) -> u64 {
        self.indexes.iter().map(|index| index.bytes).sum()
    }
}

/// What the scheduled event queue holds (commands waiting in the internal lane
/// are events too).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueMemory {
    /// Events queued.
    pub events: u64,
    /// Bytes of their handles, bodies and payloads.
    pub bytes: u64,
}

/// What the state of a world holds. See the [module docs](self).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldMemory {
    /// The tables, in name order.
    pub tables: Vec<TableMemory>,
    /// The event queue.
    pub queue: QueueMemory,
}

impl WorldMemory {
    /// Bytes of the columns, the indexes and the queue.
    pub fn total_bytes(&self) -> u64 {
        self.tables
            .iter()
            .map(|table| table.column_bytes + table.index_bytes())
            .sum::<u64>()
            + self.queue.bytes
    }
}

/// What the logs of a simulation hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogMemory {
    /// Records the command log shows.
    pub command_records: u64,
    /// Records its limit has dropped.
    pub command_records_dropped: u64,
    /// Bytes of the command log.
    pub command_bytes: u64,
    /// Entries of the tick hash log.
    pub tick_hashes: u64,
    /// Bytes of the tick hash log.
    pub tick_hash_bytes: u64,
}

/// What a simulation holds: its world and its logs. The development tools
/// (attribution, causality) and the commands still waiting outside the state
/// are not counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimMemory {
    /// The state.
    pub world: WorldMemory,
    /// The logs.
    pub logs: LogMemory,
}

impl SimMemory {
    /// Bytes of the state and the logs.
    pub fn total_bytes(&self) -> u64 {
        self.world.total_bytes() + self.logs.command_bytes + self.logs.tick_hash_bytes
    }
}

/// Bytes of a relation index per target: the key, the pointer to its list, the
/// list's reference counts and its header.
const RELATION_TARGET_BYTES: usize = std::mem::size_of::<u64>()
    + std::mem::size_of::<Arc<()>>()
    + 2 * std::mem::size_of::<usize>()
    + std::mem::size_of::<Vec<u64>>();
/// Bytes of a pair index per first key, counted the same way.
const PAIR_KEY_BYTES: usize = std::mem::size_of::<u64>()
    + std::mem::size_of::<Arc<()>>()
    + 2 * std::mem::size_of::<usize>()
    + std::mem::size_of::<BTreeMap<u64, u64>>();
/// Bytes of a row id (two `u32`), which is also the size of an index key.
const ID_BYTES: usize = std::mem::size_of::<u64>();

#[derive(Default)]
struct ColumnBytes {
    total: u64,
}

impl ColumnBytes {
    fn add(&mut self, column: &dyn AnyColumn) {
        self.total += column.data_bytes();
    }
}

impl TableVisitor for ColumnBytes {
    fn column(&mut self, _meta: &ColumnMeta, column: &dyn AnyColumn) {
        self.add(column);
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// Raw ids of `column` in the live rows `slots`; `None` for a `NONE` id.
fn live_ids<'a>(
    column: &'a dyn AnyColumn,
    slots: &'a [(u32, u32)],
) -> impl Iterator<Item = Option<u64>> + 'a {
    slots.iter().map(move |(slot, _)| {
        match column.cell_value(usize::try_from(*slot).unwrap_or(usize::MAX)) {
            Some(CellValue::Id(raw)) if raw & u64::from(u32::MAX) != u64::from(NONE_INDEX) => {
                Some(raw)
            }
            _ => None,
        }
    })
}

/// The memory of one table. The indexes are derived from the columns, so their
/// content is read back from the columns; the table's own are not walked.
pub(crate) fn table_memory(name: &'static str, table: &dyn AnyTable) -> TableMemory {
    let meta = table.meta();
    let mut columns = ColumnBytes::default();
    table.visit_dyn(&mut columns);
    for column in meta.columns.iter().filter(|column| !column.canonical) {
        if let Some(cells) = table.column_by_name(column.name) {
            columns.add(cells);
        }
    }

    let slots = table.live_slot_list();
    let mut indexes = Vec::new();
    for column in meta.relation_columns() {
        let Some(cells) = table.column_by_name(column.name) else {
            continue;
        };
        let mut targets = BTreeSet::new();
        let mut entries = 0usize;
        for target in live_ids(cells, &slots).flatten() {
            targets.insert(target);
            entries += 1;
        }
        indexes.push(IndexMemory {
            name: column.name,
            entries: entries as u64,
            bytes: (targets.len() * RELATION_TARGET_BYTES + entries * ID_BYTES) as u64,
        });
    }
    if let Some(pair) = meta.pair
        && let Some(first) = table.column_by_name(pair.first)
        && let Some(second) = table.column_by_name(pair.second)
    {
        let mut entries = BTreeSet::new();
        for (a, b) in live_ids(first, &slots).zip(live_ids(second, &slots)) {
            let (Some(a), Some(b)) = (a, b) else {
                continue;
            };
            entries.insert((a, b));
            if pair.symmetric {
                entries.insert((b, a));
            }
        }
        let keys: BTreeSet<u64> = entries.iter().map(|(first, _)| *first).collect();
        indexes.push(IndexMemory {
            name: "$pair",
            entries: entries.len() as u64,
            bytes: (keys.len() * PAIR_KEY_BYTES + entries.len() * 2 * ID_BYTES) as u64,
        });
    }
    TableMemory {
        table: name,
        rows: table.live_rows() as u64,
        column_bytes: columns.total,
        indexes,
    }
}
