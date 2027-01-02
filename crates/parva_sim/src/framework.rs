//! Wiring of the process framework: the engine tables and handlers a game adds
//! to use durations, cooldowns, groups and template origins.
//!
//! None of it is added on its own: a game that never starts a process pays for
//! no table. The game calls [`add_framework_tables`] when it builds its world and
//! [`register_processes`] when it builds its simulation.
//!
//! The balance books ([`ledger`](crate::ledger)) and the
//! [`contribution`](crate::contribution) table have their own `add_tables`.

use crate::EventKind;
use crate::events::EventHandler;
use crate::group::{GroupMemberTable, GroupTable};
use crate::process::{
    CooldownTable, ProcessTable, completed_layout, done_layout, on_process_completed,
    on_process_done,
};
use crate::system::Access;
use crate::tag::RowRefColumn;
use crate::template::TemplateOriginTable;
use crate::tick::{SimBuilder, SimError};
use crate::world::{World, WorldError};

/// Adds the engine's framework tables to `world`: `process`, `cooldown`, `group`,
/// `group_member` and `template_origin`.
///
/// # Errors
///
/// [`WorldError`] when one is already there, or when a table of the game has the
/// same [`TableTag`](crate::TableTag) as one of them.
pub fn add_framework_tables(world: &mut World) -> Result<(), WorldError> {
    world.insert(ProcessTable::new())?;
    world.insert(CooldownTable::new())?;
    world.insert(GroupTable::new())?;
    world.insert(GroupMemberTable::new())?;
    world.insert(TemplateOriginTable::new())?;
    Ok(())
}

/// Registers what [`ApplyCtx::start_process`](crate::ApplyCtx::start_process)
/// needs: the handler of [`EventKind::PROCESS_DONE`] and a first subscriber of
/// [`EventKind::PROCESS_COMPLETED`] that raises the `process.completed`
/// notification. A game adds its own subscribers of the completion with
/// [`SimBuilder::subscribe`].
///
/// # Errors
///
/// [`SimError`] when either kind is already taken.
pub fn register_processes(builder: &mut SimBuilder) -> Result<(), SimError> {
    builder
        .add_event_handler(
            EventHandler::new(
                EventKind::PROCESS_DONE,
                "engine.process_done",
                Access::new().write::<ProcessTable>(),
                on_process_done,
            )
            .with_payload(done_layout()),
        )?
        .subscribe(
            EventHandler::new(
                EventKind::PROCESS_COMPLETED,
                "engine.process_completed",
                Access::new(),
                on_process_completed,
            )
            .with_payload(completed_layout()),
        )?;
    Ok(())
}

/// Every column of the framework tables that holds a row reference, for a save to
/// rewrite when rows move: `process.owner`, `cooldown.owner`,
/// `group_member.member`, `template_origin.owner` and `contribution.subject`, in
/// that order. **The one entry point to these declarations**, and complete: no
/// other framework column holds a row (`group_member.group` is an ordinary
/// `#[relation]`, which a save rewrites like any other; the `PROCESS_DONE`
/// payload is declared with its event).
///
/// Each says which table and column, whether the column is a pair key, and where
/// the tag that names the referenced table is ([`TagSource`](crate::TagSource));
/// [`RowRefColumn::remap_row`] holds the rewriting contract.
///
/// The declarations are a pure function of the engine's own tables: not state,
/// not in the hash or a save, and the same whatever the game registers. They are
/// **not** on [`EventHandlers::row_columns`](crate::EventHandlers::row_columns)
/// (that channel is for [`RowColumn`](crate::RowColumn)s, which name a table
/// through a content index).
pub fn row_ref_columns() -> Vec<RowRefColumn> {
    crate::process::row_ref_columns()
        .into_iter()
        .chain(crate::group::row_ref_columns())
        .chain(crate::template::row_ref_columns())
        .chain(crate::contribution::row_ref_columns())
        .collect()
}
