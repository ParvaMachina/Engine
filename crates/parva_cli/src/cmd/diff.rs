//! `diff`: what differs between two states, down to the cell.
//!
//! Each file is a save, or a replay played to `--tick`. The two worlds are
//! compared by descending the Merkle tree (table, column, chunk, cell), so the
//! cost follows what changed and not the size of the state. Two states with
//! the same hash have an empty list. Finding differences is the command's
//! result, not a failure: it exits `0` and `identical` says which it was.

use std::path::PathBuf;

use clap::Args;
use parva_sim::{Change, diff};
use schemars::JsonSchema;
use serde::Serialize;

use super::ContentArgs;
use super::cells::CellOut;
use super::state::{Observers, State, StateArgs, StateInfo};
use crate::game::Game;
use crate::output::{CliError, Done, Render};

/// Most differences `--limit` accepts.
pub const MAX_DIFF_LIMIT: u32 = 1_000_000;

/// Arguments of `diff`.
#[derive(Args, Clone, Debug)]
pub struct DiffArgs {
    /// The first save or replay.
    #[arg(value_name = "FILE_A")]
    pub file_a: PathBuf,
    /// The second save or replay.
    #[arg(value_name = "FILE_B")]
    pub file_b: PathBuf,
    /// For replays: the tick to play both to (default: the end of each).
    #[arg(long, value_name = "TICK")]
    pub tick: Option<u64>,
    /// Content layers replays are built from (used for both files).
    #[command(flatten)]
    pub content: ContentArgs,
    /// Play a replay even when it was recorded with other content or another map.
    #[arg(long)]
    pub ignore_identity: bool,
    /// Most differences to list (1 to 1000000).
    #[arg(
        long,
        default_value_t = 1000,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_DIFF_LIMIT))
    )]
    pub limit: u32,
}

/// One difference between the two states.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeOut {
    /// The tick counters differ.
    Tick {
        /// In the first state.
        before: u64,
        /// In the second.
        after: u64,
    },
    /// The scheduled event queues differ.
    Events,
    /// The second state has a table the first lacks.
    TableAdded {
        /// The table.
        table: String,
    },
    /// The first state has a table the second lacks.
    TableRemoved {
        /// The table.
        table: String,
    },
    /// The table has other columns in the two states; its contents are not compared.
    TableReshaped {
        /// The table.
        table: String,
    },
    /// The second state's table has more slots.
    RowsAdded {
        /// The table.
        table: String,
        /// The first slot the first state lacks.
        from_slot: u32,
        /// How many more slots.
        count: u32,
    },
    /// The first state's table has more slots.
    RowsRemoved {
        /// The table.
        table: String,
        /// The first slot the second state lacks.
        from_slot: u32,
        /// How many more slots.
        count: u32,
    },
    /// A column is cut into chunks of another size in the two states.
    ChunkRows {
        /// The table.
        table: String,
        /// The column.
        column: String,
        /// Rows per chunk in the first.
        before: u32,
        /// Rows per chunk in the second.
        after: u32,
    },
    /// A scalar of the state differs (the slot allocator's).
    Scalar {
        /// The table.
        table: String,
        /// The scalar.
        name: String,
        /// In the first.
        before: u64,
        /// In the second.
        after: u64,
    },
    /// A cell differs.
    Cell {
        /// The table.
        table: String,
        /// Slot of the row.
        row: u32,
        /// Generation of the slot, when it is occupied in either state.
        generation: Option<u32>,
        /// The column.
        column: String,
        /// The cell in the first state.
        before: CellOut,
        /// The cell in the second.
        after: CellOut,
    },
}

impl ChangeOut {
    pub(crate) fn of(change: &Change) -> ChangeOut {
        match change {
            Change::Tick { before, after } => ChangeOut::Tick {
                before: *before,
                after: *after,
            },
            Change::Events => ChangeOut::Events,
            Change::TableAdded { table } => ChangeOut::TableAdded {
                table: (*table).to_owned(),
            },
            Change::TableRemoved { table } => ChangeOut::TableRemoved {
                table: (*table).to_owned(),
            },
            Change::TableReshaped { table } => ChangeOut::TableReshaped {
                table: (*table).to_owned(),
            },
            Change::RowsAdded {
                table,
                from_slot,
                count,
            } => ChangeOut::RowsAdded {
                table: (*table).to_owned(),
                from_slot: *from_slot,
                count: *count,
            },
            Change::RowsRemoved {
                table,
                from_slot,
                count,
            } => ChangeOut::RowsRemoved {
                table: (*table).to_owned(),
                from_slot: *from_slot,
                count: *count,
            },
            Change::ChunkRows {
                table,
                column,
                before,
                after,
            } => ChangeOut::ChunkRows {
                table: (*table).to_owned(),
                column: (*column).to_owned(),
                before: *before,
                after: *after,
            },
            Change::Scalar {
                table,
                name,
                before,
                after,
            } => ChangeOut::Scalar {
                table: (*table).to_owned(),
                name: (*name).to_owned(),
                before: *before,
                after: *after,
            },
            Change::Cell(cell) => ChangeOut::Cell {
                table: cell.table.to_owned(),
                row: cell.row,
                generation: cell.generation,
                column: cell.column.to_owned(),
                before: CellOut::of(&cell.before),
                after: CellOut::of(&cell.after),
            },
        }
    }

    /// One line, for text output.
    pub(crate) fn text(&self) -> String {
        match self {
            ChangeOut::Tick { before, after } => format!("tick: {before} -> {after}"),
            ChangeOut::Events => "the event queues differ".to_owned(),
            ChangeOut::TableAdded { table } => format!("table {table} only in the second"),
            ChangeOut::TableRemoved { table } => format!("table {table} only in the first"),
            ChangeOut::TableReshaped { table } => {
                format!("table {table} has other columns in the two")
            }
            ChangeOut::RowsAdded {
                table,
                from_slot,
                count,
            } => {
                format!("table {table}: {count} slot(s) more in the second, from slot {from_slot}")
            }
            ChangeOut::RowsRemoved {
                table,
                from_slot,
                count,
            } => format!("table {table}: {count} slot(s) more in the first, from slot {from_slot}"),
            ChangeOut::ChunkRows {
                table,
                column,
                before,
                after,
            } => format!("{table}.{column}: {before} rows per chunk -> {after}"),
            ChangeOut::Scalar {
                table,
                name,
                before,
                after,
            } => format!("{table} {name}: {before} -> {after}"),
            ChangeOut::Cell {
                table,
                row,
                column,
                before,
                after,
                ..
            } => format!(
                "{table}[{row}].{column}: {} -> {}",
                before.text(),
                after.text()
            ),
        }
    }
}

/// Result of `diff`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DiffResult {
    /// The first state.
    pub a: StateInfo,
    /// The second state.
    pub b: StateInfo,
    /// Whether the states are the same (an empty `changes`).
    pub identical: bool,
    /// The differences: tables in name order, and inside a table cells in slot order.
    pub changes: Vec<ChangeOut>,
    /// Whether there are more differences than `--limit` listed.
    pub truncated: bool,
}

impl Render for DiffResult {
    fn text(&self) -> String {
        if self.identical {
            return format!(
                "{} and {} are the same state at tick {} (hash {})",
                self.a.file, self.b.file, self.a.tick, self.a.hash
            );
        }
        let mut text = format!(
            "{} (tick {}, {}) and {} (tick {}, {}) differ:",
            self.a.file, self.a.tick, self.a.hash, self.b.file, self.b.tick, self.b.hash
        );
        for change in &self.changes {
            text.push_str("\n  ");
            text.push_str(&change.text());
        }
        if self.truncated {
            text.push_str("\n  ... more differences than the limit");
        }
        text
    }
}

/// Runs `diff`.
pub fn run(game: &dyn Game, args: &DiffArgs) -> Done<DiffResult> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &DiffArgs) -> Result<DiffResult, CliError> {
    let side = |file: &PathBuf| StateArgs {
        file: file.clone(),
        tick: args.tick,
        content: args.content.clone(),
        ignore_identity: args.ignore_identity,
    };
    let a = State::load(game, &side(&args.file_a), Observers::default())?;
    let b = State::load(game, &side(&args.file_b), Observers::default())?;
    let found = diff(a.world(), b.world(), args.limit);
    Ok(DiffResult {
        a: a.info(),
        b: b.info(),
        identical: found.is_empty(),
        changes: found.changes.iter().map(ChangeOut::of).collect(),
        truncated: found.truncated,
    })
}
