//! Observing the tick without touching it.
//!
//! A [`TickObserver`] is told where each system's work begins and ends. It gets
//! the system's identity and the boundary, nothing else: no clock (the
//! simulation never reads one, ADR-010), no access to the world, and no way to
//! change what the tick does. A host that wants per-system timings reads its
//! own clock inside the callbacks; the simulation's state, tick results and
//! hashes are the same with an observer installed and without one.
//!
//! No observer is installed by default and the check for one is a single
//! `Option` test per boundary, so an unobserved simulation pays nothing else.
//!
//! The other half of the module is [`ChunkHashes`]: the hash of every chunk of
//! every canonical column at one moment. Comparing two of them says how many
//! chunks changed between two points in time, which is what a host reports as
//! the per-tick dirty chunk count.
//!
//! [`ChunkIdentities`] answers a different question: which allocations hold the
//! chunks of a world, and how many bytes each is. Two worlds that share a chunk
//! share its allocation, so the set of allocations a collection of worlds
//! (keyframes of a timeline) keeps alive, and what they cost together, can be
//! counted without comparing a single cell.

use std::collections::BTreeMap;

use crate::column::AnyColumn;
use crate::reflect::ColumnMeta;
use crate::visit::TableVisitor;
use crate::world::World;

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

    /// One stage of the system `system` (its registration id) named `name`.
    fn system(&mut self, system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        let _ = (system, name, stage, boundary);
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
