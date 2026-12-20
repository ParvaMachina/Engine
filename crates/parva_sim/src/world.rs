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

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_det::{CanonWriter, StableHasher};

use crate::table::{AnyTable, Table};
use crate::visit::CanonDump;

/// Errors raised when assembling a world.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorldError {
    /// A table with this name is already registered.
    #[error("table `{0}` is already registered")]
    DuplicateTable(&'static str),
}

/// All simulation tables. See the [module docs](self).
#[derive(Clone, Default)]
pub struct World {
    tables: BTreeMap<&'static str, Arc<dyn AnyTable>>,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("tables", &self.tables.keys().collect::<Vec<_>>())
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
        self.tables.insert(name, Arc::new(table));
        Ok(())
    }

    /// Names of the registered tables, in ascending order.
    pub fn table_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.tables.keys().copied()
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

    /// Canonical bytes of the whole state: what a save is made of.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut writer = CanonWriter::new_vec();
        writer.write_len(self.tables.len());
        for table in self.tables.values() {
            let mut dump = CanonDump::new(table.name());
            table.visit_dyn(&mut dump);
            writer.write_bytes_prefixed(&dump.into_bytes());
        }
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
}
