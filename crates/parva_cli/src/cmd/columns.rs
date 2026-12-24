//! The Merkle levels below a table: column roots and chunk leaves.
//!
//! A world hash is a tree: tables hold columns, columns hold chunks of rows
//! (ADR-008). `parva-trace-2` records that tree level by level, so that
//! `bisect` can tell a build that diverged where to look without the reference
//! build's cells: the table, the column, and the rows of the chunk whose leaf
//! differs. This module captures the levels from a [`World`], writes the
//! difference between two moments as trace entries, folds trace entries back
//! into the state they describe, and compares such a state with a world.
//!
//! A trace is untrusted input: every number read from one is checked against
//! the ceilings below before it sizes anything.

use std::collections::BTreeMap;

use parva_sim::reflect::ColumnMeta;
use parva_sim::{AnyColumn, TableVisitor, World};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::hash;

/// Most chunks all the columns of a trace may claim to have together: the leaf
/// state `bisect` builds from a trace is sized by what the trace says, so it is
/// bounded by this and not by the size of the file.
pub const MAX_TRACE_CHUNKS: u64 = 1 << 22;

/// Most differing chunks per column that `bisect` lists; the rest are counted.
pub const MAX_REPORTED_CHUNKS: usize = 64;

/// Most differing columns that `bisect` lists.
pub const MAX_REPORTED_COLUMNS: usize = 64;

/// What a column looks like to the hash: root, size and chunk leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnState {
    /// Merkle root of the column.
    pub(crate) root: u64,
    /// Rows per chunk.
    pub(crate) chunk_rows: u32,
    /// Rows in the column.
    pub(crate) len: u64,
    /// The hash of every chunk, in order.
    pub(crate) chunks: Vec<u64>,
}

/// `(table, column)`.
pub(crate) type ColumnKey = (String, String);

/// The Merkle levels of every canonical column of a world.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnHashes {
    pub(crate) columns: BTreeMap<ColumnKey, ColumnState>,
}

struct Collector<'a> {
    table: &'static str,
    into: &'a mut BTreeMap<ColumnKey, ColumnState>,
}

impl TableVisitor for Collector<'_> {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        self.into.insert(
            (self.table.to_owned(), meta.name.to_owned()),
            ColumnState {
                root: column.root_hash(),
                chunk_rows: u32::try_from(column.chunk_rows()).unwrap_or(u32::MAX),
                len: column.len() as u64,
                chunks: (0..column.chunk_count())
                    .map(|chunk| column.chunk_hash(chunk))
                    .collect(),
            },
        );
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

impl ColumnHashes {
    /// The levels of `world`. The chunk hashes are the columns' cached ones, so
    /// this is a walk over the chunks, not a rehash of the state.
    pub(crate) fn capture(world: &World) -> ColumnHashes {
        let mut columns = BTreeMap::new();
        for name in world.table_names() {
            if let Some(table) = world.any_table(name) {
                table.visit_dyn(&mut Collector {
                    table: name,
                    into: &mut columns,
                });
            }
        }
        ColumnHashes { columns }
    }

    /// The columns that differ from `previous`, as entries listing only the
    /// chunks whose leaf changed (every chunk of a column that is new).
    pub(crate) fn changes_since(&self, previous: &ColumnHashes) -> Vec<TraceColumn> {
        self.columns
            .iter()
            .filter_map(|(key, now)| {
                let before = previous.columns.get(key);
                if before.is_some_and(|before| before.root == now.root && before.len == now.len) {
                    return None;
                }
                let changed = now
                    .chunks
                    .iter()
                    .enumerate()
                    .filter(|(index, leaf)| {
                        before.and_then(|before| before.chunks.get(*index)) != Some(*leaf)
                    })
                    .map(|(index, leaf)| (index, *leaf));
                Some(TraceColumn::of(key, now, changed))
            })
            .collect()
    }

    /// Every column, with every chunk: the starting point of a trace.
    pub(crate) fn full(&self) -> Vec<TraceColumn> {
        self.columns
            .iter()
            .map(|(key, state)| {
                TraceColumn::of(key, state, state.chunks.iter().copied().enumerate())
            })
            .collect()
    }
}

/// One chunk leaf in a trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceChunk {
    /// Index of the chunk in its column.
    pub chunk: u32,
    /// Its hash (`0x` and 16 hex digits).
    pub hash: String,
}

/// A column in a trace: its root and size, and the chunk leaves that are listed.
///
/// In the `start` of a trace every chunk is listed; in a tick, the chunks whose
/// leaf differs from the tick before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceColumn {
    /// The table.
    pub table: String,
    /// The column.
    pub column: String,
    /// Merkle root of the column after the tick (`0x` and 16 hex digits).
    pub root: String,
    /// Rows per chunk.
    pub chunk_rows: u32,
    /// Rows in the column.
    pub len: u64,
    /// The chunk leaves.
    pub chunks: Vec<TraceChunk>,
}

impl TraceColumn {
    fn of(
        key: &ColumnKey,
        state: &ColumnState,
        chunks: impl Iterator<Item = (usize, u64)>,
    ) -> TraceColumn {
        TraceColumn {
            table: key.0.clone(),
            column: key.1.clone(),
            root: hash(state.root),
            chunk_rows: state.chunk_rows,
            len: state.len,
            chunks: chunks
                .map(|(index, leaf)| TraceChunk {
                    chunk: u32::try_from(index).unwrap_or(u32::MAX),
                    hash: hash(leaf),
                })
                .collect(),
        }
    }
}

/// A trace entry that does not describe a column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BadColumn(pub(crate) String);

fn parse_hash(text: &str) -> Option<u64> {
    let digits = text.strip_prefix("0x")?;
    if digits.len() != 16 {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

/// Chunks a column of `len` rows cut into `chunk_rows` rows has.
fn chunk_count(len: u64, chunk_rows: u32) -> u64 {
    len.div_ceil(u64::from(chunk_rows.max(1)))
}

/// The state a trace describes: the starting point with the entries of every
/// tick up to now folded in.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReferenceColumns {
    columns: BTreeMap<ColumnKey, ColumnState>,
    /// Chunk leaves held, over every column.
    leaves: u64,
}

impl ReferenceColumns {
    /// Folds one entry in: it replaces the column's root and size, resizes the
    /// leaves to the size and sets the leaves it lists.
    ///
    /// # Errors
    ///
    /// A hash that is not `0x` and 16 hex digits, a chunk size of zero, more
    /// chunks in all than [`MAX_TRACE_CHUNKS`], or a leaf past the last chunk.
    pub(crate) fn apply(&mut self, entry: &TraceColumn) -> Result<(), BadColumn> {
        let name = || format!("column `{}.{}`", entry.table, entry.column);
        let bad = |reason: &str| BadColumn(format!("{}: {reason}", name()));
        if entry.chunk_rows == 0 {
            return Err(bad("a chunk of zero rows"));
        }
        let count = chunk_count(entry.len, entry.chunk_rows);
        let key = (entry.table.clone(), entry.column.clone());
        let held = self
            .columns
            .get(&key)
            .map_or(0, |state| state.chunks.len() as u64);
        // `count` comes from the file and can be anything a `u64` holds: it is
        // held to the ceiling alone before it is added to anything, and the sum
        // is checked, so no input can wrap the arithmetic past the ceiling.
        let others = self.leaves.saturating_sub(held);
        let total = (count <= MAX_TRACE_CHUNKS)
            .then(|| others.checked_add(count))
            .flatten()
            .filter(|total| *total <= MAX_TRACE_CHUNKS)
            .ok_or_else(|| bad("the trace's columns have more chunks than the ceiling allows"))?;
        let root = parse_hash(&entry.root).ok_or_else(|| bad("the root is not a hash"))?;
        let mut leaves = Vec::with_capacity(entry.chunks.len());
        for chunk in &entry.chunks {
            if u64::from(chunk.chunk) >= count {
                return Err(bad("a chunk past the end of the column"));
            }
            let leaf = parse_hash(&chunk.hash).ok_or_else(|| bad("a leaf is not a hash"))?;
            leaves.push((chunk.chunk as usize, leaf));
        }
        self.leaves = total;
        let state = self.columns.entry(key).or_default();
        state.root = root;
        state.chunk_rows = entry.chunk_rows;
        state.len = entry.len;
        state.chunks.resize(count as usize, 0);
        for (index, leaf) in leaves {
            state.chunks[index] = leaf;
        }
        Ok(())
    }
}

/// A chunk whose leaf differs, and the rows it covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChunkDiff {
    /// Index of the chunk in its column.
    pub chunk: u32,
    /// First row of the chunk.
    pub row_start: u64,
    /// One past the last row of the chunk.
    pub row_end: u64,
    /// The leaf in the reference (`null` when the reference has no such chunk).
    pub expected_hash: Option<String>,
    /// The leaf in this run (`null` when this run has no such chunk).
    pub actual_hash: Option<String>,
}

/// A column whose root differs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ColumnDiff {
    /// The table.
    pub table: String,
    /// The column.
    pub column: String,
    /// Its root in the reference (`null` when the reference has no such column).
    pub expected_root: Option<String>,
    /// Its root in this run (`null` when this run has no such column).
    pub actual_root: Option<String>,
    /// How many chunks differ.
    pub chunks_differing: u32,
    /// The first of them, in chunk order; each names the rows it covers.
    pub chunks: Vec<ChunkDiff>,
}

impl ReferenceColumns {
    /// The columns of this reference whose root differs from `local`'s, with the
    /// chunks that differ, tables and columns in name order. Only columns of the
    /// tables in `tables` are looked at.
    pub(crate) fn compare(&self, local: &ColumnHashes, tables: &[String]) -> Vec<ColumnDiff> {
        let mut keys: Vec<&ColumnKey> = self
            .columns
            .keys()
            .chain(local.columns.keys())
            .filter(|key| tables.contains(&key.0))
            .collect();
        keys.sort();
        keys.dedup();
        keys.into_iter()
            .filter_map(|key| {
                let (expected, actual) = (self.columns.get(key), local.columns.get(key));
                if expected.map(|state| state.root) == actual.map(|state| state.root) {
                    return None;
                }
                Some(column_diff(key, expected, actual))
            })
            .take(MAX_REPORTED_COLUMNS)
            .collect()
    }
}

fn column_diff(
    key: &ColumnKey,
    expected: Option<&ColumnState>,
    actual: Option<&ColumnState>,
) -> ColumnDiff {
    let empty = ColumnState::default();
    let (before, after) = (expected.unwrap_or(&empty), actual.unwrap_or(&empty));
    // The rows a chunk covers follow this run's cut when it has the column.
    let rows = u64::from(
        actual
            .or(expected)
            .map_or(1, |state| state.chunk_rows)
            .max(1),
    );
    let len = before.len.max(after.len);
    let span = before.chunks.len().max(after.chunks.len());
    let mut differing = 0u32;
    let mut chunks = Vec::new();
    for index in 0..span {
        let (was, is) = (before.chunks.get(index), after.chunks.get(index));
        if was == is {
            continue;
        }
        differing = differing.saturating_add(1);
        if chunks.len() < MAX_REPORTED_CHUNKS {
            let row_start = (index as u64).saturating_mul(rows);
            chunks.push(ChunkDiff {
                chunk: u32::try_from(index).unwrap_or(u32::MAX),
                row_start,
                row_end: row_start.saturating_add(rows).min(len),
                expected_hash: was.map(|leaf| hash(*leaf)),
                actual_hash: is.map(|leaf| hash(*leaf)),
            });
        }
    }
    ColumnDiff {
        table: key.0.clone(),
        column: key.1.clone(),
        expected_root: expected.map(|state| hash(state.root)),
        actual_root: actual.map(|state| hash(state.root)),
        chunks_differing: differing,
        chunks,
    }
}
