//! Durations, cooldowns and progression (ADR-007, ADR-011).
//!
//! Anything in a game that takes time (a building going up, a research, a
//! march) or that cannot be done again for a while (a spell, a diplomatic
//! gesture) is one of two things here, kept in engine tables so every game
//! shares them and the explain tree can answer "when, and why".
//!
//! **Processes.** A row of the `process` table is a piece of work: an owner row
//! of any table ([`TaggedRow`]), a game-defined `kind`, how much is `target`ed,
//! how much `progress` was made as of `updated`, and how fast it grows per tick
//! (`rate`). Progress is **lazy**: nothing walks the processes each tick.
//!
//! ```text
//! progress(now) = progress + rate * (now - updated)        (never past the target)
//! due           = updated + ceil((target - progress) / rate)
//! ```
//!
//! The completion is a scheduled event ([`EventKind::PROCESS_DONE`]) set for
//! `due`, so the cost is proportional to the changes, not to the processes.
//! When the rate changes ([`ApplyCtx::set_rate`]) the progress made so far is
//! settled, the old event is cancelled and a new one is planned. A rate of zero
//! pauses the process: it has no event and no end.
//!
//! When the event fires the row is removed and [`EventKind::PROCESS_COMPLETED`]
//! is published, with a [`Completed`] payload: that is what a game subscribes to
//! to apply the result. [`register_processes`](crate::framework::register_processes)
//! adds the done handler and a subscriber that raises the `process.completed`
//! notification, so the kind always has someone to run.
//!
//! **Cooldowns.** A row of the `cooldown` pair table says that `key` of an owner
//! row is not ready before tick `ready`. A command checks it with
//! [`check_cooldown`] (so a refusal is a [`Denial`] with the reason) and starts
//! it with [`ApplyCtx::start_cooldown`]. A row that has expired is the same as
//! no row; [`cooldown_sweep`] removes them.
//!
//! The two kinds of event this module owns sit at the top of the engine's
//! range, next to the ones of [`bus`](crate::bus).

use parva_det::{CanonWriter, Fx};

use crate::Table;
use crate::command::{ByteReader, DecodeError, Denial, DenialValue};
use crate::effect::ApplyCtx;
use crate::events::{EventHandle, EventKind};
use crate::id::RowId;
use crate::notify::Notification;
use crate::payload::{FieldKind, KeyHalf, PayloadLayout, RowTable};
use crate::schedule::Schedule;
use crate::system::{Access, SystemError, SystemSpec};
use crate::tag::{RawRef, RowRefColumn, TableTag, TagSource, TaggedRow};
use crate::world::Snapshot;

impl EventKind {
    /// A process reached its due tick (the engine kind [`ApplyCtx::start_process`]
    /// schedules). The payload is a [`DonePayload`].
    pub const PROCESS_DONE: EventKind = EventKind(u32::MAX - 5);
    /// A process completed (published by the handler of
    /// [`PROCESS_DONE`](EventKind::PROCESS_DONE)). The payload is a [`Completed`].
    pub const PROCESS_COMPLETED: EventKind = EventKind(u32::MAX - 6);
}

/// The `due` of a process that has no completion event queued (paused, or
/// already done).
pub const NO_DUE: u64 = u64::MAX;

/// A piece of work in progress: a row of the `process` table.
#[derive(Table)]
#[table(name = "process", id = ProcessId, kind = Dynamic)]
pub struct Process {
    /// Tag of the table the owner row belongs to ([`TableTag`]).
    pub owner_table: u32,
    /// The owner row (packed raw id).
    pub owner: u64,
    /// What kind of work it is (the game's number; a content index when the
    /// game defines its processes in content).
    pub kind: u32,
    /// The tick it started at.
    pub started: u64,
    /// The progress made as of `updated`.
    pub progress: Fx,
    /// Progress gained per tick; never negative. Zero pauses the process.
    pub rate: Fx,
    /// The tick `progress` is as of.
    pub updated: u64,
    /// The progress at which it completes.
    pub target: Fx,
    /// The tick the completion event is due at, or [`NO_DUE`].
    pub due: u64,
    /// Sequence number of that event (with `due` and the row's id, its handle).
    pub due_seq: u64,
    /// How many times the completion was planned: an event of an older plan is
    /// ignored when it fires.
    pub plan: u32,
}

/// What [`ApplyCtx::start_process`] needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessSpec {
    /// The row the work is for.
    pub owner: TaggedRow,
    /// The game's kind of work.
    pub kind: u32,
    /// The progress that completes it.
    pub target: Fx,
    /// Progress gained per tick (not negative).
    pub rate: Fx,
    /// Progress already made.
    pub progress: Fx,
}

impl ProcessSpec {
    /// A process of `kind` for `owner` that has made no progress yet.
    pub fn new(owner: TaggedRow, kind: u32, target: Fx, rate: Fx) -> ProcessSpec {
        ProcessSpec {
            owner,
            kind,
            target,
            rate,
            progress: Fx::ZERO,
        }
    }
}

/// A process as the explain tree and the UI show it, as of a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    /// The row.
    pub id: ProcessId,
    /// Whose it is.
    pub owner: TaggedRow,
    /// The game's kind of work.
    pub kind: u32,
    /// The tick it started at.
    pub started: u64,
    /// The progress made as of the tick asked about.
    pub progress: Fx,
    /// The progress that completes it.
    pub target: Fx,
    /// Progress gained per tick.
    pub rate: Fx,
    /// The tick it completes at; `None` when it is paused.
    pub due: Option<u64>,
}

/// The tick a process with this state completes at: `None` when it never will
/// (it is paused short of its target).
fn due_tick(progress: Fx, target: Fx, rate: Fx, updated: u64) -> Option<u64> {
    let remaining = i128::from(target.raw()) - i128::from(progress.raw());
    if remaining <= 0 {
        return Some(updated);
    }
    let rate = i128::from(rate.raw());
    if rate <= 0 {
        return None;
    }
    let ticks = (remaining + rate - 1) / rate;
    let ticks = u64::try_from(ticks).unwrap_or(u64::MAX);
    Some(updated.saturating_add(ticks))
}

/// The progress of a process at `now`: what it made up to `updated`, plus
/// `rate` per tick since, never past the target.
fn progress_at(row: &Process, now: u64) -> Fx {
    let elapsed = i128::from(now.saturating_sub(row.updated));
    let gained = i128::from(row.rate.raw()).saturating_mul(elapsed);
    let total = i128::from(row.progress.raw()).saturating_add(gained);
    let capped = total.min(i128::from(row.target.raw()));
    Fx::from_raw(i64::try_from(capped).unwrap_or(i64::MIN))
}

/// The id a raw packed value names.
pub fn process_id(raw: u64) -> ProcessId {
    let index = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    let generation = u32::try_from(raw >> 32).unwrap_or(u32::MAX);
    ProcessId::new(index, generation)
}

impl ProcessTable {
    /// The progress of `id` at `now`.
    pub fn progress_at(&self, id: ProcessId, now: u64) -> Option<Fx> {
        Some(progress_at(&self.get(id)?, now))
    }

    /// The tick `id` completes at; `None` when it is paused or not there.
    pub fn due_tick(&self, id: ProcessId) -> Option<u64> {
        match self.get_due(id)? {
            NO_DUE => None,
            due => Some(due),
        }
    }

    /// `id` as of `now`: what the explain tree and the UI show.
    pub fn info(&self, id: ProcessId, now: u64) -> Option<ProcessInfo> {
        let row = self.get(id)?;
        let due = (row.due != NO_DUE).then_some(row.due);
        Some(ProcessInfo {
            id,
            owner: TaggedRow::new(TableTag(row.owner_table), row.owner),
            kind: row.kind,
            started: row.started,
            progress: progress_at(&row, now),
            target: row.target,
            rate: row.rate,
            due,
        })
    }

    /// Every process of `owner`, in slot order. A scan: the table holds the
    /// work in progress, which is small next to the rows that own it.
    pub fn of_owner(&self, owner: TaggedRow) -> Vec<ProcessId> {
        self.ids()
            .filter(|id| {
                self.get_owner(*id) == Some(owner.raw)
                    && self.get_owner_table(*id) == Some(owner.table.0)
            })
            .collect()
    }

    fn handle_of(&self, id: ProcessId) -> Option<EventHandle> {
        let row = self.get(id)?;
        (row.due != NO_DUE).then_some(EventHandle {
            tick: row.due,
            order_key: id.to_raw(),
            seq: row.due_seq,
        })
    }
}

/// The access a system or handler that starts, speeds up or cancels processes
/// declares: the `process` table, and the right to cancel the completion event.
/// Add the tables it touches besides.
pub fn process_access() -> Access {
    Access::new()
        .write::<ProcessTable>()
        .events(&[EventKind::PROCESS_DONE])
}

/// Payload of [`EventKind::PROCESS_DONE`]: the process and the plan the event
/// belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DonePayload {
    /// The process (packed raw id; also the event's order key).
    pub process: u64,
    /// The plan number ([`Process::plan`]).
    pub plan: u32,
}

impl DonePayload {
    /// The bytes of the payload.
    pub fn encode(self) -> Vec<u8> {
        let mut out = CanonWriter::new_vec();
        out.write_u64(self.process).write_u32(self.plan);
        out.into_inner()
    }

    /// Reads a payload written by [`DonePayload::encode`].
    ///
    /// # Errors
    ///
    /// [`DecodeError`] for a short or long payload.
    pub fn decode(payload: &[u8]) -> Result<DonePayload, DecodeError> {
        let mut input = ByteReader::new(payload);
        let done = DonePayload {
            process: input.read_u64()?,
            plan: input.read_u32()?,
        };
        if !input.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(done)
    }
}

/// The layout of [`EventKind::PROCESS_DONE`]: a `process` row, which is also the
/// order key, and the plan number.
pub fn done_layout() -> PayloadLayout {
    PayloadLayout::plain(vec![
        FieldKind::RowRaw(RowTable::Fixed("process")),
        FieldKind::U32,
    ])
    .with_order_key(KeyHalf::Plain, KeyHalf::Row("process"))
}

/// Payload of [`EventKind::PROCESS_COMPLETED`]: what the removed process was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completed {
    /// The game's kind of work.
    pub kind: u32,
    /// Whose it was.
    pub owner: TaggedRow,
    /// The row it had (it is gone by now).
    pub process: u64,
    /// The tick it started at.
    pub started: u64,
}

impl Completed {
    /// The bytes of the payload.
    pub fn encode(self) -> Vec<u8> {
        let mut out = CanonWriter::new_vec();
        out.write_u32(self.kind)
            .write_u32(self.owner.table.0)
            .write_u64(self.owner.raw)
            .write_u64(self.process)
            .write_u64(self.started);
        out.into_inner()
    }

    /// Reads a payload written by [`Completed::encode`].
    ///
    /// # Errors
    ///
    /// [`DecodeError`] for a short or long payload.
    pub fn decode(payload: &[u8]) -> Result<Completed, DecodeError> {
        let mut input = ByteReader::new(payload);
        let completed = Completed {
            kind: input.read_u32()?,
            owner: TaggedRow::new(TableTag(input.read_u32()?), input.read_u64()?),
            process: input.read_u64()?,
            started: input.read_u64()?,
        };
        if !input.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(completed)
    }
}

/// The layout of [`EventKind::PROCESS_COMPLETED`].
///
/// The payload names the owner row, but it is declared plain: the event is
/// published by the handler of [`EventKind::PROCESS_DONE`] for the tick that is
/// running, so it is drained inside that tick and never sits in a queue a save
/// could take.
pub fn completed_layout() -> PayloadLayout {
    PayloadLayout::plain(vec![
        FieldKind::U32,
        FieldKind::U32,
        FieldKind::U64,
        FieldKind::U64,
        FieldKind::U64,
    ])
}

/// The handler of [`EventKind::PROCESS_DONE`]: removes the finished process and
/// publishes [`EventKind::PROCESS_COMPLETED`].
pub fn on_process_done(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let done = DonePayload::decode(payload)
        .map_err(|source| SystemError::Failed(format!("process done event: {source}")))?;
    let id = process_id(done.process);
    let Some(row) = ctx.table::<ProcessTable>()?.get(id) else {
        // Cancelled in the meantime.
        return Ok(());
    };
    if row.plan != done.plan || row.due == NO_DUE {
        // An event of a plan that was replaced, or of a process that was paused.
        return Ok(());
    }
    ctx.table_mut::<ProcessTable>()?.remove(id);
    ctx.publish(
        EventKind::PROCESS_COMPLETED,
        done.process,
        Completed {
            kind: row.kind,
            owner: TaggedRow::new(TableTag(row.owner_table), row.owner),
            process: done.process,
            started: row.started,
        }
        .encode(),
    )?;
    Ok(())
}

/// The subscriber of [`EventKind::PROCESS_COMPLETED`] the engine registers: it
/// raises the `process.completed` notification.
pub fn on_process_completed(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let completed = Completed::decode(payload)
        .map_err(|source| SystemError::Failed(format!("process completed event: {source}")))?;
    ctx.notify(
        Notification::new("process.completed")
            .param("kind", DenialValue::Int(i64::from(completed.kind)))
            .param("owner", DenialValue::Id(completed.owner.raw)),
    );
    Ok(())
}

fn failed(message: &str) -> SystemError {
    SystemError::Failed(message.to_owned())
}

impl ApplyCtx<'_> {
    /// Starts a process and plans its completion.
    ///
    /// # Errors
    ///
    /// The caller must declare the `process` table for writing
    /// ([`process_access`]), the engine's event handlers must be registered
    /// ([`register_processes`](crate::framework::register_processes)), and the
    /// spec must name an owner and a rate that is not negative.
    pub fn start_process(&mut self, spec: ProcessSpec) -> Result<ProcessId, SystemError> {
        if spec.owner.is_none() {
            return Err(failed("a process needs an owner row"));
        }
        if spec.rate.raw() < 0 {
            return Err(failed("a process rate cannot be negative"));
        }
        let now = self.tick();
        let id = self
            .table_mut::<ProcessTable>()?
            .insert(Process {
                owner_table: spec.owner.table.0,
                owner: spec.owner.raw,
                kind: spec.kind,
                started: now,
                progress: spec.progress,
                rate: spec.rate,
                updated: now,
                target: spec.target,
                due: NO_DUE,
                due_seq: 0,
                plan: 0,
            })
            .ok_or_else(|| failed("the process table is full"))?;
        plan_completion(self, id)?;
        Ok(id)
    }

    /// Changes how fast a process grows, from now on. The progress made so far
    /// is kept; the completion is planned again (or dropped, for a rate of
    /// zero). `Ok(false)` when the process is gone.
    ///
    /// # Errors
    ///
    /// A negative rate; the caller must declare [`process_access`] (the right to
    /// cancel [`EventKind::PROCESS_DONE`] included).
    pub fn set_rate(&mut self, id: ProcessId, rate: Fx) -> Result<bool, SystemError> {
        if rate.raw() < 0 {
            return Err(failed("a process rate cannot be negative"));
        }
        let now = self.tick();
        let table = self.table_mut::<ProcessTable>()?;
        let Some(row) = table.get(id) else {
            return Ok(false);
        };
        table.set_progress(id, progress_at(&row, now));
        table.set_updated(id, now);
        table.set_rate(id, rate);
        plan_completion(self, id)?;
        Ok(true)
    }

    /// Stops a process without completing it: its completion event is
    /// cancelled and the row removed. `Ok(false)` when it is gone.
    ///
    /// # Errors
    ///
    /// The caller must declare [`process_access`].
    pub fn cancel_process(&mut self, id: ProcessId) -> Result<bool, SystemError> {
        let handle = self.table::<ProcessTable>()?.handle_of(id);
        if let Some(handle) = handle {
            self.cancel_event(handle)?;
        }
        Ok(self.table_mut::<ProcessTable>()?.remove(id).is_some())
    }

    /// Whether `key` of `owner` is ready: it was never started, or its cooldown
    /// has run out.
    ///
    /// # Errors
    ///
    /// The caller must declare the `cooldown` table.
    pub fn cooldown_ready(&self, owner: TaggedRow, key: u32) -> Result<bool, SystemError> {
        Ok(self
            .table::<CooldownTable>()?
            .is_ready(owner, key, self.tick()))
    }

    /// Starts the cooldown of `key` for `owner`: not ready for `ticks` ticks from
    /// now. An earlier cooldown of the same key is replaced.
    ///
    /// `key` is stored as given and a save does not rewrite it: it must be a number
    /// that means the same in every version of the game (a fixed code of the game),
    /// **not an index into content**, which moves when content is reordered and
    /// would hand one spell another's cooldown.
    ///
    /// # Errors
    ///
    /// The caller must declare the `cooldown` table for writing. `key` cannot be
    /// `u32::MAX` and the owner must be a row.
    pub fn start_cooldown(
        &mut self,
        owner: TaggedRow,
        key: u32,
        ticks: u64,
    ) -> Result<(), SystemError> {
        if owner.is_none() || key == u32::MAX {
            return Err(failed(
                "a cooldown needs an owner row and a key below u32::MAX",
            ));
        }
        let ready = self.tick().saturating_add(ticks);
        self.table_mut::<CooldownTable>()?
            .upsert(Cooldown {
                owner: RawRef::from_raw(owner.raw),
                tagged_key: RawRef::tagged(key, owner.table),
                ready,
            })
            .map_err(|source| SystemError::Failed(format!("cooldown: {source}")))?;
        Ok(())
    }

    /// Ends the cooldown of `key` for `owner` early. `Ok(false)` when there was
    /// none.
    ///
    /// # Errors
    ///
    /// The caller must declare the `cooldown` table for writing.
    pub fn clear_cooldown(&mut self, owner: TaggedRow, key: u32) -> Result<bool, SystemError> {
        Ok(self
            .table_mut::<CooldownTable>()?
            .remove_pair(
                RawRef::from_raw(owner.raw),
                RawRef::tagged(key, owner.table),
            )
            .is_some())
    }
}

/// Plans (or plans again) when process `id` completes: cancels the event of the
/// plan before, schedules the one of this plan.
fn plan_completion(ctx: &mut ApplyCtx<'_>, id: ProcessId) -> Result<(), SystemError> {
    let table = ctx.table::<ProcessTable>()?;
    let Some(row) = table.get(id) else {
        return Ok(());
    };
    let old = table.handle_of(id);
    if let Some(handle) = old {
        ctx.cancel_event(handle)?;
    }
    let plan = row.plan.wrapping_add(1);
    let due = due_tick(row.progress, row.target, row.rate, row.updated);
    let scheduled = match due {
        Some(due) => Some(
            ctx.schedule_event(
                due,
                id.to_raw(),
                EventKind::PROCESS_DONE,
                DonePayload {
                    process: id.to_raw(),
                    plan,
                }
                .encode(),
            )?,
        ),
        None => None,
    };
    let table = ctx.table_mut::<ProcessTable>()?;
    table.set_plan(id, plan);
    match scheduled {
        Some(handle) => {
            table.set_due(id, handle.tick);
            table.set_due_seq(id, handle.seq);
        }
        None => {
            table.set_due(id, NO_DUE);
            table.set_due_seq(id, 0);
        }
    }
    Ok(())
}

/// A cooldown: the key of `owner` is not ready before tick `ready`. A row of the
/// `cooldown` pair table.
///
/// The key is a game-fixed number, not a content index (see
/// [`ApplyCtx::start_cooldown`]).
///
/// `owner` is the packed raw id of the owner row; `tagged_key` is the cooldown's key
/// together with the [`TableTag`] of the owner's table ([`RawRef::tagged`]), so
/// rows of two tables with the same raw id never share a cooldown.
#[derive(Table)]
#[table(name = "cooldown", id = CooldownId, kind = Pair, key = (owner, tagged_key))]
pub struct Cooldown {
    /// The owner row.
    pub owner: RawRef,
    /// The cooldown key and the tag of the owner's table.
    pub tagged_key: RawRef,
    /// The first tick the key is ready again.
    pub ready: u64,
}

impl CooldownTable {
    /// The tick `key` of `owner` is ready again, if a cooldown was started for it
    /// (it may have run out).
    pub fn ready_at(&self, owner: TaggedRow, key: u32) -> Option<u64> {
        let id = self.find(
            RawRef::from_raw(owner.raw),
            RawRef::tagged(key, owner.table),
        )?;
        self.get_ready(id)
    }

    /// Whether `key` of `owner` is ready at `now`.
    pub fn is_ready(&self, owner: TaggedRow, key: u32, now: u64) -> bool {
        self.ready_at(owner, key).is_none_or(|ready| ready <= now)
    }
}

/// Checks, from a command's `validate`, that `key` of `owner` is ready.
///
/// # Errors
///
/// A [`Denial`] with the key `cooldown.active` and the parameters `key`,
/// `ready_at` and `remaining` (ticks) when the cooldown has not run out;
/// `cooldown.unavailable` when the world has no `cooldown` table.
pub fn check_cooldown(view: &Snapshot, owner: TaggedRow, key: u32) -> Result<(), Denial> {
    let table = view
        .table::<CooldownTable>()
        .ok_or_else(|| Denial::new("cooldown.unavailable"))?;
    let now = view.tick();
    match table.ready_at(owner, key) {
        Some(ready) if ready > now => Err(Denial::new("cooldown.active")
            .with_param("key", DenialValue::Int(i64::from(key)))
            .with_param(
                "ready_at",
                DenialValue::Int(i64::try_from(ready).unwrap_or(i64::MAX)),
            )
            .with_param(
                "remaining",
                DenialValue::Int(i64::try_from(ready - now).unwrap_or(i64::MAX)),
            )),
        _ => Ok(()),
    }
}

/// Removes the cooldowns that have run out and returns how many. A cooldown that
/// ran out is the same as none, so this only keeps the table small.
///
/// # Errors
///
/// The caller must declare the `cooldown` table for writing.
pub fn prune_cooldowns(ctx: &mut ApplyCtx<'_>) -> Result<u32, SystemError> {
    let now = ctx.tick();
    let table = ctx.table_mut::<CooldownTable>()?;
    let expired: Vec<(RawRef, RawRef)> = table
        .ids()
        .filter(|id| table.get_ready(*id).is_some_and(|ready| ready <= now))
        .filter_map(|id| Some((table.get_owner(id)?, table.get_tagged_key(id)?)))
        .collect();
    let mut removed = 0u32;
    for (owner, slot) in expired {
        if table.remove_pair(owner, slot).is_some() {
            removed = removed.saturating_add(1);
        }
    }
    Ok(removed)
}

fn cooldown_sweep_run(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    prune_cooldowns(ctx).map(|_| ())
}

/// A monthly exclusive system that [prunes](prune_cooldowns) the cooldowns that
/// ran out, ready for [`SimBuilder::add_system`](crate::SimBuilder::add_system).
pub fn cooldown_sweep() -> SystemSpec {
    SystemSpec::exclusive(
        "engine.cooldown_sweep",
        Schedule::monthly(),
        Access::new().write::<CooldownTable>(),
        cooldown_sweep_run,
    )
}

pub(crate) fn row_ref_columns() -> [RowRefColumn; 2] {
    [
        RowRefColumn {
            table: "process",
            column: "owner",
            source: TagSource::Column("owner_table"),
            pair_key: false,
        },
        RowRefColumn {
            table: "cooldown",
            column: "owner",
            source: TagSource::KeyGeneration("tagged_key"),
            pair_key: true,
        },
    ]
}
