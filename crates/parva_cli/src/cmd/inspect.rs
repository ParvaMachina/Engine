//! `inspect`: what a world is made of.
//!
//! Prints the tables of a save, or of a replay played to a tick, with their
//! columns (type, relation, history), their rows and their hashes; the
//! resources the world carries; the events waiting in the queue; the memory the
//! tables, indexes, queue and logs take; and, for a replay, the systems that
//! run. It reads through reflection, so it describes
//! any game without knowing it.

use clap::Args;
use parva_sim::{AnyTable, HistoryMeta, TableKind, World};
use schemars::JsonSchema;
use serde::Serialize;

use super::memory::MemoryOut;
use super::state::{Observers, State, StateArgs, StateInfo};
use super::{hash, hex32};
use crate::codes;
use crate::game::Game;
use crate::output::{CliError, Done, Render};

/// Arguments of `inspect`.
#[derive(Args, Clone, Debug)]
pub struct InspectArgs {
    /// The state to look at.
    #[command(flatten)]
    pub state: StateArgs,
    /// Describe only this table.
    #[arg(long, value_name = "NAME")]
    pub table: Option<String>,
}

/// A history ring next to a column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct HistoryInfo {
    /// The column that is sampled.
    pub source: String,
    /// Samples the ring keeps.
    pub len: u32,
    /// `daily`, `monthly` or `yearly`.
    pub every: String,
}

/// A column of a table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ColumnInfo {
    /// The column.
    pub name: String,
    /// The type of its cells.
    pub ty: String,
    /// The table a relation column points at.
    pub relation: Option<String>,
    /// Whether it is part of the hashed, saved state.
    pub canonical: bool,
    /// Whether it is recomputed from other state.
    pub derived: bool,
    /// Set for the ring a `#[history]` column keeps.
    pub history: Option<HistoryInfo>,
    /// Rows per chunk of the column (what `bisect` reports chunk row ranges in).
    pub chunk_rows: Option<u32>,
    /// Chunks the column is cut into.
    pub chunks: Option<u32>,
}

/// The key of a pair table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PairInfo {
    /// The first key column.
    pub first: String,
    /// The second key column.
    pub second: String,
    /// Whether `(a, b)` and `(b, a)` are one pair.
    pub symmetric: bool,
}

/// A table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TableInfo {
    /// The table.
    pub name: String,
    /// `static`, `dynamic` or `pair`.
    pub kind: String,
    /// The generated id type.
    pub id_type: String,
    /// Live rows.
    pub rows: u64,
    /// Table hash.
    pub hash: String,
    /// The key, for a pair table.
    pub pair: Option<PairInfo>,
    /// The columns, in declaration order.
    pub columns: Vec<ColumnInfo>,
}

/// A resource of the world.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ResourceInfo {
    /// The resource.
    pub name: String,
    /// Its fingerprint (hex).
    pub fingerprint: String,
}

/// A system of the simulation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SystemInfo {
    /// Registration index.
    pub id: u32,
    /// The system.
    pub name: String,
    /// `decide` or `exclusive`.
    pub phase: String,
    /// The tables it reads.
    pub reads: Vec<String>,
    /// The tables it writes.
    pub writes: Vec<String>,
}

/// Result of `inspect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct InspectResult {
    /// What was looked at.
    pub state: StateInfo,
    /// The tables, in name order.
    pub tables: Vec<TableInfo>,
    /// The resources, in name order.
    pub resources: Vec<ResourceInfo>,
    /// Events waiting in the queue.
    pub events_queued: u64,
    /// The systems, in registration order; absent for a save (it holds no simulation).
    pub systems: Option<Vec<SystemInfo>>,
    /// The memory of the whole world (`--table` does not narrow it) and, for a
    /// replay, of the logs of the ticks played.
    pub memory: MemoryOut,
}

impl Render for InspectResult {
    fn text(&self) -> String {
        let mut text = format!(
            "{} ({}) at tick {}{}, hash {}",
            self.state.file,
            self.state.kind,
            self.state.tick,
            self.state
                .date
                .as_ref()
                .map_or(String::new(), |date| format!(" ({date})")),
            self.state.hash
        );
        for table in &self.tables {
            text.push_str(&format!(
                "\ntable {} ({}, {} row(s), hash {})",
                table.name, table.kind, table.rows, table.hash
            ));
            for column in &table.columns {
                text.push_str(&format!("\n  {}: {}", column.name, column.ty));
                if let Some(target) = &column.relation {
                    text.push_str(&format!(" -> {target}"));
                }
                if let Some(history) = &column.history {
                    text.push_str(&format!(
                        " (last {} {} value(s) of {})",
                        history.len, history.every, history.source
                    ));
                }
                if !column.canonical {
                    text.push_str(if column.derived {
                        " [derived]"
                    } else {
                        " [not saved]"
                    });
                }
            }
        }
        for resource in &self.resources {
            text.push_str(&format!(
                "\nresource {} {}",
                resource.name, resource.fingerprint
            ));
        }
        text.push_str(&format!("\n{} event(s) queued", self.events_queued));
        text.push_str(&self.memory.text());
        for system in self.systems.iter().flatten() {
            text.push_str(&format!(
                "\nsystem {} {} ({}): reads [{}], writes [{}]",
                system.id,
                system.name,
                system.phase,
                system.reads.join(", "),
                system.writes.join(", ")
            ));
        }
        text
    }
}

fn kind_name(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Static => "static",
        TableKind::Dynamic => "dynamic",
        TableKind::Pair => "pair",
    }
}

fn history_of(histories: &[HistoryMeta], column: &str) -> Option<HistoryInfo> {
    histories
        .iter()
        .find(|history| history.column == column)
        .map(|history| HistoryInfo {
            source: history.source.to_owned(),
            len: history.len,
            every: format!("{:?}", history.every).to_lowercase(),
        })
}

fn table_info(table: &dyn AnyTable) -> TableInfo {
    let meta = table.meta();
    TableInfo {
        name: meta.name.to_owned(),
        kind: kind_name(meta.kind).to_owned(),
        id_type: meta.id_type.to_owned(),
        rows: table.live_rows() as u64,
        hash: hash(table.state_hash(false)),
        pair: meta.pair.map(|pair| PairInfo {
            first: pair.first.to_owned(),
            second: pair.second.to_owned(),
            symmetric: pair.symmetric,
        }),
        columns: meta
            .columns
            .iter()
            .map(|column| {
                let cells = table.column_by_name(column.name);
                ColumnInfo {
                    name: column.name.to_owned(),
                    ty: column.ty.to_owned(),
                    relation: column.relation.map(str::to_owned),
                    canonical: column.canonical,
                    derived: column.derived,
                    history: history_of(meta.histories, column.name),
                    chunk_rows: cells
                        .map(|cells| u32::try_from(cells.chunk_rows()).unwrap_or(u32::MAX)),
                    chunks: cells
                        .map(|cells| u32::try_from(cells.chunk_count()).unwrap_or(u32::MAX)),
                }
            })
            .collect(),
    }
}

/// The tables of `world`, or just `only`.
fn tables_of(world: &World, only: Option<&str>) -> Result<Vec<TableInfo>, CliError> {
    let mut tables = Vec::new();
    for name in world.table_names() {
        if only.is_some_and(|only| only != name) {
            continue;
        }
        if let Some(table) = world.any_table(name) {
            tables.push(table_info(table));
        }
    }
    if let Some(only) = only
        && tables.is_empty()
    {
        let known: Vec<&str> = world.table_names().collect();
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!("unknown table `{only}`; the world has {}", known.join(", ")),
        )
        .with_details(serde_json::json!({ "table": only, "tables": known })));
    }
    Ok(tables)
}

/// Runs `inspect`.
pub fn run(game: &dyn Game, args: &InspectArgs) -> Done<InspectResult> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &InspectArgs) -> Result<InspectResult, CliError> {
    let state = State::load(game, &args.state, Observers::default())?;
    let world = state.world();
    Ok(InspectResult {
        state: state.info(),
        tables: tables_of(world, args.table.as_deref())?,
        resources: world
            .resource_fingerprints()
            .into_iter()
            .map(|(name, fingerprint)| ResourceInfo {
                name: name.to_owned(),
                fingerprint: hex32(&fingerprint),
            })
            .collect(),
        events_queued: world.events().len() as u64,
        systems: state.sim().map(|sim| {
            sim.systems()
                .iter()
                .map(|system| SystemInfo {
                    id: system.id(),
                    name: system.name().to_owned(),
                    phase: format!("{:?}", system.phase()).to_lowercase(),
                    reads: system
                        .access()
                        .reads()
                        .iter()
                        .map(|t| (*t).to_owned())
                        .collect(),
                    writes: system
                        .access()
                        .writes()
                        .iter()
                        .map(|t| (*t).to_owned())
                        .collect(),
                })
                .collect()
        }),
        memory: match state.sim() {
            Some(sim) => MemoryOut::of_sim(&sim.memory()),
            None => MemoryOut::of_world(&world.memory()),
        },
    })
}
