//! What differs between two worlds, down to the cell.
//!
//! The comparison walks the state's Merkle tree from the top and stops wherever
//! two hashes agree:
//!
//! 1. a table whose hash is equal in both worlds is skipped (cached hashes);
//! 2. in a table that differs, a column whose root is equal is skipped;
//! 3. in a column that differs, a chunk whose leaf hash is equal is skipped;
//! 4. only the cells of the remaining chunks are read, as
//!    [`CellValue`]s, and compared.
//!
//! The cost is therefore proportional to the chunks that changed, not to the
//! size of the state. Bisection and the action preview use the same function.
//!
//! What is reported is exactly the canonical state: every difference is a
//! [`Change`], and no difference between two worlds with equal hashes exists.
//! That includes the slot allocator (`$generations` and `$links` are columns
//! like any other, and its scalars are [`Change::Scalar`]), so a row that was
//! removed is visible even when all its cells already held their defaults.
//! Columns that are not canonical (`#[derived]`, `#[save(skip)]`) are not
//! compared; resources are not state.
//!
//! Slots a world has and the other lacks are one [`Change::RowsAdded`] or
//! [`Change::RowsRemoved`] per table, not a change per cell.

use std::collections::BTreeMap;

use crate::column::AnyColumn;
use crate::reflect::{CellValue, ColumnMeta};
use crate::table::AnyTable;
use crate::visit::TableVisitor;
use crate::world::World;

/// One cell that differs between the two worlds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellChange {
    /// The table.
    pub table: &'static str,
    /// Slot of the row.
    pub row: u32,
    /// Generation of the slot in the second world, or in the first when the
    /// slot is free there; `None` when it is free in both.
    pub generation: Option<u32>,
    /// The column (`$generations` and `$links` for the slot allocator).
    pub column: &'static str,
    /// The cell in the first world.
    pub before: CellValue,
    /// The cell in the second world.
    pub after: CellValue,
}

/// One difference between two worlds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The tick counters differ.
    Tick {
        /// In the first world.
        before: u64,
        /// In the second world.
        after: u64,
    },
    /// The scheduled event queues differ.
    Events,
    /// The second world has a table the first lacks.
    TableAdded {
        /// The table.
        table: &'static str,
    },
    /// The first world has a table the second lacks.
    TableRemoved {
        /// The table.
        table: &'static str,
    },
    /// The table has a different set of columns in the two worlds (a different
    /// schema under one name); its contents are not compared.
    TableReshaped {
        /// The table.
        table: &'static str,
    },
    /// The second world's table has more slots.
    RowsAdded {
        /// The table.
        table: &'static str,
        /// The first slot the first world lacks.
        from_slot: u32,
        /// How many slots the second world has more.
        count: u32,
    },
    /// The first world's table has more slots.
    RowsRemoved {
        /// The table.
        table: &'static str,
        /// The first slot the second world lacks.
        from_slot: u32,
        /// How many slots the first world has more.
        count: u32,
    },
    /// A column is cut into chunks of a different size in the two worlds. The
    /// chunk size is part of the hash (a save keeps it), so two worlds with equal
    /// cells and different chunking have different hashes; the cells are still
    /// compared and reported as usual.
    ChunkRows {
        /// The table.
        table: &'static str,
        /// The column.
        column: &'static str,
        /// Rows per chunk in the first world.
        before: u32,
        /// Rows per chunk in the second world.
        after: u32,
    },
    /// A scalar of the state differs (the allocator's free-list head, its live count).
    Scalar {
        /// The table.
        table: &'static str,
        /// The scalar's name.
        name: &'static str,
        /// In the first world.
        before: u64,
        /// In the second world.
        after: u64,
    },
    /// A cell differs.
    Cell(CellChange),
}

/// The result of [`diff`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldDiff {
    /// The differences found, tables in name order and, inside a table, cells
    /// in slot order.
    pub changes: Vec<Change>,
    /// Whether more differences exist than `limit` allowed.
    pub truncated: bool,
}

impl WorldDiff {
    /// Whether the worlds are the same state.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// The cell changes only.
    pub fn cells(&self) -> impl Iterator<Item = &CellChange> + '_ {
        self.changes.iter().filter_map(|change| match change {
            Change::Cell(cell) => Some(cell),
            _ => None,
        })
    }
}

/// What a table's traversal says about one column, without reading a cell.
struct ColumnSummary {
    name: &'static str,
    len: usize,
    chunk_rows: usize,
    root: u64,
    chunks: Vec<u64>,
}

#[derive(Default)]
struct Summary {
    columns: Vec<ColumnSummary>,
    scalars: Vec<(&'static str, u64)>,
}

impl TableVisitor for Summary {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        self.columns.push(ColumnSummary {
            name: meta.name,
            len: column.len(),
            chunk_rows: column.chunk_rows(),
            root: column.root_hash(),
            chunks: (0..column.chunk_count())
                .map(|chunk| column.chunk_hash(chunk))
                .collect(),
        });
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.scalars.push((name, value));
    }
}

/// The cells of chosen chunks, read in one more traversal.
struct CellReader<'a> {
    wanted: &'a BTreeMap<&'static str, Vec<usize>>,
    cells: BTreeMap<&'static str, BTreeMap<usize, Vec<CellValue>>>,
}

impl TableVisitor for CellReader<'_> {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let Some(chunks) = self.wanted.get(meta.name) else {
            return;
        };
        let rows = column.chunk_rows();
        let read = self.cells.entry(meta.name).or_default();
        for chunk in chunks {
            let start = chunk * rows;
            let end = (start + rows).min(column.len());
            read.insert(
                *chunk,
                (start..end)
                    .filter_map(|row| column.cell_value(row))
                    .collect(),
            );
        }
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// Compares two worlds. At most `limit` differences are returned and
/// [`WorldDiff::truncated`] says whether there were more. See the
/// [module docs](self).
pub fn diff(a: &World, b: &World, limit: u32) -> WorldDiff {
    let mut out = Collector {
        limit: limit as usize,
        diff: WorldDiff::default(),
    };

    if a.tick() != b.tick() {
        out.push(Change::Tick {
            before: a.tick(),
            after: b.tick(),
        });
    }
    if a.events().state_hash() != b.events().state_hash() {
        out.push(Change::Events);
    }

    let mut names: Vec<&'static str> = a.table_names().chain(b.table_names()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        match (a.any_table(name), b.any_table(name)) {
            (Some(_), None) => out.push(Change::TableRemoved { table: name }),
            (None, Some(_)) => out.push(Change::TableAdded { table: name }),
            (Some(before), Some(after)) => diff_table(name, before, after, &mut out),
            (None, None) => {}
        }
    }
    out.diff
}

struct Collector {
    limit: usize,
    diff: WorldDiff,
}

impl Collector {
    fn full(&self) -> bool {
        self.diff.changes.len() >= self.limit
    }

    /// Adds a change; past the limit it only records that there was more.
    fn push(&mut self, change: Change) {
        if self.diff.changes.len() < self.limit {
            self.diff.changes.push(change);
        } else {
            self.diff.truncated = true;
        }
    }
}

fn diff_table(name: &'static str, a: &dyn AnyTable, b: &dyn AnyTable, out: &mut Collector) {
    // Step 1 of the descent: equal table hashes end it.
    if a.state_hash(false) == b.state_hash(false) {
        return;
    }
    if out.full() {
        // There is a difference here and no room to describe it.
        out.diff.truncated = true;
        return;
    }
    let mut left = Summary::default();
    a.visit_dyn(&mut left);
    let mut right = Summary::default();
    b.visit_dyn(&mut right);

    let same_shape = left.columns.len() == right.columns.len()
        && left
            .columns
            .iter()
            .zip(&right.columns)
            .all(|(l, r)| l.name == r.name);
    if !same_shape {
        out.push(Change::TableReshaped { table: name });
        return;
    }

    for ((lname, lvalue), (rname, rvalue)) in left.scalars.iter().zip(&right.scalars) {
        if lname == rname && lvalue != rvalue {
            out.push(Change::Scalar {
                table: name,
                name: lname,
                before: *lvalue,
                after: *rvalue,
            });
        }
    }

    // Slots one side has and the other lacks (every column has the slot count).
    let slots = |summary: &Summary| summary.columns.first().map_or(0, |column| column.len);
    let (left_slots, right_slots) = (slots(&left), slots(&right));
    let common = left_slots.min(right_slots);
    if right_slots > left_slots {
        out.push(Change::RowsAdded {
            table: name,
            from_slot: clamp_slot(left_slots),
            count: clamp_slot(right_slots - left_slots),
        });
    } else if left_slots > right_slots {
        out.push(Change::RowsRemoved {
            table: name,
            from_slot: clamp_slot(right_slots),
            count: clamp_slot(left_slots - right_slots),
        });
    }

    // Steps 2 and 3: the chunks, per column, whose cells have to be read.
    let mut wanted_left: BTreeMap<&'static str, Vec<usize>> = BTreeMap::new();
    let mut wanted_right: BTreeMap<&'static str, Vec<usize>> = BTreeMap::new();
    for (l, r) in left.columns.iter().zip(&right.columns) {
        if l.root == r.root {
            continue;
        }
        if l.chunk_rows != r.chunk_rows {
            out.push(Change::ChunkRows {
                table: name,
                column: l.name,
                before: clamp_slot(l.chunk_rows),
                after: clamp_slot(r.chunk_rows),
            });
        }
        if common == 0 {
            continue;
        }
        if l.chunk_rows == r.chunk_rows {
            // Chunks that start past the common slots only hold added or
            // removed rows.
            let rows = l.chunk_rows;
            let chunks: Vec<usize> = (0..l.chunks.len().min(r.chunks.len()))
                .filter(|chunk| l.chunks[*chunk] != r.chunks[*chunk] && chunk * rows < common)
                .collect();
            if !chunks.is_empty() {
                wanted_left.insert(l.name, chunks.clone());
                wanted_right.insert(r.name, chunks);
            }
        } else {
            // Different chunking: no leaf is comparable, read both columns whole.
            wanted_left.insert(l.name, (0..l.chunks.len()).collect());
            wanted_right.insert(r.name, (0..r.chunks.len()).collect());
        }
    }
    if wanted_left.is_empty() {
        return;
    }

    let mut read_left = CellReader {
        wanted: &wanted_left,
        cells: BTreeMap::new(),
    };
    a.visit_dyn(&mut read_left);
    let mut read_right = CellReader {
        wanted: &wanted_right,
        cells: BTreeMap::new(),
    };
    b.visit_dyn(&mut read_right);

    let mut cells: Vec<CellChange> = Vec::new();
    for (l, r) in left.columns.iter().zip(&right.columns) {
        let (Some(before), Some(after)) =
            (read_left.cells.get(l.name), read_right.cells.get(r.name))
        else {
            continue;
        };
        let cell_at = |read: &BTreeMap<usize, Vec<CellValue>>, rows: usize, row: usize| {
            read.get(&(row / rows))
                .and_then(|chunk| chunk.get(row % rows))
                .cloned()
        };
        let candidates: Vec<usize> = if l.chunk_rows == r.chunk_rows {
            let rows = l.chunk_rows;
            before
                .keys()
                .flat_map(|chunk| chunk * rows..(chunk + 1) * rows)
                .collect()
        } else {
            (0..common).collect()
        };
        for row in candidates.into_iter().filter(|row| *row < common) {
            let (Some(x), Some(y)) = (
                cell_at(before, l.chunk_rows, row),
                cell_at(after, r.chunk_rows, row),
            ) else {
                continue;
            };
            if x != y {
                let slot = clamp_slot(row);
                let generation = match (a.slot_info(slot), b.slot_info(slot)) {
                    (_, Some((generation, true))) | (Some((generation, true)), _) => {
                        Some(generation)
                    }
                    _ => None,
                };
                cells.push(CellChange {
                    table: name,
                    row: slot,
                    generation,
                    column: l.name,
                    before: x,
                    after: y,
                });
            }
        }
    }
    // Column-major so far; a table's changes read best row by row.
    cells.sort_by_key(|cell| cell.row);
    for cell in cells {
        out.push(Change::Cell(cell));
    }
}

fn clamp_slot(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
