//! Rebuilding a table from saved state.
//!
//! A save stores each canonical column as the bytes [`CanonDump`](crate::CanonDump)
//! reports (ADR-018). [`TableParts`] is that state, handed back to a table:
//! the derive generates [`Table::restore`](crate::Table::restore), which turns
//! the parts into a table whose canonical state (and so hash) is exactly what
//! was saved. The parts come from files and are untrusted: every mismatch is a
//! [`RestoreError`], never a panic.

use crate::arena::{Arena, ArenaError};
use crate::column::{Cell, Column, MAX_CHUNK_SHIFT, MIN_CHUNK_SHIFT};
use crate::command::ByteReader;

/// Why a table could not be rebuilt from saved parts.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RestoreError(pub String);

impl From<ArenaError> for RestoreError {
    fn from(error: ArenaError) -> Self {
        RestoreError(format!("invalid slot allocator state: {error}"))
    }
}

/// One saved canonical column: its name, chunk size and canonical cell bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnParts {
    /// Column name, as the table declares it (`$generations` and `$links` for the allocator).
    pub name: String,
    /// Rows per chunk the column was saved with.
    pub chunk_rows: u32,
    /// The cells in canonical form, back to back.
    pub cells: Vec<u8>,
}

impl ColumnParts {
    fn shift(&self) -> Result<u32, RestoreError> {
        let shift = self.chunk_rows.trailing_zeros();
        if self.chunk_rows.is_power_of_two() && (MIN_CHUNK_SHIFT..=MAX_CHUNK_SHIFT).contains(&shift)
        {
            Ok(shift)
        } else {
            Err(RestoreError(format!(
                "column `{}`: chunk size {} is not a power of two in range",
                self.name, self.chunk_rows
            )))
        }
    }

    fn decode<T: Cell>(&self) -> Result<Column<T>, RestoreError> {
        let shift = self.shift()?;
        let mut reader = ByteReader::new(&self.cells);
        let mut cells = Vec::new();
        while !reader.is_empty() {
            cells.push(
                T::read_canon(&mut reader)
                    .map_err(|error| RestoreError(format!("column `{}`: {error}", self.name)))?,
            );
        }
        Ok(Column::from_cells(shift, cells))
    }
}

/// The saved state of one table: the slot allocator and the canonical columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableParts {
    /// The allocator's generation column (`$generations`).
    pub generations: ColumnParts,
    /// The allocator's link column (`$links`).
    pub links: ColumnParts,
    /// The allocator's free-list head scalar (`$free_head`).
    pub free_head: u32,
    /// The allocator's live-row count scalar (`$live`).
    pub live: u32,
    /// The canonical columns, in any order.
    pub columns: Vec<ColumnParts>,
}

impl TableParts {
    /// The slot allocator, rebuilt and checked.
    pub fn arena(&self) -> Result<Arena, RestoreError> {
        let generations: Column<u32> = self.generations.decode()?;
        let links: Column<u32> = self.links.decode()?;
        let shift = self.generations.shift()?;
        if self.links.shift()? != shift {
            return Err(RestoreError(
                "the allocator columns have different chunk sizes".into(),
            ));
        }
        Ok(Arena::from_parts(
            shift,
            generations.to_vec(),
            links.to_vec(),
            self.free_head,
            self.live,
        )?)
    }

    /// The canonical column called `name`, decoded as cells of type `T`.
    /// `slots` is the allocator's slot count; the column must have that many rows.
    pub fn column<T: Cell>(&self, name: &str, slots: usize) -> Result<Column<T>, RestoreError> {
        let parts = self
            .columns
            .iter()
            .find(|column| column.name == name)
            .ok_or_else(|| RestoreError(format!("column `{name}` is missing")))?;
        let column = parts.decode::<T>()?;
        if column.len() != slots {
            return Err(RestoreError(format!(
                "column `{name}` has {} rows, the table has {slots} slots",
                column.len()
            )));
        }
        Ok(column)
    }

    /// A column that is not saved (`#[save(skip)]`, `#[derived]`): `slots`
    /// default cells, for the game to recompute.
    pub fn unsaved_column<T: Cell>(&self, slots: usize) -> Column<T> {
        let shift = self
            .generations
            .shift()
            .unwrap_or(crate::DEFAULT_CHUNK_SHIFT);
        Column::from_cells(shift, std::iter::repeat_n(T::default(), slots))
    }
}
