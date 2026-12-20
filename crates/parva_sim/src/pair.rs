//! Pair relations: tables keyed by two ids.
//!
//! A table declared with `kind = Pair, key = (first, second)` is an ordinary
//! column table (it hashes, saves, snapshots and reflects like any other) whose
//! rows are unique by the pair of their two key columns. This module is the
//! derived index the generated table keeps next to the columns:
//!
//! - [`PairIndex`] maps `(first, second)` to the row, and answers "every row of
//!   `first`" as a range;
//! - it is *derived data*: never saved or hashed, rebuilt from the key columns
//!   after a load, and maintained by the generated `upsert` and `remove`;
//! - like [`RelationIndex`](crate::RelationIndex) it is copy-on-write per
//!   `first` key, so the first write after a snapshot copies the outer map
//!   (pointers) and only the lists of the keys actually touched.
//!
//! Keys are the packed raw ids ([`RowId::to_raw`]), so a recycled slot (a new
//! generation) never reads as the old pair.
//!
//! A **symmetric** pair is unordered: the generated table stores each row with
//! the smaller raw id first and records the pair under both orientations, so
//! `iter_from(x)` lists every partner of `x`.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::id::RowId;

/// Why a pair could not be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    /// A key column holds the `NONE` id.
    #[error("a pair key cannot be the `NONE` id")]
    NoneKey,
    /// The table has no free slot.
    #[error("the table is full")]
    Full,
}

/// Index from `(first, second)` to the row holding the pair. See the
/// [module docs](self).
#[derive(Clone, Debug)]
pub struct PairIndex<S: RowId> {
    by_first: BTreeMap<u64, Arc<BTreeMap<u64, S>>>,
    entries: usize,
}

impl<S: RowId> Default for PairIndex<S> {
    fn default() -> Self {
        PairIndex::new()
    }
}

impl<S: RowId> PairIndex<S> {
    /// Empty index.
    pub fn new() -> Self {
        PairIndex {
            by_first: BTreeMap::new(),
            entries: 0,
        }
    }

    /// The row holding the pair `(first, second)`.
    pub fn get(&self, first: u64, second: u64) -> Option<S> {
        self.by_first.get(&first)?.get(&second).copied()
    }

    /// Records that `row` holds `(first, second)`; returns the row that held
    /// the pair before, if any.
    pub fn insert(&mut self, first: u64, second: u64, row: S) -> Option<S> {
        let previous = Arc::make_mut(self.by_first.entry(first).or_default()).insert(second, row);
        if previous.is_none() {
            self.entries += 1;
        }
        previous
    }

    /// Forgets the pair `(first, second)`; returns the row that held it.
    pub fn remove(&mut self, first: u64, second: u64) -> Option<S> {
        let list = self.by_first.get_mut(&first)?;
        let removed = Arc::make_mut(list).remove(&second);
        if removed.is_some() {
            self.entries -= 1;
            if list.is_empty() {
                self.by_first.remove(&first);
            }
        }
        removed
    }

    /// The pairs that start with `first`, as `(second, row)` in ascending order
    /// of `second`.
    pub fn iter_from(&self, first: u64) -> impl Iterator<Item = (u64, S)> + '_ {
        self.by_first
            .get(&first)
            .into_iter()
            .flat_map(|list| list.iter().map(|(second, row)| (*second, *row)))
    }

    /// Every entry as `(first, second, row)`, ascending.
    pub fn iter(&self) -> impl Iterator<Item = (u64, u64, S)> + '_ {
        self.by_first.iter().flat_map(|(first, list)| {
            list.iter()
                .map(move |(second, row)| (*first, *second, *row))
        })
    }

    /// Number of entries (a symmetric pair counts once per orientation).
    pub fn len(&self) -> usize {
        self.entries
    }

    /// Whether nothing is indexed.
    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// Whether `self` and `other` share the allocation of `first`'s list
    /// (nothing has written that key since one was cloned from the other).
    pub fn shares_key(&self, other: &PairIndex<S>, first: u64) -> bool {
        match (self.by_first.get(&first), other.by_first.get(&first)) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Whether `other` holds the same entries.
    pub fn same_pairs(&self, other: &PairIndex<S>) -> bool {
        self.entries == other.entries && self.iter().eq(other.iter())
    }
}
