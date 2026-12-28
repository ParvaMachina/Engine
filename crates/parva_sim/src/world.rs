//! The world: every table of the simulation, and its snapshots.
//!
//! A [`World`] maps table names to type-erased tables. Cloning a world clones
//! `Arc` handles only, and a table is copied (itself just a bundle of column
//! pointers) the first time it is written while a snapshot still holds it. A
//! [`Snapshot`] is therefore a pointer copy of the world: taking one costs
//! O(number of tables), and what it sees never changes (ADR-008).
//!
//! Tables are kept in name order, so the world hash and the canonical dump do
//! not depend on registration order.
//!
//! Besides its tables the world holds the two pieces of simulation state that
//! are not tables: the **tick counter** and the **scheduled event queue**. Both
//! are part of the hash and of the canonical bytes, and snapshots carry them
//! (the queue is shared copy-on-write, like a table).
//!
//! A world also carries its [resources](crate::resource): shared, immutable game
//! data (compiled content, a map) that is **not** state. They are left out of the
//! hash and of the canonical bytes, and a snapshot carries them by pointer.

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_det::{CanonWriter, StableHasher};

use crate::events::{EventHandle, EventKind, EventQueue};
use crate::knowledge::frames_subject;
use crate::observe::{
    ChunkHashes, DirtyChunk, DirtyCollector, QueueMemory, WorldMemory, table_memory,
};
use crate::resource::{Resource, ResourceSet};
use crate::table::{AnyTable, Table};
use crate::tag::TableTag;
use crate::visit::CanonDump;

/// Errors raised when assembling a world.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorldError {
    /// A table with this name is already registered.
    #[error("table `{0}` is already registered")]
    DuplicateTable(&'static str),
    /// Another table has the same [`TableTag`]: the engine tables that point at
    /// "a row of some table" could not tell the two apart. Rename one of them.
    #[error("table `{table}` has the same tag as table `{other}`")]
    TagCollision {
        /// The table being registered.
        table: &'static str,
        /// The table that already has its tag.
        other: &'static str,
    },
}

/// All simulation tables. See the [module docs](self).
#[derive(Clone, Default)]
pub struct World {
    tables: BTreeMap<&'static str, Arc<dyn AnyTable>>,
    tags: BTreeMap<TableTag, &'static str>,
    tick: u64,
    events: Arc<EventQueue>,
    resources: Arc<ResourceSet>,
    /// Records the command log had when the world was at this point, so that a
    /// rewind to a copy can tell how many a bounded log misses. Bookkeeping of
    /// the simulation, not state: neither hashed nor saved.
    logged_commands: u64,
    /// `(subject, frames table)` of every frames table of the world (ADR-031),
    /// in the order of the frames tables' names. Derived from `tables`, so that
    /// a knowledge read need not look through them: not state.
    frames: Vec<(&'static str, &'static str)>,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("tables", &self.tables.keys().collect::<Vec<_>>())
            .field("tick", &self.tick)
            .field("events", &self.events.len())
            .field("resources", &self.resources)
            .finish()
    }
}

impl World {
    /// World without tables.
    pub fn new() -> Self {
        World::default()
    }

    /// Registers `table` under its name.
    pub fn insert<T: Table>(&mut self, table: T) -> Result<(), WorldError> {
        let name = T::table_meta().name;
        if self.tables.contains_key(name) {
            return Err(WorldError::DuplicateTable(name));
        }
        let tag = TableTag::of(name);
        if let Some(other) = self.tags.get(&tag) {
            return Err(WorldError::TagCollision { table: name, other });
        }
        self.tags.insert(tag, name);
        if let Some(subject) = frames_subject(&table) {
            let at = self.frames.partition_point(|(_, frames)| *frames < name);
            self.frames.insert(at, (subject, name));
        }
        self.tables.insert(name, Arc::new(table));
        Ok(())
    }

    /// `(subject, frames table)` of the world, in the order of the frames
    /// tables' names.
    pub(crate) fn frames_tables(&self) -> &[(&'static str, &'static str)] {
        &self.frames
    }

    /// The live rows of the table called `name`; `0` without one.
    pub(crate) fn live_rows(&self, name: &str) -> u64 {
        self.tables
            .get(name)
            .map_or(0, |table| table.live_rows() as u64)
    }

    /// The name of the table tagged `tag`, if the world has one.
    pub fn table_by_tag(&self, tag: TableTag) -> Option<&'static str> {
        self.tags.get(&tag).copied()
    }

    /// Names of the registered tables, in ascending order.
    pub fn table_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.tables.keys().copied()
    }

    /// The table called `name`, type-erased: reflection, queries and diffs read
    /// tables through it.
    pub fn any_table(&self, name: &str) -> Option<&dyn AnyTable> {
        self.tables.get(name).map(|table| &**table)
    }

    /// The table of type `T`.
    pub fn table<T: Table>(&self) -> Option<&T> {
        self.tables
            .get(T::table_meta().name)?
            .as_any()
            .downcast_ref::<T>()
    }

    /// Mutable access to the table of type `T`. If a snapshot still shares the
    /// table, it is copied first (its columns stay shared until written).
    pub fn table_mut<T: Table>(&mut self) -> Option<&mut T> {
        let slot = self.tables.get_mut(T::table_meta().name)?;
        if !slot.as_any().is::<T>() {
            return None;
        }
        if Arc::get_mut(slot).is_none() {
            *slot = slot.clone_arc();
        }
        Arc::get_mut(slot)?.as_any_mut().downcast_mut::<T>()
    }

    /// The tick the world is at: the number of ticks completed so far.
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Sets the tick counter. For loading a save or starting at a later tick.
    pub fn set_tick(&mut self, tick: u64) {
        self.tick = tick;
    }

    pub(crate) fn advance_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub(crate) fn logged_commands(&self) -> u64 {
        self.logged_commands
    }

    pub(crate) fn set_logged_commands(&mut self, count: u64) {
        self.logged_commands = count;
    }

    /// The resource of type `R`, if the world carries one.
    pub fn resource<R: Resource>(&self) -> Option<&R> {
        self.resources.get::<R>()
    }

    /// `(name, fingerprint)` of every resource, in name order.
    pub fn resource_fingerprints(&self) -> Vec<(&'static str, [u8; 32])> {
        self.resources.fingerprints()
    }

    /// Replaces the resources. A world comes out of a save without any;
    /// [`SimBuilder::build`](crate::SimBuilder::build) binds the game's.
    pub(crate) fn bind_resources(&mut self, resources: ResourceSet) {
        self.resources = Arc::new(resources);
    }

    /// Replaces the resources `swap` names. A snapshot taken before keeps the
    /// resources it was taken with: the set is copied when it is shared.
    pub(crate) fn swap_resources(&mut self, swap: &crate::resource::ContentSwap) {
        Arc::make_mut(&mut self.resources).apply_swap(swap);
    }

    pub(crate) fn check_swap(
        &self,
        swap: &crate::resource::ContentSwap,
    ) -> Result<(), crate::resource::SwapError> {
        self.resources.check_swap(swap)
    }

    /// The scheduled event queue.
    pub fn events(&self) -> &EventQueue {
        &self.events
    }

    /// Replaces the event queue, for loading a save.
    pub fn set_events(&mut self, events: EventQueue) {
        self.events = Arc::new(events);
    }

    /// Queues an event due at `tick`. Events due at or before the current tick
    /// run the next time the tick drains the queue.
    pub fn schedule_event(
        &mut self,
        tick: u64,
        order_key: u64,
        kind: EventKind,
        payload: Vec<u8>,
    ) -> EventHandle {
        Arc::make_mut(&mut self.events).schedule(tick, order_key, kind, payload)
    }

    /// See [`EventQueue::reserve`].
    pub(crate) fn reserve_event_seqs(&mut self, count: u64) -> u64 {
        Arc::make_mut(&mut self.events).reserve(count)
    }

    /// See [`EventQueue::use_reserved`].
    pub(crate) fn use_reserved_event_seqs(&mut self, start: u64, count: u64) {
        Arc::make_mut(&mut self.events).use_reserved(start, count);
    }

    /// See [`EventQueue::end_reservation`].
    pub(crate) fn end_event_reservation(&mut self) {
        Arc::make_mut(&mut self.events).end_reservation();
    }

    /// Cancels a queued event; `false` when it already fired or was cancelled.
    pub fn cancel_event(&mut self, handle: EventHandle) -> bool {
        if !self.events.contains(handle) {
            return false;
        }
        Arc::make_mut(&mut self.events).cancel(handle)
    }

    pub(crate) fn pop_due_event(&mut self, now: u64) -> Option<(EventHandle, EventKind, Vec<u8>)> {
        self.events.peek_due(now)?;
        Arc::make_mut(&mut self.events).pop_due(now)
    }

    /// Removes the first internal-lane command due at or before `now`.
    pub(crate) fn pop_due_internal(&mut self, now: u64) -> Option<(EventHandle, Vec<u8>)> {
        let handle = self.events.find_due_of(now, EventKind::INTERNAL_COMMAND)?;
        let payload = Arc::make_mut(&mut self.events).take(handle)?;
        Some((handle, payload))
    }

    /// Takes a snapshot: a pointer copy that later writes never affect.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            world: self.clone(),
        }
    }

    /// Hash of the whole state, reusing every valid cached chunk hash.
    pub fn hash(&self) -> u64 {
        self.hash_with(false)
    }

    /// Hash of the whole state recomputed from the cells, ignoring all caches.
    /// Equal to [`World::hash`] by construction; used to verify it.
    pub fn hash_from_scratch(&self) -> u64 {
        self.hash_with(true)
    }

    fn hash_with(&self, from_scratch: bool) -> u64 {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_len(self.tables.len());
        for (name, table) in &self.tables {
            writer
                .write_str(name)
                .write_u64(table.state_hash(from_scratch));
        }
        writer
            .write_u64(self.tick)
            .write_u64(self.events.state_hash());
        writer.into_inner().finish()
    }

    /// `(table name, table hash)` for every table, in name order. The level
    /// below the world hash that desync bisection compares.
    pub fn table_hashes(&self) -> Vec<(&'static str, u64)> {
        self.tables
            .iter()
            .map(|(name, table)| (*name, table.state_hash(false)))
            .collect()
    }

    /// The bytes every table, index and the event queue of this world hold (see
    /// [`WorldMemory`]). Reads the relation columns: a report to ask for now
    /// and then, not every tick.
    pub fn memory(&self) -> WorldMemory {
        WorldMemory {
            tables: self
                .tables
                .iter()
                .map(|(name, table)| table_memory(name, &**table))
                .collect(),
            queue: QueueMemory {
                events: self.events.len() as u64,
                bytes: self.events.memory_bytes(),
            },
        }
    }

    /// The hash of every chunk of every canonical column, for counting what
    /// changed between two moments ([`ChunkHashes::changed_since`]).
    pub fn chunk_hashes(&self) -> ChunkHashes {
        let mut hashes = ChunkHashes::default();
        for (name, table) in &self.tables {
            table.visit_dyn(&mut ChunkHashes::collector(name, &mut hashes));
        }
        hashes
    }

    /// Every chunk written since the dirty flags were last cleared
    /// ([`World::clear_dirty`]), in table, column and chunk order. A new column
    /// starts dirty. Dirty flags are bookkeeping, not state: they are in neither
    /// the hash nor the canonical bytes.
    pub fn dirty_chunks(&self) -> Vec<DirtyChunk> {
        let mut dirty = Vec::new();
        for (name, table) in &self.tables {
            table.visit_dyn(&mut DirtyCollector::new(name, &mut dirty));
        }
        dirty
    }

    /// Resets every dirty flag. No chunk is copied, and a table that no flag is
    /// set on is left shared with any snapshot.
    pub fn clear_dirty(&mut self) {
        for (name, slot) in &mut self.tables {
            let mut dirty = Vec::new();
            slot.visit_dyn(&mut DirtyCollector::new(name, &mut dirty));
            if dirty.is_empty() {
                continue;
            }
            if Arc::get_mut(slot).is_none() {
                *slot = slot.clone_arc();
            }
            if let Some(table) = Arc::get_mut(slot) {
                table.clear_dirty_flags();
            }
        }
    }

    /// Canonical bytes of the whole state: what a save is made of.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut writer = CanonWriter::new_vec();
        writer.write_len(self.tables.len());
        for table in self.tables.values() {
            let mut dump = CanonDump::new(table.name());
            table.visit_dyn(&mut dump);
            writer.write_bytes_prefixed(&dump.into_bytes());
        }
        writer.write_u64(self.tick);
        let mut events = CanonWriter::new_vec();
        self.events.write_canon(&mut events);
        writer.write_bytes_prefixed(&events.into_inner());
        writer.into_inner()
    }
}

/// An immutable point-in-time copy of a [`World`].
///
/// Cheap to take and to hold: it shares every column chunk with the live world
/// until the world writes to it.
#[derive(Clone, Debug)]
pub struct Snapshot {
    world: World,
}

impl Snapshot {
    /// The table of type `T` as it was when the snapshot was taken.
    pub fn table<T: Table>(&self) -> Option<&T> {
        self.world.table::<T>()
    }

    /// Names of the tables, in ascending order.
    pub fn table_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.world.table_names()
    }

    /// The snapshot as a read-only [`World`].
    pub fn as_world(&self) -> &World {
        &self.world
    }

    /// The tick the world was at.
    pub fn tick(&self) -> u64 {
        self.world.tick()
    }

    /// The event queue as it was.
    pub fn events(&self) -> &EventQueue {
        self.world.events()
    }

    /// The resource of type `R` the world carried when the snapshot was taken.
    pub fn resource<R: Resource>(&self) -> Option<&R> {
        self.world.resource::<R>()
    }

    /// `(name, fingerprint)` of the resources the snapshot carries.
    pub fn resource_fingerprints(&self) -> Vec<(&'static str, [u8; 32])> {
        self.world.resource_fingerprints()
    }

    /// World hash (see [`World::hash`]).
    pub fn hash(&self) -> u64 {
        self.world.hash()
    }

    /// World hash recomputed from scratch (see [`World::hash_from_scratch`]).
    pub fn hash_from_scratch(&self) -> u64 {
        self.world.hash_from_scratch()
    }

    /// Per-table hashes (see [`World::table_hashes`]).
    pub fn table_hashes(&self) -> Vec<(&'static str, u64)> {
        self.world.table_hashes()
    }

    /// Canonical bytes (see [`World::canonical_bytes`]).
    pub fn canonical_bytes(&self) -> Vec<u8> {
        self.world.canonical_bytes()
    }

    /// Chunk hashes (see [`World::chunk_hashes`]).
    pub fn chunk_hashes(&self) -> ChunkHashes {
        self.world.chunk_hashes()
    }
}
