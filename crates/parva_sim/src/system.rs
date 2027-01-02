//! Systems: registration, access declarations and the decide-phase context.
//!
//! A tick runs two kinds of system (ADR-009):
//!
//! - a decide system ([`SystemSpec::decide`], a [`DecideFn`]) reads only the tick's snapshot and emits
//!   [effects](crate::effect); it cannot mutate the world, which is what lets
//!   decide systems run side by side ([`Sim::set_threads`](crate::Sim::set_threads));
//! - an exclusive system ([`SystemSpec::exclusive`], an [`ExclusiveFn`]) runs after the effects were applied and mutates the
//!   world through an [`ApplyCtx`].
//!
//! Every system declares an [`Access`] (the tables it reads and writes, the
//! [resources](crate::resource) it uses and the event kinds it may cancel) when
//! it is registered. The declaration is enforced: a context refuses a table, a
//! resource or an event kind it was not declared for. A decide system's `writes`
//! are the tables its *effects* may write. Systems are plain `fn` pointers, so
//! they cannot carry hidden state outside the world.
//!
//! A decide system never changes the world, and it never runs a command: it
//! asks for one ([`EffectSink::command`]), and the command is validated and
//! applied at the next tick boundary like any other (ADR-011).
//!
//! # One row at a time
//!
//! A decide system may also run **row by row** ([`SystemSpec::decide_each`], a
//! [`DecideRowFn`]): once for every live row of a table it names that its slice
//! owns. It is for work where one row (an actor of an AI, say) must not be able
//! to spoil another's:
//!
//! - the rows run one after the other in row order, or, with
//!   [`Sim::set_threads`](crate::Sim::set_threads) above `1`, side by side on the
//!   worker threads when there are two or more of them and the tables the system
//!   declares hold enough live rows (16384). Which of the two it was shows in no
//!   result;
//! - each row has an [`EffectSink`] of its own, and what the rows emitted is
//!   put together in row order (the tick then orders effects and commands as it
//!   does for any system);
//! - each row has a [`WorkBudget`] of its own, in units the game counts, and
//!   may ask for at most [`ROW_COMMAND_LIMIT`] commands; past either, the row is
//!   **truncated** and counted. The limit per row is the only limit on the
//!   commands of such a system, whose ceiling is so its rows times
//!   [`ROW_COMMAND_LIMIT`], not
//!   [`SimConfig::internal_commands_per_system`](crate::SimConfig::internal_commands_per_system);
//! - a row that returns an error or panics loses **its own** output of that run
//!   and nothing else: it is counted and the tick goes on. A notification
//!   ([`ROW_FAILED_NOTIFICATION`]) is raised for the first
//!   [`ROW_FAILED_NOTIFICATION_LIMIT`] failing rows of a run. With
//!   [`SimConfig::strict`](crate::SimConfig::strict) the first failing row halts
//!   the simulation instead ([`TickError::Row`](crate::TickError::Row)). A stack
//!   overflow cannot be caught, and a build with `panic = "abort"` catches none.
//!
//! A system has two identities (ADR-010). Its **registration index**
//! ([`RegisteredSystem::id`]) orders the systems of this build: their effects and
//! commands, and who the write attribution says wrote a cell. Its **key**
//! ([`SystemKey`]), a hash of its name, is what outlives the build: it keys the
//! random streams and names the system in the queue of waiting commands, in the
//! command log and in replays. So adding, removing or moving a system changes no
//! other system's draws, while renaming one changes its own.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use parva_det::{CanonWriter, RngStream, StableHasher};

use crate::calendar::{Date, TickInfo};
use crate::causality::{AiDecision, AiOrder, AiOutcome};
use crate::effect::{ApplyCtx, COMMAND_STREAM, EVENT_STREAM, EffectSink, FailedRow, Probe};
use crate::events::{EventAccessError, EventKind};
use crate::parallel::{RowSplit, report_panics, worth_splitting};
use crate::resource::{Resource, ResourceError};
use crate::schedule::{Schedule, ScheduleError, Slice};
use crate::table::{AnyTable, Table};
use crate::world::Snapshot;

/// Whether a table was accessed to read or to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMode {
    /// Shared read.
    Read,
    /// Exclusive write.
    Write,
}

/// Errors of a context refusing or failing a table access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TableAccessError {
    /// The table was not declared for this mode of access.
    #[error("table `{table}` was not declared for {mode:?} access")]
    Undeclared {
        /// The table.
        table: &'static str,
        /// The refused mode.
        mode: AccessMode,
    },
    /// The world has no such table.
    #[error("table `{table}` is not registered in the world")]
    Missing {
        /// The table.
        table: &'static str,
    },
}

/// Errors a system, effect or event handler can fail with. Any of them halts
/// the simulation: the tick may be half applied and cannot be trusted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SystemError {
    /// A table access outside the declaration (a bug in the system).
    #[error(transparent)]
    Table(#[from] TableAccessError),
    /// A resource access outside the declaration, or of a missing resource.
    #[error(transparent)]
    Resource(#[from] ResourceError),
    /// An event kind used outside the declaration (a bug in the system).
    #[error(transparent)]
    EventAccess(#[from] EventAccessError),
    /// Any other failure.
    #[error("{0}")]
    Failed(String),
}

/// A contradictory [`Access`] declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    /// A table is listed twice for reading.
    #[error("table `{0}` is declared for reading twice")]
    DuplicateRead(&'static str),
    /// A table is listed twice for writing.
    #[error("table `{0}` is declared for writing twice")]
    DuplicateWrite(&'static str),
    /// A table is declared both for reading and writing; writing includes reading.
    #[error("table `{0}` is declared for reading and writing; a write includes the read")]
    ReadAndWrite(&'static str),
    /// A resource is listed twice.
    #[error("resource `{0}` is declared twice")]
    DuplicateResource(&'static str),
    /// An event kind is listed twice.
    #[error("event kind {0:?} is declared twice")]
    DuplicateEvent(EventKind),
}

/// What a system or handler may touch: the tables it reads and writes (a write
/// includes the read), the [resources](crate::resource) it uses, and the event
/// kinds it may cancel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    reads: Vec<&'static str>,
    writes: Vec<&'static str>,
    resources: Vec<&'static str>,
    events: Vec<EventKind>,
    scheduled: Vec<EventKind>,
}

impl Access {
    /// Declares nothing.
    pub fn new() -> Access {
        Access::default()
    }

    /// Adds the table of type `T` to the read set.
    pub fn read<T: Table>(self) -> Access {
        self.read_named(T::table_meta().name)
    }

    /// Adds the table of type `T` to the write set.
    pub fn write<T: Table>(self) -> Access {
        self.write_named(T::table_meta().name)
    }

    /// Adds a table to the read set by name.
    pub fn read_named(mut self, table: &'static str) -> Access {
        self.reads.push(table);
        self
    }

    /// Adds a table to the write set by name.
    pub fn write_named(mut self, table: &'static str) -> Access {
        self.writes.push(table);
        self
    }

    /// Adds the resource of type `R`. Resources are immutable, so they never
    /// conflict with anything.
    pub fn resource<R: Resource>(self) -> Access {
        self.resource_named(R::NAME)
    }

    /// Adds a resource by name.
    pub fn resource_named(mut self, name: &'static str) -> Access {
        self.resources.push(name);
        self
    }

    /// Adds the event kinds the system or handler may cancel
    /// ([`ApplyCtx::cancel_event`]). A context built for a command is not
    /// restricted.
    pub fn events(mut self, kinds: &[EventKind]) -> Access {
        self.events.extend_from_slice(kinds);
        self
    }

    /// Declares that the system or handler schedules or publishes events of
    /// `kinds` ([`ApplyCtx::schedule_event`], [`ApplyCtx::publish`]).
    ///
    /// Nothing enforces it: scheduling needs no declaration, and a system that
    /// declares nothing schedules as before. What reads it is order shuffling
    /// ([`Sim::set_shuffle`](crate::Sim::set_shuffle)): the event queue is shared
    /// state (every event's sequence number comes from one counter), so systems
    /// that declare event access, by this or by [`Access::events`], keep their
    /// order relative to each other, and with shuffling on a system that touches
    /// the queue without declaring it is reported by name.
    pub fn schedules(mut self, kinds: &[EventKind]) -> Access {
        self.scheduled.extend_from_slice(kinds);
        self
    }

    /// Event kinds declared as scheduled.
    pub fn scheduled_kinds(&self) -> &[EventKind] {
        &self.scheduled
    }

    /// Whether the declaration says the system uses the event queue: it may
    /// cancel ([`Access::events`]) or schedule ([`Access::schedules`]) events.
    pub fn uses_event_queue(&self) -> bool {
        !self.events.is_empty() || !self.scheduled.is_empty()
    }

    /// Resources declared.
    pub fn resources(&self) -> &[&'static str] {
        &self.resources
    }

    /// Event kinds declared.
    pub fn event_kinds(&self) -> &[EventKind] {
        &self.events
    }

    /// Whether the resource `name` may be used.
    pub fn can_use_resource(&self, name: &str) -> bool {
        self.resources.contains(&name)
    }

    /// Whether events of `kind` may be cancelled.
    pub fn can_cancel_event(&self, kind: EventKind) -> bool {
        self.events.contains(&kind)
    }

    /// Tables declared for reading only.
    pub fn reads(&self) -> &[&'static str] {
        &self.reads
    }

    /// Tables declared for writing.
    pub fn writes(&self) -> &[&'static str] {
        &self.writes
    }

    /// Whether `table` may be read (declared read or write).
    pub fn can_read(&self, table: &str) -> bool {
        self.reads.contains(&table) || self.writes.contains(&table)
    }

    /// Whether `table` may be written.
    pub fn can_write(&self, table: &str) -> bool {
        self.writes.contains(&table)
    }

    /// Every declared table, reads first, in declaration order.
    pub fn tables(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.reads.iter().chain(self.writes.iter()).copied()
    }

    /// Rejects a declaration that names a table twice or in both sets.
    pub fn validate(&self) -> Result<(), AccessError> {
        for (index, table) in self.reads.iter().enumerate() {
            if self.reads[..index].contains(table) {
                return Err(AccessError::DuplicateRead(table));
            }
            if self.writes.contains(table) {
                return Err(AccessError::ReadAndWrite(table));
            }
        }
        for (index, table) in self.writes.iter().enumerate() {
            if self.writes[..index].contains(table) {
                return Err(AccessError::DuplicateWrite(table));
            }
        }
        for (index, resource) in self.resources.iter().enumerate() {
            if self.resources[..index].contains(resource) {
                return Err(AccessError::DuplicateResource(resource));
            }
        }
        for (index, kind) in self.events.iter().enumerate() {
            if self.events[..index].contains(kind) {
                return Err(AccessError::DuplicateEvent(*kind));
            }
        }
        for (index, kind) in self.scheduled.iter().enumerate() {
            if self.scheduled[..index].contains(kind) {
                return Err(AccessError::DuplicateEvent(*kind));
            }
        }
        Ok(())
    }

    /// Tables on which `self` and `other` conflict: one writes what the other
    /// reads or writes.
    pub fn conflicts_with(&self, other: &Access) -> Vec<&'static str> {
        let mut tables: Vec<&'static str> = self
            .writes
            .iter()
            .filter(|table| other.can_read(table))
            .chain(other.writes.iter().filter(|table| self.can_read(table)))
            .copied()
            .collect();
        tables.sort_unstable();
        tables.dedup();
        tables
    }
}

/// Read-only context of a decide system: the tick's snapshot, restricted to
/// the declared tables.
pub struct DecideCtx<'a> {
    pub(crate) snapshot: &'a Snapshot,
    pub(crate) access: &'a Access,
    pub(crate) info: &'a TickInfo,
    pub(crate) slice: Slice,
    pub(crate) system: SystemKey,
    pub(crate) seed: u64,
    pub(crate) probe: Option<&'a Probe>,
}

impl DecideCtx<'_> {
    /// The installed [`Probe`], when it is a `T`.
    pub fn probe<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(self.probe?).downcast().ok()
    }

    /// The table of type `T` as of the start of the tick.
    pub fn table<T: Table>(&self) -> Result<&T, TableAccessError> {
        let name = T::table_meta().name;
        if !self.access.can_read(name) {
            return Err(TableAccessError::Undeclared {
                table: name,
                mode: AccessMode::Read,
            });
        }
        self.snapshot
            .table::<T>()
            .ok_or(TableAccessError::Missing { table: name })
    }

    /// The resource of type `R` the snapshot carries.
    pub fn resource<R: Resource>(&self) -> Result<&R, ResourceError> {
        if !self.access.can_use_resource(R::NAME) {
            return Err(ResourceError::Undeclared { resource: R::NAME });
        }
        self.snapshot
            .resource::<R>()
            .ok_or(ResourceError::Missing { resource: R::NAME })
    }

    /// The raw id of the live row at `slot` of the table called `table`, as of
    /// the start of the tick; `None` when the slot holds no row.
    ///
    /// # Errors
    ///
    /// The table must be declared for reading, and must exist in the world.
    pub fn row_raw(&self, table: &'static str, slot: u32) -> Result<Option<u64>, TableAccessError> {
        Ok(self.live_rows(table)?.raw(slot))
    }

    /// The live rows of the table called `table`, found once, for a system that
    /// asks [`DecideCtx::row_raw`] of many rows of one table.
    ///
    /// # Errors
    ///
    /// As [`DecideCtx::row_raw`].
    pub fn live_rows(&self, table: &'static str) -> Result<LiveRows<'_>, TableAccessError> {
        if !self.access.can_read(table) {
            return Err(TableAccessError::Undeclared {
                table,
                mode: AccessMode::Read,
            });
        }
        let any = self
            .snapshot
            .as_world()
            .any_table(table)
            .ok_or(TableAccessError::Missing { table })?;
        Ok(LiveRows { table: any })
    }

    /// The key of the system that runs.
    pub fn system(&self) -> SystemKey {
        self.system
    }

    /// The tick being processed.
    pub fn tick(&self) -> u64 {
        self.info.tick
    }

    /// Date information of the tick.
    pub fn info(&self) -> &TickInfo {
        self.info
    }

    /// The date of the tick.
    pub fn date(&self) -> Date {
        self.info.date
    }

    /// The share of entities this run owns (see [`Schedule`]).
    pub fn slice(&self) -> Slice {
        self.slice
    }

    /// Whether this run owns `key` (an entity's raw id or row index).
    pub fn owns(&self, key: u64) -> bool {
        self.slice.contains(key)
    }

    /// Random stream for `(this tick, this system, entity, purpose)`.
    pub fn rng(&self, entity: u64, purpose: u32) -> RngStream {
        RngStream::new(self.seed, self.info.tick, self.system.0, entity, purpose)
    }
}

/// Which rows of one table are live as of the start of the tick:
/// [`DecideCtx::live_rows`].
#[derive(Clone, Copy)]
pub struct LiveRows<'a> {
    table: &'a dyn AnyTable,
}

impl std::fmt::Debug for LiveRows<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveRows").field(&self.table.name()).finish()
    }
}

impl LiveRows<'_> {
    /// The raw id of the live row at `slot`; `None` when the slot holds no row.
    pub fn raw(&self, slot: u32) -> Option<u64> {
        match self.table.slot_info(slot) {
            Some((generation, true)) => Some((u64::from(generation) << 32) | u64::from(slot)),
            _ => None,
        }
    }
}

/// The stable 32-bit name of a system: a hash of its name, the same in every
/// build and every save, whatever the registration order.
///
/// It is the system's coordinate in random streams and what a command waiting in
/// the queue says about who asked for it
/// ([`InternalEnvelope::system`](crate::InternalEnvelope::system)). Two systems
/// of one simulation never share a key
/// ([`SystemRegistry::add`] refuses the second).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SystemKey(pub u32);

impl SystemKey {
    /// The key of the system called `name`.
    pub fn of(name: &str) -> SystemKey {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_str(name);
        let hash = writer.into_inner().finish();
        let folded = (hash >> 32) ^ (hash & 0xFFFF_FFFF);
        SystemKey(u32::try_from(folded).unwrap_or(u32::MAX))
    }

    /// Whether the key is a random-stream coordinate the engine keeps for
    /// commands or event subscribers.
    fn is_reserved(self) -> bool {
        matches!(self.0, COMMAND_STREAM | EVENT_STREAM)
    }
}

/// Function of a decide system.
///
/// What it emits and returns is a function of its context alone. With
/// [`Sim::set_threads`](crate::Sim::set_threads) above `1` it may run on a
/// worker thread beside other decide systems, and in a tick in which one of them
/// fails it runs a second time. A system that fails on a worker only is named to
/// [`TickObserver::decide_repeated`](crate::TickObserver::decide_repeated). A
/// memo it shares with others (a resource) may change how long an answer takes,
/// never the answer, and must stay usable after a panic while it was held.
///
/// A worker belongs to the simulation's own `rayon` pool: a system that uses
/// `rayon` while it holds a lock can deadlock, because a thread that waits for
/// its tasks may take up another decide system, or a row of one, that wants the
/// same lock.
pub type DecideFn = fn(&DecideCtx<'_>, &mut EffectSink) -> Result<(), SystemError>;

/// Function of a row system ([`SystemSpec::decide_each`]): one run decides for
/// the row at slot `row` of the system's table.
///
/// It is bound by the contract of [`DecideFn`], row by row: what it emits and
/// returns is a function of its context and `row` alone, so it does not depend on
/// which rows ran before it, nor on whether one of them failed. With threads the
/// rows of one run may also run at the same time, on different workers, so a row
/// neither relies on running alone nor on a thread local left by another. A memo
/// it shares with them must stay usable after a panic while it was held. In
/// strict mode, when a row fails on the workers, every row of the run runs a
/// second time, one after the other.
///
/// For an error it drops what it emitted and is counted (see the
/// [module docs](self)). That includes a wiring bug such as an undeclared table,
/// which fails every row alike: run tests with
/// [`SimConfig::strict`](crate::SimConfig::strict).
///
/// Random numbers: give [`DecideCtx::rng`] the row (or its raw id,
/// [`DecideCtx::row_raw`]) as the entity, or two rows draw the same. The draws of
/// a command when it runs depend on how many commands the system asked for the
/// same issuer before it in the tick (ADR-010), so rows that share an issuer are
/// not independent of each other in that.
pub type DecideRowFn = fn(
    &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError>;

/// The most commands one row of a row system may ask for in one run.
pub const ROW_COMMAND_LIMIT: u32 = 16;

/// Key of the notification raised for a row that failed. Its parameters are
/// `system` (the name) and `reason`; its subject is the row.
pub const ROW_FAILED_NOTIFICATION: &str = "engine.row_failed";

/// The most [`ROW_FAILED_NOTIFICATION`]s one run of one row system raises, for
/// its first failing rows in row order. One bug fails every row alike, and the
/// notification buffer is bounded: without a limit such a run would push the
/// game's own notifications out of it.
/// [`SystemCounters::row_errors`](crate::SystemCounters::row_errors) counts all
/// the failed rows.
pub const ROW_FAILED_NOTIFICATION_LIMIT: usize = 8;

/// The work one row of a row system may do in one run, in units the game
/// defines and counts (a candidate, a visited node). The limit is declared when
/// the system is registered ([`SystemSpec::decide_each`]).
///
/// It counts only what the row spends: never time, cache hits or threads, so
/// that where the work is cut off is the same in every run. Nothing stops a row
/// that does not ask: the row checks what [`WorkBudget::spend`] says and leaves
/// out the rest, in a fixed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkBudget {
    limit: u32,
    used: u32,
    truncated: bool,
}

impl WorkBudget {
    pub(crate) fn new(limit: u32) -> WorkBudget {
        WorkBudget {
            limit,
            used: 0,
            truncated: false,
        }
    }

    /// Takes `units` of the budget. `false`, with nothing taken and the row
    /// counted as truncated, when fewer are left.
    pub fn spend(&mut self, units: u32) -> bool {
        if units > self.left() {
            self.truncated = true;
            return false;
        }
        self.used += units;
        true
    }

    /// Marks the row as truncated: for a limit of its own that the row keeps and
    /// that cut its work short.
    pub fn truncate(&mut self) {
        self.truncated = true;
    }

    /// The limit.
    pub fn limit(&self) -> u32 {
        self.limit
    }

    /// Units taken so far.
    pub fn used(&self) -> u32 {
        self.used
    }

    /// Units left.
    pub fn left(&self) -> u32 {
        self.limit - self.used
    }

    /// Whether something was cut off.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

/// How a row of a row system failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RowFailure {
    /// It returned an error.
    #[error("{0}")]
    Error(SystemError),
    /// It panicked, with this message.
    #[error("panicked: {0}")]
    Panic(String),
}

/// What a row system runs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowSystem {
    pub(crate) table: &'static str,
    work: u32,
    run: DecideRowFn,
}

/// One row of one run: what it put into its own sink and what there is to count.
struct RowRun {
    row: u32,
    raw: u64,
    sink: EffectSink,
    /// Whether the row's budget or command limit cut it short.
    truncated: bool,
    record: Option<AiDecision>,
    failure: Option<RowFailure>,
}

/// Why the run of a row system stopped.
pub(crate) enum RowAbort {
    /// The rows could not be listed.
    System(SystemError),
    /// In strict mode, a row failed.
    Row { row: u32, failure: RowFailure },
}

impl RowSystem {
    /// Runs the rows the slice of `ctx` owns and puts what each emitted into
    /// `out` in slot order, together with what there is to count. A row that
    /// fails leaves nothing but the count; in `strict` mode the first failing row
    /// in slot order ends the run.
    ///
    /// With `split` the rows run side by side when that is worth it. Returns
    /// whether they then ran a second time, one after the other, and no row
    /// failed: a row that fails on a worker only. A system that is itself tried
    /// (`split.tried`) ends with the failure instead, as its phase runs again.
    fn run(
        &self,
        ctx: &DecideCtx<'_>,
        strict: bool,
        split: Option<RowSplit<'_>>,
        out: &mut EffectSink,
    ) -> Result<bool, RowAbort> {
        let mut rows = ctx
            .snapshot
            .as_world()
            .any_table(self.table)
            .ok_or(RowAbort::System(SystemError::Table(
                TableAccessError::Missing { table: self.table },
            )))?
            .live_slot_list();
        rows.retain(|&(row, _)| ctx.slice.contains(u64::from(row)));

        let mut failed_side_by_side = false;
        if let Some(split) = split
            && worth_splitting(rows.len(), declared_rows(ctx), split.threshold)
        {
            let jobs: Vec<(u32, u32, EffectSink)> = rows
                .iter()
                .map(|&(row, generation)| (row, generation, out.row_sink(ROW_COMMAND_LIMIT)))
                .collect();
            // In strict mode a failure is raised again where it belongs: below,
            // or by the second run of the phase.
            let runs = split
                .workers
                .run_all(jobs, strict, |(row, generation, sink)| {
                    self.row(ctx, strict, row, generation, sink)
                });
            let here = strict && !split.tried;
            if !(here && runs.iter().any(|run| run.failure.is_some())) {
                for run in runs {
                    self.keep(run, strict, out)?;
                }
                return Ok(false);
            }
            failed_side_by_side = true;
        }

        for (row, generation) in rows {
            let sink = out.row_sink(ROW_COMMAND_LIMIT);
            let run = self.row(ctx, strict, row, generation, sink);
            self.keep(run, strict, out)?;
        }
        Ok(failed_side_by_side)
    }

    /// Runs one row into `sink`. It touches nothing but what it is given, so rows
    /// may run at the same time.
    fn row(
        &self,
        ctx: &DecideCtx<'_>,
        strict: bool,
        row: u32,
        generation: u32,
        mut sink: EffectSink,
    ) -> RowRun {
        let mut work = WorkBudget::new(self.work);
        let mut call = || {
            catch_unwind(AssertUnwindSafe(|| {
                (self.run)(ctx, row, &mut work, &mut sink)
            }))
        };
        // In strict mode a failure ends the run, and on a worker the row runs
        // again on the thread that ends it, which reports the panic. Otherwise
        // the row is not run again: report it where it happens.
        let ran = if strict { call() } else { report_panics(call) };
        let truncated = work.is_truncated() || sink.cut();
        let failure = match ran {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(RowFailure::Error(error)),
            Err(payload) => Some(RowFailure::Panic(panic_message(payload.as_ref()))),
        };
        let raw = (u64::from(generation) << 32) | u64::from(row);
        let record = sink
            .records_decisions()
            .then(|| self.record(ctx, raw, &work, truncated, &mut sink, failure.as_ref()));
        RowRun {
            row,
            raw,
            sink,
            truncated,
            record,
            failure,
        }
    }

    /// Takes one row's run into `out`: rows are taken in slot order.
    fn keep(&self, run: RowRun, strict: bool, out: &mut EffectSink) -> Result<(), RowAbort> {
        out.tally.decisions += 1;
        out.tally.truncated += u64::from(run.truncated);
        out.tally.records.extend(run.record);
        let Some(failure) = run.failure else {
            out.append_row(run.sink);
            return Ok(());
        };
        out.tally.errors += 1;
        if out.tally.reported.len() < ROW_FAILED_NOTIFICATION_LIMIT {
            out.tally.reported.push(FailedRow {
                table: self.table,
                raw: run.raw,
                failure: failure.clone(),
            });
        }
        if strict {
            return Err(RowAbort::Row {
                row: run.row,
                failure,
            });
        }
        Ok(())
    }

    /// What the causality log keeps of one row's run. The system's name is filled
    /// in by the tick.
    fn record(
        &self,
        ctx: &DecideCtx<'_>,
        actor: u64,
        work: &WorkBudget,
        cut: bool,
        sink: &mut EffectSink,
        failure: Option<&RowFailure>,
    ) -> AiDecision {
        let noted = sink.take_note();
        // A row that wrote a note acted when it chose something or asked for a
        // command; what it keeps for itself (effects) is no action. One that
        // wrote none is judged by whether it emitted anything.
        let unnoted_output = noted.is_none() && !sink.is_empty();
        let note = noted.unwrap_or_default();
        let (chosen, orders) = match failure {
            Some(_) => (Vec::new(), Vec::new()),
            None => {
                let orders: Vec<AiOrder> = sink
                    .asked()
                    .map(|(issuer, kind, payload)| AiOrder {
                        issuer,
                        kind,
                        payload: payload.to_vec(),
                    })
                    .collect();
                (note.chosen, orders)
            }
        };
        let outcome = match failure {
            Some(failure) => AiOutcome::Failed(failure.clone()),
            None if !chosen.is_empty() || !orders.is_empty() || unnoted_output => AiOutcome::Acted,
            None => AiOutcome::Nothing,
        };
        AiDecision {
            system: ctx.system,
            system_name: "",
            table: self.table,
            actor,
            considered: note.considered,
            scored: note.scored,
            nodes: note.nodes,
            routes: note.routes,
            work: work.used(),
            truncated: cut || note.truncated,
            chosen,
            orders,
            outcome,
        }
    }
}

/// The live rows of all the tables the system of `ctx` declares.
fn declared_rows(ctx: &DecideCtx<'_>) -> u64 {
    ctx.access
        .tables()
        .map(|table| ctx.snapshot.as_world().live_rows(table))
        .sum()
}

/// The text a panic was raised with.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_owned())
}

/// Function of an exclusive system.
pub type ExclusiveFn = fn(&mut ApplyCtx<'_>) -> Result<(), SystemError>;

/// Which phase a system runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Reads the snapshot, emits effects.
    Decide,
    /// Mutates the world after the effects.
    Exclusive,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SystemFn {
    Decide(DecideRun),
    Exclusive(ExclusiveFn),
}

/// The two shapes of a decide system.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DecideRun {
    Whole(DecideFn),
    Rows(RowSystem),
}

impl DecideRun {
    /// Runs the system into `out`. See [`RowSystem::run`] for `strict`, `split`
    /// and what is returned.
    pub(crate) fn run(
        &self,
        ctx: &DecideCtx<'_>,
        strict: bool,
        split: Option<RowSplit<'_>>,
        out: &mut EffectSink,
    ) -> Result<bool, RowAbort> {
        match self {
            DecideRun::Whole(run) => {
                out.tally.decisions = 1;
                run(ctx, out).map_err(RowAbort::System)?;
                Ok(false)
            }
            DecideRun::Rows(rows) => rows.run(ctx, strict, split, out),
        }
    }
}

/// A system to register: its name, schedule, declared access and function.
#[derive(Clone, Debug)]
pub struct SystemSpec {
    name: &'static str,
    schedule: Schedule,
    access: Access,
    run: SystemFn,
}

impl SystemSpec {
    /// A decide system. `access.writes()` are the tables its effects may write.
    pub fn decide(
        name: &'static str,
        schedule: Schedule,
        access: Access,
        run: DecideFn,
    ) -> SystemSpec {
        SystemSpec {
            name,
            schedule,
            access,
            run: SystemFn::Decide(DecideRun::Whole(run)),
        }
    }

    /// A decide system that runs once for every live row of the table of type `T`
    /// that its slice owns (by slot index), each with `work` units of budget; see
    /// the [module docs](self). `access` must declare `T`, and `access.writes()`
    /// are the tables the effects may write.
    pub fn decide_each<T: Table>(
        name: &'static str,
        schedule: Schedule,
        access: Access,
        work: u32,
        run: DecideRowFn,
    ) -> SystemSpec {
        let table = T::table_meta().name;
        SystemSpec {
            name,
            schedule,
            access,
            run: SystemFn::Decide(DecideRun::Rows(RowSystem { table, work, run })),
        }
    }

    /// An exclusive system.
    pub fn exclusive(
        name: &'static str,
        schedule: Schedule,
        access: Access,
        run: ExclusiveFn,
    ) -> SystemSpec {
        SystemSpec {
            name,
            schedule,
            access,
            run: SystemFn::Exclusive(run),
        }
    }
}

/// Why a system could not be registered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Another system has this name.
    #[error("a system named `{0}` is already registered")]
    DuplicateName(&'static str),
    /// The name hashes to the [`SystemKey`] of another system.
    #[error("system `{name}` has the same key as system `{other}`; rename one of them")]
    KeyCollision {
        /// The refused system.
        name: &'static str,
        /// The system that has the key.
        other: &'static str,
    },
    /// The name hashes to a [`SystemKey`] the engine keeps for itself.
    #[error("system `{0}` has a key the engine reserves; rename it")]
    ReservedKey(&'static str),
    /// A row system does not declare the table whose rows it runs over.
    #[error("system `{name}` runs over the rows of `{table}`, which it does not declare")]
    UndeclaredRowTable {
        /// The system.
        name: &'static str,
        /// The table.
        table: &'static str,
    },
    /// The access declaration is contradictory.
    #[error("system `{name}`: {source}")]
    Access {
        /// The system.
        name: &'static str,
        /// What is wrong with its declaration.
        source: AccessError,
    },
    /// The schedule is not well formed.
    #[error("system `{name}`: {source}")]
    Schedule {
        /// The system.
        name: &'static str,
        /// What is wrong with its schedule.
        source: ScheduleError,
    },
}

/// A registered system.
#[derive(Clone, Debug)]
pub struct RegisteredSystem {
    pub(crate) id: u32,
    pub(crate) key: SystemKey,
    pub(crate) name: &'static str,
    pub(crate) schedule: Schedule,
    pub(crate) access: Access,
    pub(crate) run: SystemFn,
}

impl RegisteredSystem {
    /// The table whose rows the system runs over, for a
    /// [row system](SystemSpec::decide_each).
    pub fn row_table(&self) -> Option<&'static str> {
        match self.run {
            SystemFn::Decide(DecideRun::Rows(rows)) => Some(rows.table),
            _ => None,
        }
    }

    /// Registration index: the system's place in this build's order.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The key: the system's coordinate in random streams and in the queue.
    pub fn key(&self) -> SystemKey {
        self.key
    }

    /// Name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Schedule.
    pub fn schedule(&self) -> Schedule {
        self.schedule
    }

    /// Declared access.
    pub fn access(&self) -> &Access {
        &self.access
    }

    /// The phase it runs in.
    pub fn phase(&self) -> Phase {
        match self.run {
            SystemFn::Decide(_) => Phase::Decide,
            SystemFn::Exclusive(_) => Phase::Exclusive,
        }
    }
}

/// Two systems whose declarations conflict, and the tables they fight over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessConflict {
    /// Name of the earlier-registered system.
    pub first: &'static str,
    /// Name of the later-registered system.
    pub second: &'static str,
    /// Tables on which at least one of them writes what the other touches.
    pub tables: Vec<&'static str>,
}

/// All registered systems, in registration order. Decide systems run in that
/// order against the tick's snapshot; exclusive systems run in that order
/// after the effects.
#[derive(Clone, Debug, Default)]
pub struct SystemRegistry {
    systems: Vec<RegisteredSystem>,
}

impl SystemRegistry {
    /// No systems.
    pub fn new() -> SystemRegistry {
        SystemRegistry::default()
    }

    /// Registers a system. Fails on a duplicate name, a name whose
    /// [`SystemKey`] is taken or reserved, a contradictory access declaration or
    /// a malformed schedule; nothing is registered then.
    pub fn add(&mut self, spec: SystemSpec) -> Result<u32, RegistryError> {
        let SystemSpec {
            name,
            schedule,
            access,
            run,
        } = spec;
        if self.systems.iter().any(|system| system.name == name) {
            return Err(RegistryError::DuplicateName(name));
        }
        let key = SystemKey::of(name);
        if let Some(other) = self.by_key(key) {
            return Err(RegistryError::KeyCollision {
                name,
                other: other.name,
            });
        }
        if key.is_reserved() {
            return Err(RegistryError::ReservedKey(name));
        }
        access
            .validate()
            .map_err(|source| RegistryError::Access { name, source })?;
        if let SystemFn::Decide(DecideRun::Rows(rows)) = run
            && !access.can_read(rows.table)
        {
            return Err(RegistryError::UndeclaredRowTable {
                name,
                table: rows.table,
            });
        }
        schedule
            .validate()
            .map_err(|source| RegistryError::Schedule { name, source })?;
        let id = u32::try_from(self.systems.len()).unwrap_or(u32::MAX);
        self.systems.push(RegisteredSystem {
            id,
            key,
            name,
            schedule,
            access,
            run,
        });
        Ok(id)
    }

    /// Registered systems in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &RegisteredSystem> + '_ {
        self.systems.iter()
    }

    /// Number of systems.
    pub fn len(&self) -> usize {
        self.systems.len()
    }

    /// Whether nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.systems.is_empty()
    }

    /// The system with registration index `id`.
    pub fn get(&self, id: u32) -> Option<&RegisteredSystem> {
        self.systems.get(usize::try_from(id).ok()?)
    }

    /// The system with key `key`.
    pub fn by_key(&self, key: SystemKey) -> Option<&RegisteredSystem> {
        self.systems.iter().find(|system| system.key == key)
    }

    /// Pairs of systems whose declared accesses conflict: the access graph
    /// that decides which systems could ever run in parallel.
    pub fn conflicts(&self) -> Vec<AccessConflict> {
        let mut conflicts = Vec::new();
        for (index, first) in self.systems.iter().enumerate() {
            for second in &self.systems[index + 1..] {
                let tables = first.access.conflicts_with(&second.access);
                if !tables.is_empty() {
                    conflicts.push(AccessConflict {
                        first: first.name,
                        second: second.name,
                        tables,
                    });
                }
            }
        }
        conflicts
    }
}
