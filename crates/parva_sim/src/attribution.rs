//! Write attribution: who wrote each cell last (a development-mode tool).
//!
//! The simulation changes state only inside a few kinds of stage: a command's
//! `apply`, an event subscriber, the effects one decide system emitted, an
//! exclusive system. With attribution on ([`Sim::set_attribution`](crate::Sim::set_attribution))
//! the tick takes a pointer copy of the world after every stage, and the next
//! stage is compared against it:
//!
//! 1. a table that is the same allocation in both worlds has not been written
//!    and costs one comparison;
//! 2. in a table that is not, a column whose storage is the same allocation is
//!    skipped, and in a column that is not, so is every chunk that is the same
//!    allocation (`Arc::ptr_eq` in effect);
//! 3. only the cells of the remaining chunks are read and compared one by one.
//!
//! A cell written with the value it already held is therefore **not** reported:
//! the attribution is exact to the cell, and it is the same state the hash sees.
//! What attribution does not do is touch the columns' write path: with it off, no
//! snapshot is taken and no comparison runs, and the dirty flags and the hash
//! caches are never involved.
//!
//! The record is the *last* writer of each cell (`(tick, Writer)`), bounded by
//! [`MAX_ATTRIBUTED_CELLS`]. Past the bound new cells are not recorded
//! ([`Sim::attribution_truncated`](crate::Sim::attribution_truncated)); cells
//! already recorded keep being updated. Writes between two stages (nothing in the
//! engine makes any) are attributed to [`Writer::Engine`].
//!
//! Only canonical columns are tracked (the ones a save and the hash see), and the
//! allocator's `$generations` and `$links` columns are columns like any other here:
//! the writer of a row's `$generations` cell is whoever inserted or removed it.
//!
//! None of this lives in the world. A rewind ([`Sim::rewind_to`](crate::Sim::rewind_to))
//! starts the record again from the restored tick
//! ([`Sim::attribution_since`](crate::Sim::attribution_since)).

use std::collections::BTreeMap;

use crate::column::AnyColumn;
use crate::command::Issuer;
use crate::events::EventKind;
use crate::log::CommandSource;
use crate::observe::ShapeCollector;
use crate::reflect::{CellValue, ColumnMeta};
use crate::table::AnyTable;
use crate::visit::TableVisitor;
use crate::world::World;

/// The most cells whose last writer is kept.
pub const MAX_ATTRIBUTED_CELLS: usize = 1 << 20;

/// What wrote a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    /// A command's `apply`.
    Command {
        /// Who issued it.
        issuer: Issuer,
        /// The issuer's sequence number (the position at the boundary for an
        /// internal command).
        seq: u64,
        /// The command's `KIND`.
        kind: &'static str,
        /// The lane it came from.
        source: CommandSource,
    },
    /// The effects one decide system emitted, applied together.
    Effects {
        /// Registration index of the system.
        system: u32,
    },
    /// An exclusive system.
    Exclusive {
        /// Registration index of the system.
        system: u32,
    },
    /// An event subscriber.
    Event {
        /// The event's kind.
        kind: EventKind,
        /// The event's sequence number.
        seq: u64,
        /// Position of the subscriber among those of the kind (from `0`).
        subscriber: u32,
    },
    /// A write that no stage of the tick made.
    Engine,
}

type Rows = BTreeMap<u32, (u64, Writer)>;

/// The attribution state of a simulation. Off until [`Attribution::enable`].
#[derive(Default)]
pub(crate) struct Attribution {
    /// The world as of the end of the last stage; `Some` exactly when on.
    baseline: Option<World>,
    since: u64,
    cells: BTreeMap<&'static str, BTreeMap<&'static str, Rows>>,
    count: usize,
    truncated: bool,
}

impl Attribution {
    pub(crate) fn is_on(&self) -> bool {
        self.baseline.is_some()
    }

    /// Starts tracking from `world`'s state; nothing is attributed before it.
    pub(crate) fn enable(&mut self, world: &World) {
        if self.baseline.is_none() {
            self.baseline = Some(world.clone());
            self.since = world.tick();
        }
    }

    /// Stops tracking and forgets everything.
    pub(crate) fn disable(&mut self) {
        *self = Attribution::default();
    }

    /// Forgets what was recorded and starts again from `world` (after a rewind).
    pub(crate) fn rebase(&mut self, world: &World) {
        if self.is_on() {
            self.disable();
            self.enable(world);
        }
    }

    pub(crate) fn since(&self) -> u64 {
        self.since
    }

    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    pub(crate) fn recorded(&self) -> usize {
        self.count
    }

    pub(crate) fn last_writer(&self, table: &str, row: u32, column: &str) -> Option<(u64, Writer)> {
        self.cells.get(table)?.get(column)?.get(&row).copied()
    }

    /// Attributes everything written since the last mark to `writer`, which
    /// ran in `tick`, and takes the next baseline.
    pub(crate) fn mark(&mut self, world: &World, tick: u64, writer: Writer) {
        let Some(before) = self.baseline.take() else {
            return;
        };
        changed_cells(&before, world, &mut |table, column, row| {
            self.record(table, column, row, tick, writer);
        });
        self.baseline = Some(world.clone());
    }

    fn record(
        &mut self,
        table: &'static str,
        column: &'static str,
        row: u32,
        tick: u64,
        writer: Writer,
    ) {
        let rows = self
            .cells
            .entry(table)
            .or_default()
            .entry(column)
            .or_default();
        if let Some(slot) = rows.get_mut(&row) {
            *slot = (tick, writer);
        } else if self.count >= MAX_ATTRIBUTED_CELLS {
            self.truncated = true;
        } else {
            rows.insert(row, (tick, writer));
            self.count += 1;
        }
    }
}

/// The cells of the chunks that differ, read in one traversal.
struct CellReader<'a> {
    wanted: &'a BTreeMap<&'static str, Vec<(usize, usize)>>,
    cells: BTreeMap<&'static str, BTreeMap<usize, CellValue>>,
}

impl TableVisitor for CellReader<'_> {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let Some(ranges) = self.wanted.get(meta.name) else {
            return;
        };
        let read = self.cells.entry(meta.name).or_default();
        for (start, end) in ranges {
            for row in *start..(*end).min(column.len()) {
                if let Some(value) = column.cell_value(row) {
                    read.insert(row, value);
                }
            }
        }
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

/// Calls `found(table, column, slot)` for every canonical cell whose value
/// differs between `before` and `after`, in table, column and slot order. A
/// slot the second world has and the first lacks counts as written.
fn changed_cells(
    before: &World,
    after: &World,
    found: &mut dyn FnMut(&'static str, &'static str, u32),
) {
    for name in after.table_names() {
        let Some(table) = after.any_table(name) else {
            continue;
        };
        let prior = before.any_table(name);
        if prior.is_some_and(|prior| same_table(prior, table)) {
            continue;
        }
        let mut now = ShapeCollector::default();
        table.visit_dyn(&mut now);
        let mut then = ShapeCollector::default();
        if let Some(prior) = prior {
            prior.visit_dyn(&mut then);
        }

        // Per column, the row ranges whose chunks are not the same allocation.
        let mut wanted: BTreeMap<&'static str, Vec<(usize, usize)>> = BTreeMap::new();
        for column in &now.columns {
            let earlier = then.columns.iter().find(|other| other.name == column.name);
            if earlier.is_some_and(|earlier| earlier.storage == column.storage) {
                continue;
            }
            let rows = column.chunk_rows.max(1);
            let ranges: Vec<(usize, usize)> = match earlier {
                Some(earlier) if earlier.chunk_rows == column.chunk_rows => column
                    .chunks
                    .iter()
                    .enumerate()
                    .filter(|(index, addr)| earlier.chunks.get(*index) != Some(*addr))
                    .map(|(index, _)| (index * rows, ((index + 1) * rows).min(column.len)))
                    .collect(),
                _ => vec![(0, column.len)],
            };
            if !ranges.is_empty() {
                wanted.insert(column.name, ranges);
            }
        }
        if wanted.is_empty() {
            continue;
        }

        let mut read_now = CellReader {
            wanted: &wanted,
            cells: BTreeMap::new(),
        };
        table.visit_dyn(&mut read_now);
        let mut read_then = CellReader {
            wanted: &wanted,
            cells: BTreeMap::new(),
        };
        if let Some(prior) = prior {
            prior.visit_dyn(&mut read_then);
        }

        for column in &now.columns {
            let Some(rows_now) = read_now.cells.get(column.name) else {
                continue;
            };
            let rows_then = read_then.cells.get(column.name);
            for (row, value) in rows_now {
                if rows_then.and_then(|rows| rows.get(row)) != Some(value) {
                    found(name, column.name, u32::try_from(*row).unwrap_or(u32::MAX));
                }
            }
        }
    }
}

/// Whether both handles are the very same table allocation.
fn same_table(a: &dyn AnyTable, b: &dyn AnyTable) -> bool {
    std::ptr::addr_eq(a, b)
}
