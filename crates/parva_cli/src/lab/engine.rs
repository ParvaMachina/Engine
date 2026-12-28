//! The `engine` table: what the engine counted of a simulation
//! ([`Sim::counters`]), summed over its systems into one row that
//! `query --table engine` and the metrics of a laboratory read like any other
//! table.
//!
//! It is no table of the game's world: it is made when it is asked for and is
//! in neither the hash nor a save. A game that has a table of this name keeps
//! its own, and the counters are then not reachable under it.

use parva_sim::{Sim, World};

use crate::codes;
use crate::output::CliError;

/// The name of the table.
pub(crate) const TABLE: &str = "engine";

/// What the engine counted since the simulation was built or rewound.
#[derive(parva_sim::Table)]
#[table(name = "engine", id = EngineId, kind = Static)]
pub(crate) struct Engine {
    /// Runs of the rows of the row systems (`SystemSpec::decide_each`), failed
    /// ones included. Runs of other systems are not counted.
    pub(crate) decisions: u64,
    /// Commands the systems asked for and queued.
    pub(crate) commands: u64,
    /// Commands of the systems refused at a tick boundary. A command that was
    /// waiting in a loaded state counts here but not in `commands`.
    pub(crate) rejected: u64,
    /// Row runs cut short, by their work budget or by a limit on their commands
    /// or orders; the two are not told apart.
    pub(crate) truncated: u64,
    /// Row runs that returned an error or panicked, whose output was dropped.
    pub(crate) row_errors: u64,
}

/// Whether `name` means this table where the game's state is `world`.
pub(crate) fn is_meant(world: &World, name: &str) -> bool {
    name == TABLE && world.any_table(TABLE).is_none()
}

/// A world that holds only the `engine` table of `sim`, at the tick of `sim`.
///
/// # Errors
///
/// `internal` when the table cannot be made.
pub(crate) fn world(sim: &Sim) -> Result<World, CliError> {
    let mut row = Engine {
        decisions: 0,
        commands: 0,
        rejected: 0,
        truncated: 0,
        row_errors: 0,
    };
    let counters = sim.counters();
    for system in sim.systems().iter() {
        let Some(counted) = usize::try_from(system.id())
            .ok()
            .and_then(|id| counters.get(id))
        else {
            continue;
        };
        if system.row_table().is_some() {
            row.decisions = row.decisions.saturating_add(counted.decisions);
        }
        row.commands = row.commands.saturating_add(counted.commands);
        row.rejected = row.rejected.saturating_add(counted.rejected);
        row.truncated = row.truncated.saturating_add(counted.truncated);
        row.row_errors = row.row_errors.saturating_add(counted.row_errors);
    }
    let failed = |problem: String| {
        CliError::new(
            codes::INTERNAL,
            format!("the `{TABLE}` table cannot be made: {problem}"),
        )
    };
    let mut table = EngineTable::new();
    table
        .insert(row)
        .ok_or_else(|| failed("it takes no row".to_owned()))?;
    let mut world = World::new();
    world
        .insert(table)
        .map_err(|error| failed(error.to_string()))?;
    world.set_tick(sim.tick());
    Ok(world)
}
