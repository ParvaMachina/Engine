//! The `memory` section of `bench` and `inspect`.
//!
//! The counts are [`parva_sim`]'s: what the data takes, per table, index,
//! queue and log. They are reports, not state, and no hash knows them.

use parva_sim::{LogMemory, SimMemory, TableMemory, WorldMemory};
use schemars::JsonSchema;
use serde::Serialize;

/// Memory of one reverse index or pair index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct IndexMemoryOut {
    /// The relation column; `$pair` for a pair table's index.
    pub name: String,
    /// Rows the index lists (a symmetric pair counts once per orientation).
    pub entries: u64,
    /// Bytes.
    pub bytes: u64,
}

/// Memory of one table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TableMemoryOut {
    /// The table.
    pub name: String,
    /// Live rows.
    pub rows: u64,
    /// Bytes of every column, history rings and the slot allocator included.
    pub column_bytes: u64,
    /// Its indexes.
    pub indexes: Vec<IndexMemoryOut>,
}

/// Memory of the scheduled event queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueueMemoryOut {
    /// Events queued.
    pub events: u64,
    /// Bytes.
    pub bytes: u64,
}

/// Memory of the logs of a simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LogMemoryOut {
    /// Records the command log holds.
    pub command_records: u64,
    /// Records its retention limit has dropped.
    pub command_records_dropped: u64,
    /// Bytes of the command log.
    pub command_bytes: u64,
    /// Entries of the tick hash log.
    pub tick_hashes: u64,
    /// Bytes of the tick hash log.
    pub tick_hash_bytes: u64,
}

/// What a state holds in memory: cells, keys, records and payloads, without the
/// allocator's overhead or the slack of the trees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemoryOut {
    /// Bytes of everything below.
    pub total_bytes: u64,
    /// The tables, in name order.
    pub tables: Vec<TableMemoryOut>,
    /// The event queue.
    pub queue: QueueMemoryOut,
    /// The logs; `null` for a save, which holds no simulation.
    pub logs: Option<LogMemoryOut>,
}

fn table_out(table: &TableMemory) -> TableMemoryOut {
    TableMemoryOut {
        name: table.table.to_owned(),
        rows: table.rows,
        column_bytes: table.column_bytes,
        indexes: table
            .indexes
            .iter()
            .map(|index| IndexMemoryOut {
                name: index.name.to_owned(),
                entries: index.entries,
                bytes: index.bytes,
            })
            .collect(),
    }
}

fn logs_out(logs: LogMemory) -> LogMemoryOut {
    LogMemoryOut {
        command_records: logs.command_records,
        command_records_dropped: logs.command_records_dropped,
        command_bytes: logs.command_bytes,
        tick_hashes: logs.tick_hashes,
        tick_hash_bytes: logs.tick_hash_bytes,
    }
}

impl MemoryOut {
    fn new(world: &WorldMemory, logs: Option<LogMemory>, total_bytes: u64) -> MemoryOut {
        MemoryOut {
            total_bytes,
            tables: world.tables.iter().map(table_out).collect(),
            queue: QueueMemoryOut {
                events: world.queue.events,
                bytes: world.queue.bytes,
            },
            logs: logs.map(logs_out),
        }
    }

    /// The memory of a state without a simulation.
    pub(crate) fn of_world(memory: &WorldMemory) -> MemoryOut {
        MemoryOut::new(memory, None, memory.total_bytes())
    }

    /// The memory of a simulation, logs included.
    pub(crate) fn of_sim(memory: &SimMemory) -> MemoryOut {
        MemoryOut::new(&memory.world, Some(memory.logs), memory.total_bytes())
    }

    /// The lines `--format text` prints, each starting with a newline.
    pub(crate) fn text(&self) -> String {
        let mut text = format!("\nmemory: {} byte(s)", self.total_bytes);
        for table in &self.tables {
            text.push_str(&format!(
                "\n  table {}: {} in columns",
                table.name, table.column_bytes
            ));
            for index in &table.indexes {
                text.push_str(&format!(", {} in index {}", index.bytes, index.name));
            }
        }
        text.push_str(&format!(
            "\n  event queue: {} ({} event(s))",
            self.queue.bytes, self.queue.events
        ));
        if let Some(logs) = &self.logs {
            text.push_str(&format!(
                "\n  command log: {} ({} record(s), {} dropped)\n  tick hash log: {} ({} entries)",
                logs.command_bytes,
                logs.command_records,
                logs.command_records_dropped,
                logs.tick_hash_bytes,
                logs.tick_hashes
            ));
        }
        text
    }
}
