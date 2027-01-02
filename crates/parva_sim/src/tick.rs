//! The deterministic tick loop.
//!
//! [`Sim`] owns a [`World`] and advances it one tick at a time. A tick is:
//!
//! 1. **Commands.** Every command due at this boundary runs: first the
//!    **external** lane, ordered by `(tick, issuer, seq)`, then the **internal**
//!    lane, the commands decide systems asked for in the previous tick (ordered
//!    by `(system, issuer, emission)`). Each gets an authoritative `validate`
//!    against the current state, then `apply`. Refusals are logged and leave the
//!    state untouched; they are outcomes, not errors.
//! 2. **Events.** Scheduled events due at this tick run in
//!    `(tick, order_key, seq)` order, including ones the handlers schedule or
//!    publish. Every subscriber of an event's kind runs, in registration order,
//!    unless its filter says no; each call counts against
//!    [`SimConfig::max_events_per_tick`].
//! 3. **Observe.** A snapshot of the state is taken (a pointer copy).
//! 4. **Decide.** Due decide systems read the snapshot and emit effects and
//!    commands.
//! 5. **Apply.** The snapshot is released, effects are sorted by
//!    `(system, entity, seq)` and applied, then due exclusive systems run in
//!    registration order, then the commands the decide systems asked for are
//!    queued for the next boundary.
//! 6. The tick counter advances, invariants are checked, and the world hash is
//!    appended to the tick hash log.
//!
//! What the tick tells the presentation (a notification) is raised through the
//! contexts and kept outside the state; see [`Sim::drain_notifications`].
//!
//! The tick runs on the caller's thread. [`Sim::set_threads`] puts the decide
//! systems and the rows of row systems, and nothing else, on worker threads
//! (ADR-009): they read the same snapshot, and their effects and commands are
//! collected in registration and row order and sorted as on one thread.
//! Commands, events, effects and exclusive systems are sequential. The number of
//! threads is not state: hashes, saves, replays and what the development tools
//! record are the same with any number. Systems of a tick too small for the
//! workers to pay off run on the caller's thread. A tick with a failing system
//! runs its decide phase a second time, on the caller's thread and without
//! splitting rows, so that it fails as it would have on one.
//!
//! # Development tools
//!
//! Four tools look into the tick and none of them is state: the world, its hash
//! and its saves are the same with each on and off.
//!
//! - [write attribution](crate::attribution) ([`Sim::set_attribution`]): who wrote
//!   each cell last;
//! - the [causality log](crate::causality) ([`Sim::set_causality`]): what every
//!   command, event subscriber and row of a row system decided;
//! - [order shuffling](crate::shuffle) ([`Sim::set_shuffle`]): effects and
//!   exclusive systems in a random order that keeps the declared conflicts, to
//!   find a dependence the declarations do not say;
//! - [cache verification](crate::verify) ([`Sim::set_cache_verification`]): every
//!   cache recomputed from scratch and compared.
//!
//! [`Sim::rewind_to`] puts the simulation back at an earlier state; a host's
//! timeline uses it to seek.
//!
//! Any error halts the simulation: a failed system or handler may have left a
//! half-applied tick, so further ticks are refused ([`TickError::Halted`]). A
//! command's refusal is not an error: it is a [`CommandOutcome::Rejected`] in the
//! log and the tick goes on.
//!
//! The rows of a [row system](crate::SystemSpec::decide_each) are the one place
//! a failure is contained: a row that returns an error or panics drops its own
//! output, unless [`SimConfig::strict`] is set.
//!
//! Any other panic is not caught: it unwinds out of [`Sim::step`], and what the
//! simulation holds then cannot be trusted. A command whose `apply` panics is
//! still written to the command log first, as rejected with
//! `engine.apply_panicked`, so that a replay of the run feeds it and fails at the
//! same place (ADR-018).

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use parva_det::RngStream;

use crate::attribution::{Attribution, Writer};
use crate::bus::EventHistoryTable;
use crate::calendar::{Calendar, CalendarError, Clock, Date, Day, TickInfo};
use crate::causality::{
    CausalityLog, CommandDecision, Decision, DecisionOutcome, EventDecision, EventFiring,
};
use crate::command::{
    CONTENT_SWAP_KIND, Command, CommandKey, CommandQueue, CommandRegistry, CommandRegistryError,
    CommandTicket, Denial, DenialValue, DynCommand, ENGINE_ISSUER, InternalEnvelope, Issuer,
    SubmitError, content_swap_payload,
};
use crate::effect::{
    ApplyCtx, EffectSink, Emitted, Origin, Outputs, PendingCommand, PendingEffect, Probe, Tally,
};
use crate::events::{EventError, EventHandler, EventHandlers, EventKind, event_identity};
use crate::invariant::{Invariant, InvariantRegistry, InvariantViolation};
use crate::ledger::{self, Ledger, Posting};
use crate::log::{CommandLog, CommandOutcome, CommandRecord, CommandSource, TickHash, TickHashLog};
use crate::notify::{Notes, Notification, NotificationBatch};
use crate::observe::{
    Boundary, LogMemory, Observers, SimMemory, Stage, SystemCounters, SystemSpan, TickObserver,
    TickPhase,
};
use crate::parallel::{
    MAX_THREADS, MIN_SIDE_ROWS, RowSplit, ThreadsError, Workers, worth_dispatching,
};
use crate::resource::{ContentSwap, Resource, ResourceSet, ResourceSetError, SwapError};
use crate::schedule::Slice;
use crate::shuffle::{Shuffle, entity_order, row_allocators, shuffle_effects, shuffle_exclusive};
use crate::system::{
    DecideCtx, DecideRun, Phase, ROW_FAILED_NOTIFICATION, RegisteredSystem, RegistryError,
    RowAbort, RowFailure, SystemError, SystemFn, SystemKey, SystemRegistry, SystemSpec,
};
use crate::verify::{CacheMismatch, Verifiable, Verification};
use crate::world::{Snapshot, World};

/// Log key of an internal command refused because its system asked for too many.
const INTERNAL_QUEUE_FULL: &str = "engine.internal_queue_full";
/// Log key of an internal command whose kind is not registered (a loaded world
/// queued it for another build).
const UNKNOWN_COMMAND: &str = "engine.unknown_command";
/// Log key of an internal command whose payload does not decode.
const UNDECODABLE_COMMAND: &str = "engine.undecodable_command";
/// Log key of a command whose `apply` panicked.
const APPLY_PANICKED: &str = "engine.apply_panicked";

/// Settings of a simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimConfig {
    /// World seed of the random streams. Not part of the hash: keep it with the save.
    pub seed: u64,
    /// The day of tick `0`.
    pub start_day: Day,
    /// Check invariants every this many ticks; `0` never checks on its own.
    pub invariant_interval: u64,
    /// Most events one tick may run; more means a handler loop.
    pub max_events_per_tick: u32,
    /// Most commands that may wait for their tick boundary.
    pub command_queue_capacity: u32,
    /// Most commands one decide system may ask for in one tick
    /// ([`EffectSink::command`]); the excess is refused. Apart from
    /// `command_queue_capacity` on purpose: that one depends on how fast the host
    /// hands commands over, this one only on the simulation. It does not apply to
    /// a [row system](crate::SystemSpec::decide_each), whose ceiling is its rows
    /// times [`ROW_COMMAND_LIMIT`](crate::ROW_COMMAND_LIMIT).
    pub internal_commands_per_system: u32,
    /// Whether the first row of a [row system](crate::SystemSpec::decide_each)
    /// that fails halts the simulation ([`TickError::Row`]) instead of dropping
    /// that row's output and going on. For tests, CI and laboratory runs, where a
    /// failure must not pass unnoticed: on in a build with debug assertions, off
    /// in a release build. It changes nothing while no row fails.
    pub strict: bool,
    /// Whether to keep the tick hash log.
    pub record_hashes: bool,
    /// Most notifications kept between two drains
    /// ([`Sim::drain_notifications`]); the oldest are dropped past it.
    pub max_notifications: u32,
    /// Most rows the `event_history` table keeps; the oldest are dropped past it.
    pub event_history_capacity: u32,
    /// Most records the command log keeps, the newest ones; `None` (the
    /// default) keeps every record. For long batch runs that must not grow.
    /// The state and its hashes do not depend on it. A run whose log dropped
    /// records ([`CommandLog::dropped`] above zero) has no replay: writing one
    /// is refused (`parva_save`), and so is a seek of a timeline that was
    /// recording when records dropped (`parva_host`).
    pub command_log_limit: Option<u32>,
}

impl Default for SimConfig {
    fn default() -> Self {
        SimConfig {
            seed: 0,
            start_day: Day(0),
            invariant_interval: 1,
            max_events_per_tick: 100_000,
            command_queue_capacity: 4096,
            internal_commands_per_system: 1024,
            strict: cfg!(debug_assertions),
            record_hashes: true,
            max_notifications: 1024,
            event_history_capacity: 4096,
            command_log_limit: None,
        }
    }
}

/// Errors while assembling a simulation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SimError {
    /// A system registration was refused.
    #[error(transparent)]
    System(#[from] RegistryError),
    /// An event handler registration was refused.
    #[error(transparent)]
    Event(#[from] EventError),
    /// A command registration was refused.
    #[error(transparent)]
    Command(#[from] CommandRegistryError),
    /// Two invariants share a name.
    #[error("an invariant named `{0}` is already registered")]
    DuplicateInvariant(&'static str),
    /// A system or handler declares a table the world does not have.
    #[error("`{owner}` declares table `{table}`, which the world does not have")]
    UnknownTable {
        /// The system or handler.
        owner: &'static str,
        /// The missing table.
        table: &'static str,
    },
    /// Two units or two columns of the ledger are stored under the same key.
    #[error("the ledger names `{first}` and `{second}` hash alike: rename one")]
    LedgerNameClash {
        /// One name.
        first: String,
        /// The other.
        second: String,
    },
    /// The world's event queue holds a kind without a handler.
    #[error("the world queues an event of kind {0:?}, which has no handler")]
    UnhandledQueuedEvent(EventKind),
    /// The start day or the world's tick has no date.
    #[error(transparent)]
    Calendar(#[from] CalendarError),
    /// A resource could not be registered.
    #[error(transparent)]
    Resource(#[from] ResourceSetError),
    /// A system or handler declares a resource nobody registered.
    #[error("`{owner}` declares resource `{resource}`, which was not registered")]
    UnknownResource {
        /// The system or handler.
        owner: &'static str,
        /// The missing resource.
        resource: &'static str,
    },
    /// Two verifiable caches share a name.
    #[error("a verifiable cache named `{0}` is already registered")]
    DuplicateVerifiable(&'static str),
}

/// Why [`Sim::rewind_to`] refused a state.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RewindError {
    /// The state was taken with other resources (another content): replaying
    /// from it would not reproduce what the simulation ran with.
    #[error("the state carries other resources than the simulation runs with")]
    ContentMismatch,
    /// The state has other tables than the simulation's.
    #[error("the state does not have the tables of this simulation")]
    TableMismatch,
}

/// Errors of running a tick. All of them halt the simulation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TickError {
    /// An earlier tick failed; the state cannot be trusted.
    #[error("the simulation is halted after an earlier error")]
    Halted,
    /// The tick has no date.
    #[error(transparent)]
    Calendar(#[from] CalendarError),
    /// A system or one of its effects failed.
    #[error("system `{name}` failed: {source}")]
    System {
        /// The system.
        name: &'static str,
        /// What went wrong.
        source: SystemError,
    },
    /// A row of a row system failed, in strict mode ([`SimConfig::strict`]).
    #[error("system `{name}` failed on row {row}: {failure}")]
    Row {
        /// The system.
        name: &'static str,
        /// The slot of the row.
        row: u32,
        /// What went wrong.
        failure: RowFailure,
    },
    /// An event handler failed.
    #[error("handler `{name}` failed on event kind {kind:?}: {source}")]
    Event {
        /// The handler.
        name: &'static str,
        /// The event kind.
        kind: EventKind,
        /// What went wrong.
        source: SystemError,
    },
    /// A command that declared [`Command::APPLY_NEVER_REFUSES`] refused in
    /// `apply` all the same. Nothing was kept to restore, so what it had written
    /// stays. The command is in the command log, as rejected, like any command
    /// that reached a boundary: a replay of the run fails the same way.
    #[error(
        "tick {tick}: command `{kind}` (issuer {issuer}, seq {seq}) refused in apply with `{key}` although it declares that it never does", issuer = .issuer.0
    )]
    CommandApplyRefused {
        /// The tick.
        tick: u64,
        /// Who issued the command.
        issuer: Issuer,
        /// Its sequence number.
        seq: u64,
        /// [`Command::KIND`].
        kind: &'static str,
        /// The localisation key of the refusal.
        key: String,
    },
    /// An event has no handler.
    #[error("event kind {0:?} has no handler")]
    UnhandledEvent(EventKind),
    /// The tick ran more events than allowed.
    #[error("tick {tick} ran more than {limit} events")]
    EventStorm {
        /// The tick.
        tick: u64,
        /// The configured limit.
        limit: u32,
    },
    /// A queued internal command cannot be read back (a damaged save).
    #[error("tick {tick}: a queued internal command is unreadable: {reason}")]
    InternalCommand {
        /// The tick.
        tick: u64,
        /// What is wrong with it.
        reason: String,
    },
    /// An invariant failed after the tick.
    #[error("after tick {tick}: {violation}")]
    Invariant {
        /// The tick that had just completed.
        tick: u64,
        /// The failed invariant.
        violation: InvariantViolation,
    },
    /// A system changed the event queue (scheduled, published or cancelled an
    /// event) without declaring event access, while order shuffling was on. The
    /// queue is shared state the shuffle has to keep in order, and it only knows
    /// what systems declare ([`Access::events`](crate::Access::events),
    /// [`Access::schedules`](crate::Access::schedules)).
    #[error(
        "after tick {tick}'s stage of system `{system}`: it changes the event queue but declares no event access"
    )]
    UndeclaredEventAccess {
        /// The tick.
        tick: u64,
        /// The system.
        system: &'static str,
    },
    /// A cache disagrees with its recomputation (development mode, see
    /// [`Sim::set_cache_verification`]).
    #[error("after tick {tick}: cache `{cache}` is wrong: {detail}")]
    CacheMismatch {
        /// The tick that had just completed.
        tick: u64,
        /// The cache.
        cache: String,
        /// What differs.
        detail: String,
    },
}

/// What one tick did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickReport {
    /// The tick that completed.
    pub tick: u64,
    /// The world hash after it.
    pub hash: u64,
    /// Commands applied.
    pub commands_applied: u32,
    /// Commands refused at the boundary.
    pub commands_rejected: u32,
    /// Scheduled events run.
    pub events_run: u32,
    /// Decide systems run.
    pub decide_systems_run: u32,
    /// Effects applied.
    pub effects_applied: u32,
    /// Exclusive systems run.
    pub exclusive_systems_run: u32,
}

/// Collects systems, handlers, commands and invariants, then builds a [`Sim`].
pub struct SimBuilder {
    config: SimConfig,
    calendar: Arc<dyn Calendar>,
    systems: SystemRegistry,
    handlers: EventHandlers,
    commands: CommandRegistry,
    invariants: InvariantRegistry,
    resources: ResourceSet,
    verification: Verification,
}

impl SimBuilder {
    /// Builder for a simulation that keeps time with `calendar`.
    pub fn new(calendar: Arc<dyn Calendar>) -> SimBuilder {
        SimBuilder {
            config: SimConfig::default(),
            calendar,
            systems: SystemRegistry::new(),
            handlers: EventHandlers::new(),
            commands: CommandRegistry::new(),
            invariants: InvariantRegistry::new(),
            resources: ResourceSet::new(),
            verification: Verification::default(),
        }
    }

    /// Replaces the settings.
    #[must_use]
    pub fn config(mut self, config: SimConfig) -> SimBuilder {
        self.config = config;
        self
    }

    /// Sets the world seed.
    #[must_use]
    pub fn seed(mut self, seed: u64) -> SimBuilder {
        self.config.seed = seed;
        self
    }

    /// Sets the day of tick `0`.
    #[must_use]
    pub fn start_day(mut self, day: Day) -> SimBuilder {
        self.config.start_day = day;
        self
    }

    /// Registers a system.
    pub fn add_system(&mut self, spec: SystemSpec) -> Result<&mut SimBuilder, SimError> {
        self.systems.add(spec)?;
        Ok(self)
    }

    /// Registers an event handler.
    pub fn add_event_handler(
        &mut self,
        handler: EventHandler,
    ) -> Result<&mut SimBuilder, SimError> {
        self.handlers.add(handler)?;
        Ok(self)
    }

    /// Adds a subscriber to an event kind: several parties may listen to one
    /// kind, each with its own access and optional filter, and they run in the
    /// order they were added. [`add_event_handler`](SimBuilder::add_event_handler)
    /// is the one-handler form.
    pub fn subscribe(&mut self, subscriber: EventHandler) -> Result<&mut SimBuilder, SimError> {
        self.handlers.subscribe(subscriber)?;
        Ok(self)
    }

    /// Declares a table column that holds a row reference of a table another
    /// column picks (see [`RowColumn`](crate::RowColumn)): the save side
    /// reads it with [`EventHandlers::row_columns`].
    pub fn declare_row_column(
        &mut self,
        column: crate::payload::RowColumn,
    ) -> Result<&mut SimBuilder, SimError> {
        self.handlers.declare_row_column(column)?;
        Ok(self)
    }

    /// What every kind declared about its event payload, for the save side.
    pub fn event_handlers(&self) -> &EventHandlers {
        &self.handlers
    }

    /// The command types registered so far, with what each declared about its
    /// payload, for the save side.
    pub fn command_registry(&self) -> &CommandRegistry {
        &self.commands
    }

    /// Registers command type `C`.
    pub fn register_command<C: Command>(&mut self) -> Result<&mut SimBuilder, SimError> {
        self.commands.register::<C>()?;
        Ok(self)
    }

    /// Registers a [resource](crate::resource): shared, immutable game data the
    /// systems that declare it can read. [`build`](SimBuilder::build) binds the
    /// registered resources to the world, replacing any it came with.
    pub fn resource<R: Resource>(&mut self, value: Arc<R>) -> Result<&mut SimBuilder, SimError> {
        self.resources.insert(value)?;
        Ok(self)
    }

    /// Registers a cache that can recompute itself, checked when cache
    /// verification is on ([`Sim::set_cache_verification`]).
    pub fn add_verifiable(&mut self, cache: Verifiable) -> Result<&mut SimBuilder, SimError> {
        let name = cache.name();
        if !self.verification.add(cache) {
            return Err(SimError::DuplicateVerifiable(name));
        }
        Ok(self)
    }

    /// Registers an invariant.
    pub fn add_invariant(&mut self, invariant: Invariant) -> Result<&mut SimBuilder, SimError> {
        if !self.invariants.add(invariant) {
            return Err(SimError::DuplicateInvariant(invariant.name()));
        }
        Ok(self)
    }

    /// Keeps the books of `ledger`: its invariants (`ledger.conservation` and
    /// `ledger.lines`, see [`crate::ledger`]) are checked like the registered
    /// ones, every [`SimConfig::invariant_interval`] ticks. The tables of a
    /// second call join those of the first. [`build`](SimBuilder::build) fails
    /// when the world lacks one of them.
    pub fn add_ledger(&mut self, ledger: Ledger) -> &mut SimBuilder {
        self.invariants.add_ledger(ledger);
        self
    }

    /// Builds the simulation around `world`, resuming at the world's tick.
    /// Fails when a declared table is missing from the world or a queued event
    /// has no handler.
    pub fn build(self, mut world: World) -> Result<Sim, SimError> {
        let known: Vec<&'static str> = world.table_names().collect();
        let declared = self
            .systems
            .iter()
            .map(|system| (system.name(), system.access()))
            .chain(
                self.handlers
                    .iter()
                    .map(|handler| (handler.name(), handler.access())),
            );
        for (owner, access) in declared {
            if let Some(table) = access.tables().find(|t| !known.contains(t)) {
                return Err(SimError::UnknownTable { owner, table });
            }
            if let Some(resource) = access
                .resources()
                .iter()
                .copied()
                .find(|name| !self.resources.contains(name))
            {
                return Err(SimError::UnknownResource { owner, resource });
            }
        }
        if let Some(table) = self
            .invariants
            .ledger()
            .and_then(|ledger| ledger.missing_table(&world))
        {
            return Err(SimError::UnknownTable {
                owner: "ledger",
                table,
            });
        }
        if let Some((first, second)) = self
            .invariants
            .ledger()
            .and_then(|ledger| ledger.name_clash(&world))
        {
            return Err(SimError::LedgerNameClash { first, second });
        }
        // Internal-lane commands waiting in a loaded world are not events a
        // handler runs.
        if let Some(event) = world.events().iter().find(|event| {
            event.kind != EventKind::INTERNAL_COMMAND && !self.handlers.contains(event.kind)
        }) {
            return Err(SimError::UnhandledQueuedEvent(event.kind));
        }
        let clock = Clock::new(self.calendar, self.config.start_day);
        for system in self.systems.iter() {
            system
                .schedule()
                .validate_in(clock.calendar())
                .map_err(|source| RegistryError::Schedule {
                    name: system.name(),
                    source,
                })?;
        }
        clock.info_at(world.tick())?;
        world.bind_resources(self.resources);
        // The simulation's history starts here, whatever the world was copied from.
        world.set_logged_commands(0);
        let notes = Notes::new(self.config.max_notifications);
        let mut command_log = CommandLog::new();
        command_log.set_limit(self.config.command_log_limit);
        let counters = vec![SystemCounters::default(); self.systems.len()];
        Ok(Sim {
            counters,
            world,
            notes,
            config: self.config,
            clock,
            systems: self.systems,
            handlers: self.handlers,
            commands: self.commands,
            invariants: self.invariants,
            queue: CommandQueue::default(),
            command_log,
            hash_log: TickHashLog::new(),
            observers: Observers::default(),
            halted: false,
            attribution: Attribution::default(),
            causality: None,
            shuffle: None,
            probe: None,
            verification: self.verification,
            workers: None,
            dispatch_threshold: MIN_SIDE_ROWS,
        })
    }
}

/// A running simulation. See the [module docs](self).
pub struct Sim {
    world: World,
    config: SimConfig,
    clock: Clock,
    systems: SystemRegistry,
    handlers: EventHandlers,
    commands: CommandRegistry,
    invariants: InvariantRegistry,
    queue: CommandQueue,
    command_log: CommandLog,
    hash_log: TickHashLog,
    observers: Observers,
    notes: Notes,
    halted: bool,
    attribution: Attribution,
    causality: Option<CausalityLog>,
    shuffle: Option<Shuffle>,
    probe: Option<Probe>,
    verification: Verification,
    /// By registration index. Not state.
    counters: Vec<SystemCounters>,
    /// The worker threads of the decide phase; `None` on one thread.
    workers: Option<Workers>,
    /// See [`Sim::set_dispatch_threshold`]. Not state.
    dispatch_threshold: u64,
}

impl std::fmt::Debug for Sim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sim")
            .field("tick", &self.world.tick())
            .field("halted", &self.halted)
            .field("observed", &self.observers.is_installed())
            .finish_non_exhaustive()
    }
}

impl Sim {
    /// The world, read-only.
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Takes a snapshot of the current state.
    pub fn snapshot(&self) -> Snapshot {
        self.world.snapshot()
    }

    /// Consumes the simulation and returns its world.
    pub fn into_world(self) -> World {
        self.world
    }

    /// The tick the simulation is at (ticks completed so far).
    pub fn tick(&self) -> u64 {
        self.world.tick()
    }

    /// The settings.
    pub fn config(&self) -> &SimConfig {
        &self.config
    }

    /// The clock mapping ticks to dates.
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// The date of the current tick.
    pub fn date(&self) -> Result<Date, CalendarError> {
        self.clock.date_at(self.world.tick())
    }

    /// The registered systems.
    pub fn systems(&self) -> &SystemRegistry {
        &self.systems
    }

    /// The balances whose books the tick checks, as
    /// [`SimBuilder::add_ledger`] registered them; `None` without a ledger.
    pub fn ledger(&self) -> Option<&Ledger> {
        self.invariants.ledger()
    }

    /// The subscribers of every event kind, and the payload layouts they declared
    /// ([`EventHandlers::payload_schema`]): what a save needs to rewrite the
    /// references of queued events.
    pub fn event_handlers(&self) -> &EventHandlers {
        &self.handlers
    }

    /// What each system decided and what became of it (see [`SystemCounters`]),
    /// in registration order: the entry at [`RegisteredSystem::id`] is that
    /// system's. They start at zero and are set back to zero by
    /// [`Sim::rewind_to`].
    pub fn counters(&self) -> &[SystemCounters] {
        &self.counters
    }

    /// Changes [`SimConfig::strict`] of this simulation, from the next tick on.
    pub fn set_strict(&mut self, strict: bool) {
        self.config.strict = strict;
    }

    /// Takes the notifications raised since the last drain, oldest first, and
    /// how many were dropped to the bound. They are not state: the world, its
    /// hash and its saves do not know them.
    pub fn drain_notifications(&mut self) -> NotificationBatch {
        self.notes.drain()
    }

    /// Number of notifications waiting for a drain.
    pub fn pending_notifications(&self) -> usize {
        self.notes.len()
    }

    /// The registered command types.
    pub fn command_registry(&self) -> &CommandRegistry {
        &self.commands
    }

    /// Installs `observer`, which is told where every system's work begins and
    /// ends from the next tick on. Returns the observer it replaces. The
    /// observer cannot change the simulation: state, tick results and hashes are
    /// the same with and without one.
    pub fn set_observer(
        &mut self,
        observer: Box<dyn TickObserver>,
    ) -> Option<Box<dyn TickObserver>> {
        self.observers.replace(Some(observer))
    }

    /// Removes and returns the installed observer.
    pub fn take_observer(&mut self) -> Option<Box<dyn TickObserver>> {
        self.observers.replace(None)
    }

    /// Whether an observer is installed.
    pub fn has_observer(&self) -> bool {
        self.observers.is_installed()
    }

    /// Switches [write attribution](crate::attribution) on or off. Turning it on
    /// takes the world as it is as the starting point: nothing written before
    /// is attributed. Turning it off forgets everything it recorded.
    pub fn set_attribution(&mut self, on: bool) {
        if on {
            self.attribution.enable(&self.world);
        } else {
            self.attribution.disable();
        }
    }

    /// Whether write attribution is on.
    pub fn attribution_enabled(&self) -> bool {
        self.attribution.is_on()
    }

    /// Who wrote the cell at (`table`, slot `row`, `column`) last, and in which
    /// tick. `None` when nothing wrote it since attribution started
    /// ([`Sim::attribution_since`]), or when attribution is off. `$generations`
    /// and `$links` name the slot allocator's columns.
    pub fn last_writer(&self, table: &str, row: u32, column: &str) -> Option<(u64, Writer)> {
        self.attribution.last_writer(table, row, column)
    }

    /// The tick attribution started at (or restarted at, after a rewind): the
    /// cells it has no writer for were not written since.
    pub fn attribution_since(&self) -> u64 {
        self.attribution.since()
    }

    /// How many cells have a recorded writer.
    pub fn attributed_cells(&self) -> usize {
        self.attribution.recorded()
    }

    /// Whether the bound on recorded cells
    /// ([`MAX_ATTRIBUTED_CELLS`](crate::MAX_ATTRIBUTED_CELLS)) was reached, so
    /// that some cells written since have no writer.
    pub fn attribution_truncated(&self) -> bool {
        self.attribution.truncated()
    }

    /// Switches the [causality log](crate::causality) on with a ring of
    /// `capacity` records (clamped to `1..=`[`MAX_CAUSALITY_CAPACITY`](crate::MAX_CAUSALITY_CAPACITY)),
    /// or off with `None`, which forgets the records. Switching it on again
    /// while it is on keeps the log it has.
    pub fn set_causality(&mut self, capacity: Option<usize>) {
        match capacity {
            Some(capacity) if self.causality.is_none() => {
                self.causality = Some(CausalityLog::new(capacity));
            }
            Some(_) => {}
            None => self.causality = None,
        }
    }

    /// The causality log, when it is on.
    pub fn causality(&self) -> Option<&CausalityLog> {
        self.causality.as_ref()
    }

    /// Switches [order shuffling](crate::shuffle) on or off (`None`).
    pub fn set_shuffle(&mut self, shuffle: Option<Shuffle>) {
        self.shuffle = shuffle;
    }

    /// Installs a [`Probe`] (or takes it away) that the systems, effects,
    /// handlers and commands of the next ticks may report to. It changes nothing
    /// of what they do.
    pub fn set_probe(&mut self, probe: Option<Probe>) {
        self.probe = probe;
    }

    /// The order shuffling in force.
    pub fn shuffle(&self) -> Option<Shuffle> {
        self.shuffle
    }

    /// Runs the decide systems of the next ticks on `threads` threads (see the
    /// [module docs](self)); `1`, the default, runs them on the caller's thread
    /// and keeps none. Above `1` the simulation owns that many worker threads.
    /// Each due system is one task, and each row of a
    /// [row system](crate::SystemSpec::decide_each) is one of its own, so a tick
    /// is no faster than its longest whole system or longest row.
    ///
    /// Handing work to the threads costs tens to hundreds of microseconds a
    /// tick, so the systems go to them only in a tick whose due decide systems
    /// declare tables with at least 16384 rows beside those of the system with
    /// the most (a staggered system counts its share of them). The rows of a row
    /// system are split, in such a tick or not, when it runs two or more of them
    /// and the tables it declares hold at least 16384 live rows, all of them. A
    /// smaller tick stays on the caller's thread. Only rows count: systems that
    /// compute long over few rows run one after the other. A tick on the threads
    /// can still be slower than on one. Every tick stays on the caller's thread
    /// while a [`Probe`] is installed ([`Sim::set_probe`]): what it is told
    /// depends on the order.
    ///
    /// A decide system on a worker finds nothing the caller's thread keeps for
    /// itself: its thread locals, a log subscriber set for that thread only. Do
    /// not hold the lock of a standard stream across a step: a system that
    /// writes to it would wait for the caller, which waits for the system.
    ///
    /// # Errors
    ///
    /// [`ThreadsError`] for a number outside `1..=`[`MAX_THREADS`], or when the
    /// threads cannot be started. The simulation keeps what it had.
    pub fn set_threads(&mut self, threads: u32) -> Result<(), ThreadsError> {
        if !(1..=MAX_THREADS).contains(&threads) {
            return Err(ThreadsError::OutOfRange(threads));
        }
        if threads != self.threads() {
            self.workers = match threads {
                1 => None,
                _ => Some(Workers::new(threads)?),
            };
        }
        Ok(())
    }

    /// The threads the decide systems run on.
    pub fn threads(&self) -> u32 {
        self.workers.as_ref().map_or(1, Workers::threads)
    }

    /// **For tests.** Replaces the rows a tick needs beside its largest system
    /// to go to the worker threads, and a row system needs in its tables to split
    /// its rows (16384, see [`Sim::set_threads`]); with `0` every tick with two
    /// or more due decide systems goes there, and so does every run of two or
    /// more rows. A test of a small game uses it to run its systems side by side
    /// at all. It chooses only where the systems run: it is not state, and no
    /// result, hash, save or replay depends on it. It does nothing on one thread.
    /// Not a setting for players: nothing in the engine's command line or
    /// configuration reaches it.
    #[doc(hidden)]
    pub fn set_dispatch_threshold(&mut self, rows: u64) {
        self.dispatch_threshold = rows;
    }

    /// Verifies the caches (see [`crate::verify`]) after every `every`-th tick;
    /// `0` switches it off.
    pub fn set_cache_verification(&mut self, every: u64) {
        self.verification.set_every(every);
    }

    /// The interval of cache verification; `0` when it is off.
    pub fn cache_verification(&self) -> u64 {
        self.verification.every()
    }

    /// Verifies every cache now, whatever the interval.
    pub fn verify_caches(&self) -> Result<(), CacheMismatch> {
        self.verification.check(&self.world)
    }

    /// Puts the simulation back at `world`, a state taken from this simulation
    /// earlier (a clone of [`Sim::world`] at an earlier tick), with the
    /// idempotency state of that moment (`applied_seqs`, from
    /// [`Sim::applied_seqs`]).
    ///
    /// `commands` and `hashes` are the command log and the tick hash log as they
    /// stood at that state (the entries of the ticks before it, as the caller kept
    /// them: the state may be ahead of the simulation as well as behind it); the
    /// simulation takes them as its logs. The state knows how many records its
    /// history has: what `commands` and the limit leave out of them is counted
    /// in [`CommandLog::dropped`].
    ///
    /// Everything that belongs to the ticks after it is dropped: the commands
    /// still waiting for a boundary, the notifications waiting for a drain, the
    /// causality records of those ticks, the [counters](Sim::counters), and the
    /// attribution (which restarts at `world`'s tick,
    /// [`Sim::attribution_since`]). A simulation that halted is running again.
    /// The observer, the settings and the development tools stay as they are.
    ///
    /// A replay from here, the external commands of the log fed back before the
    /// boundary each ran at, reaches the same states and hashes the first run did.
    ///
    /// # Errors
    ///
    /// The state must come from this simulation's own build: the same tables and
    /// the same resources (by fingerprint). The simulation is left as it was
    /// when it refuses.
    pub fn rewind_to(
        &mut self,
        world: &World,
        applied_seqs: &[(Issuer, u64)],
        commands: &[(CommandRecord, CommandSource)],
        hashes: &[TickHash],
    ) -> Result<(), RewindError> {
        if !world.table_names().eq(self.world.table_names()) {
            return Err(RewindError::TableMismatch);
        }
        if world.resource_fingerprints() != self.world.resource_fingerprints() {
            return Err(RewindError::ContentMismatch);
        }
        let tick = world.tick();
        self.world = world.clone();
        self.queue = CommandQueue::default();
        for (issuer, seq) in applied_seqs {
            self.queue.restore_applied_seq(*issuer, *seq);
        }
        self.command_log = CommandLog::from_sourced(
            commands
                .iter()
                // The records before the state, and the content swaps made at its
                // own boundary: a swap comes before the commands of its tick, so
                // the state taken after it carries the swapped resources (checked
                // above) and its record belongs to the history behind the state.
                .filter(|(record, source)| {
                    record.tick < tick || (record.tick == tick && *source == CommandSource::Engine)
                })
                .cloned()
                .collect(),
        );
        self.command_log.set_limit(self.config.command_log_limit);
        // The records given may be what a bounded log still showed.
        self.command_log.raise_total(self.world.logged_commands());
        self.world.set_logged_commands(self.command_log.total());
        let mut log = TickHashLog::new();
        for entry in hashes.iter().filter(|entry| entry.tick < tick) {
            log.push(*entry);
        }
        self.hash_log = log;
        self.notes = Notes::new(self.config.max_notifications);
        self.halted = false;
        self.counters.fill(SystemCounters::default());
        self.attribution.rebase(&self.world);
        if let Some(log) = self.causality.as_mut() {
            log.truncate_from(tick);
        }
        Ok(())
    }

    /// Whether `swap` could be applied now (see [`Sim::apply_content_swap`]):
    /// nothing changes. A host calls it before it commits to a swap elsewhere,
    /// so that the application cannot fail afterwards.
    ///
    /// # Errors
    ///
    /// As [`Sim::apply_content_swap`].
    pub fn check_content_swap(&self, swap: &ContentSwap) -> Result<(), SwapError> {
        if self.halted {
            return Err(SwapError::Halted);
        }
        self.world.check_swap(swap)
    }

    /// Replaces resources at the current tick boundary: before the commands of
    /// the tick that runs next, which is what makes it replayable. The swap is
    /// written to the command log as a record of kind
    /// [`CONTENT_SWAP_KIND`] from
    /// [`CommandSource::Engine`], carrying its fingerprint; its `seq` is the
    /// number of swaps before it. Commands waiting in the queue are untouched and
    /// run, at their ticks, with the new resources.
    ///
    /// Resources are not state, so the swap itself moves no world hash; what the
    /// new values make later ticks compute does. Snapshots taken before the swap
    /// keep the resources they were taken with.
    ///
    /// # Errors
    ///
    /// [`SwapError`]: the simulation is halted, or the swap names a resource
    /// twice, one the simulation does not have, or gives one a value of another
    /// type. Nothing changes then.
    pub fn apply_content_swap(&mut self, swap: ContentSwap) -> Result<(), SwapError> {
        self.check_content_swap(&swap)?;
        self.world.swap_resources(&swap);
        let seq = self.command_log.engine_total();
        self.log_command(
            CommandRecord {
                tick: self.world.tick(),
                issuer: ENGINE_ISSUER,
                seq,
                kind: CONTENT_SWAP_KIND.to_owned(),
                payload: content_swap_payload(&swap.fingerprint()),
                outcome: CommandOutcome::Applied,
            },
            CommandSource::Engine,
        );
        Ok(())
    }

    /// Logs a command, and notes in the world how long its history now is.
    fn log_command(&mut self, record: CommandRecord, source: CommandSource) {
        self.command_log.push(record, source);
        self.world.set_logged_commands(self.command_log.total());
    }

    /// Whether an error stopped the simulation.
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// Every command that reached a tick boundary (the newest ones, under
    /// [`SimConfig::command_log_limit`]).
    pub fn command_log(&self) -> &CommandLog {
        &self.command_log
    }

    /// Changes [`SimConfig::command_log_limit`] of this simulation. Records past
    /// a new limit are dropped at once.
    pub fn set_command_log_limit(&mut self, limit: Option<u32>) {
        self.config.command_log_limit = limit;
        self.command_log.set_limit(limit);
    }

    /// The bytes the state and the logs hold (see [`SimMemory`]). Reads the
    /// relation columns: a report to ask for now and then, not every tick.
    pub fn memory(&self) -> SimMemory {
        SimMemory {
            world: self.world.memory(),
            logs: LogMemory {
                command_records: self.command_log.len() as u64,
                command_records_dropped: self.command_log.dropped(),
                command_bytes: self.command_log.memory_bytes(),
                tick_hashes: self.hash_log.len() as u64,
                tick_hash_bytes: self.hash_log.memory_bytes(),
            },
        }
    }

    /// The world hash after every completed tick.
    pub fn hash_log(&self) -> &TickHashLog {
        &self.hash_log
    }

    /// Number of commands waiting for their tick boundary.
    pub fn pending_commands(&self) -> usize {
        self.queue.len()
    }

    /// The highest applied `seq` of every issuer that has had a command applied,
    /// in issuer order: the idempotency state a save must carry.
    pub fn applied_seqs(&self) -> Vec<(Issuer, u64)> {
        self.queue.applied_seqs()
    }

    /// Restores one issuer's high-water mark after loading a save.
    pub fn restore_applied_seq(&mut self, issuer: Issuer, seq: u64) {
        self.queue.restore_applied_seq(issuer, seq);
    }

    /// Runs the invariants now.
    pub fn check_invariants(&self) -> Result<(), InvariantViolation> {
        self.invariants.check(&self.world)
    }

    /// Pre-validates `command` against the current state without queueing it:
    /// what a UI calls to disable a button and explain why.
    pub fn can_submit<C: Command>(&self, issuer: Issuer, command: &C) -> Result<(), Denial> {
        command.validate(&self.world.snapshot(), issuer)
    }

    /// Submits a command for the next tick boundary.
    pub fn submit<C: Command>(
        &mut self,
        issuer: Issuer,
        seq: u64,
        command: C,
    ) -> Result<CommandTicket, SubmitError> {
        self.submit_at(self.tick(), issuer, seq, command)
    }

    /// Submits a command for the boundary of `tick` (not in the past).
    /// Pre-validates against the current state; the authoritative check
    /// happens when the boundary is reached.
    pub fn submit_at<C: Command>(
        &mut self,
        tick: u64,
        issuer: Issuer,
        seq: u64,
        command: C,
    ) -> Result<CommandTicket, SubmitError> {
        if !self.commands.contains(C::KIND) {
            return Err(SubmitError::UnregisteredKind(C::KIND.to_owned()));
        }
        self.check_submittable(tick)?;
        command.validate(&self.world.snapshot(), issuer)?;
        self.enqueue(tick, issuer, seq, Box::new(command))
    }

    /// Queues a command rebuilt from a log record, at the record's tick,
    /// **without** pre-validation: the log only holds commands that were
    /// accepted once, and the state at submission time is not the state now.
    /// The authoritative check still runs at the boundary.
    pub fn submit_record(&mut self, record: &CommandRecord) -> Result<CommandTicket, SubmitError> {
        let command = self
            .commands
            .decode(&record.kind, &record.payload)
            .map_err(|_| SubmitError::UnregisteredKind(record.kind.clone()))?;
        self.check_submittable(record.tick)?;
        self.enqueue(record.tick, record.issuer, record.seq, command)
    }

    /// Queues commands rebuilt from log records for a **replay**, at their
    /// records' ticks, without pre-validation **and without the idempotency
    /// check** of [`Sim::submit_record`].
    ///
    /// A command is accepted once, when it is submitted, and the check that makes
    /// it idempotent is against what was applied *by then*. A replay feeds the
    /// commands at their boundaries instead, by which time a command with a higher
    /// `seq` of the same issuer may have run first (the issuer queued `seq 1` for
    /// a late tick and `seq 2` for an early one): the records were all accepted,
    /// so the check must not turn them away now. What is applied still counts:
    /// after a record runs, its issuer's mark is where it was.
    ///
    /// Needs nothing else waiting for a boundary (a replay has just rewound, or
    /// feeds one tick at a time); with other commands queued it falls back to
    /// [`Sim::submit_record`], idempotency check included.
    ///
    /// # Errors
    ///
    /// As [`Sim::submit_record`], minus `Stale`.
    pub fn submit_replay(&mut self, records: &[&CommandRecord]) -> Result<(), SubmitError> {
        if self.queue.len() != 0 {
            for record in records {
                self.submit_record(record)?;
            }
            return Ok(());
        }
        let marks = self.queue.applied_seqs();
        let mut fresh = CommandQueue::default();
        let issuers: BTreeSet<Issuer> = records.iter().map(|record| record.issuer).collect();
        for (issuer, seq) in &marks {
            if !issuers.contains(issuer) {
                fresh.restore_applied_seq(*issuer, *seq);
            }
        }
        std::mem::swap(&mut self.queue, &mut fresh);
        let mut result = Ok(());
        for record in records {
            if let Err(error) = self.submit_record(record) {
                result = Err(error);
                break;
            }
        }
        // The marks of the issuers that were left out come back: the commands
        // are queued, so the check no longer matters, and the mark must not
        // be lower once they have run.
        for (issuer, seq) in marks {
            if issuers.contains(&issuer) {
                self.queue.restore_applied_seq(issuer, seq);
            }
        }
        result
    }

    fn check_submittable(&self, tick: u64) -> Result<(), SubmitError> {
        if self.halted {
            return Err(SubmitError::Halted);
        }
        if tick < self.tick() {
            return Err(SubmitError::InThePast {
                requested: tick,
                current: self.tick(),
            });
        }
        Ok(())
    }

    fn enqueue(
        &mut self,
        tick: u64,
        issuer: Issuer,
        seq: u64,
        command: Box<dyn DynCommand>,
    ) -> Result<CommandTicket, SubmitError> {
        let capacity = usize::try_from(self.config.command_queue_capacity).unwrap_or(usize::MAX);
        self.queue
            .push(CommandKey { tick, issuer, seq }, command, capacity)?;
        Ok(CommandTicket { tick, issuer, seq })
    }

    /// Runs `ticks` ticks, stopping at the first error.
    pub fn run(&mut self, ticks: u64) -> Result<(), TickError> {
        for _ in 0..ticks {
            self.step()?;
        }
        Ok(())
    }

    /// Runs until the simulation is at `tick`.
    pub fn run_until(&mut self, tick: u64) -> Result<(), TickError> {
        while self.tick() < tick {
            self.step()?;
        }
        Ok(())
    }

    /// Runs one tick.
    pub fn step(&mut self) -> Result<TickReport, TickError> {
        if self.halted {
            return Err(TickError::Halted);
        }
        let result = self.run_tick();
        if result.is_err() {
            self.halted = true;
        }
        result
    }

    fn run_tick(&mut self) -> Result<TickReport, TickError> {
        let tick = self.world.tick();
        let info = self.clock.info_at(tick)?;
        let mut report = TickReport {
            tick,
            hash: 0,
            commands_applied: 0,
            commands_rejected: 0,
            events_run: 0,
            decide_systems_run: 0,
            effects_applied: 0,
            exclusive_systems_run: 0,
        };

        self.observers.tick(tick, Boundary::Begin);
        // The month of the ledger's lines ends before anything of the new one.
        if info.date.day == 1 {
            ledger::close_period(&mut self.world, self.invariants.ledger());
        }
        self.attribution.mark(&self.world, tick, Writer::Engine);
        self.observers.phase(TickPhase::Commands, Boundary::Begin);
        self.run_commands(&info, &mut report)?;
        self.observers.phase(TickPhase::Commands, Boundary::End);
        self.observers.phase(TickPhase::Events, Boundary::Begin);
        self.run_events(&info, &mut report)?;
        self.observers.phase(TickPhase::Events, Boundary::End);
        self.run_systems(&info, &mut report)?;

        self.observers.phase(TickPhase::Invariants, Boundary::Begin);
        self.world.advance_tick();
        let interval = self.config.invariant_interval;
        if interval != 0 && self.world.tick().is_multiple_of(interval) {
            self.invariants
                .check(&self.world)
                .map_err(|violation| TickError::Invariant { tick, violation })?;
        }
        self.observers.phase(TickPhase::Invariants, Boundary::End);
        self.observers.phase(TickPhase::Hash, Boundary::Begin);
        report.hash = self.world.hash();
        self.observers.phase(TickPhase::Hash, Boundary::End);
        if self.verification.due(self.world.tick()) {
            self.verification
                .check(&self.world)
                .map_err(|mismatch| TickError::CacheMismatch {
                    tick,
                    cache: mismatch.cache,
                    detail: mismatch.detail,
                })?;
        }
        if self.config.record_hashes {
            self.hash_log.push(TickHash {
                tick,
                hash: report.hash,
            });
        }
        self.observers.tick(tick, Boundary::End);
        Ok(report)
    }

    fn run_commands(&mut self, info: &TickInfo, report: &mut TickReport) -> Result<(), TickError> {
        // External lane: what reached the engine from outside.
        while let Some((key, command)) = self.queue.pop_due(info.tick) {
            let origin = Origin::command(key.issuer, key.seq);
            self.run_command(
                info,
                key,
                command.as_ref(),
                origin,
                CommandSource::External,
                report,
            )?;
        }
        // Internal lane: what decide systems asked for in the previous tick.
        // How many commands of each (system, issuer) have come up so far.
        let mut asked: BTreeMap<(SystemKey, Issuer), u64> = BTreeMap::new();
        while let Some((handle, payload)) = self.world.pop_due_internal(info.tick) {
            let envelope = InternalEnvelope::decode(&payload).map_err(|source| {
                TickError::InternalCommand {
                    tick: info.tick,
                    reason: source.to_string(),
                }
            })?;
            let system = SystemKey(envelope.system);
            let count = asked.entry((system, envelope.issuer)).or_default();
            let origin = Origin::internal_command(system, envelope.issuer, *count);
            *count += 1;
            let source = CommandSource::Internal { system };
            let key = CommandKey {
                tick: handle.tick,
                issuer: envelope.issuer,
                seq: handle.order_key,
            };
            let decoded: Result<Box<dyn DynCommand>, &'static str> = if envelope.overflow {
                Err(INTERNAL_QUEUE_FULL)
            } else {
                self.commands
                    .decode(&envelope.kind, &envelope.payload)
                    .map_err(|error| match error {
                        CommandRegistryError::UnknownKind(_) => UNKNOWN_COMMAND,
                        _ => UNDECODABLE_COMMAND,
                    })
            };
            match decoded {
                Ok(command) => {
                    self.run_command(info, key, command.as_ref(), origin, source, report)?;
                }
                Err(reason) => {
                    report.commands_rejected += 1;
                    self.count_rejected(source);
                    if let Some(log) = self.causality.as_mut() {
                        log.push(
                            info.tick,
                            Decision::Command(CommandDecision {
                                issuer: key.issuer,
                                seq: key.seq,
                                kind: envelope.kind.clone(),
                                source,
                                payload: envelope.payload.clone(),
                                outcome: DecisionOutcome::Rejected(Denial::new(reason)),
                                rng: origin.coord(),
                                rng_calls: 0,
                            }),
                        );
                    }
                    self.log_command(
                        CommandRecord {
                            tick: key.tick,
                            issuer: key.issuer,
                            seq: key.seq,
                            kind: envelope.kind,
                            payload: envelope.payload,
                            outcome: CommandOutcome::Rejected {
                                key: reason.to_owned(),
                            },
                        },
                        source,
                    );
                }
            }
        }
        Ok(())
    }

    /// Validates and applies one command, and logs what came of it.
    fn run_command(
        &mut self,
        info: &TickInfo,
        key: CommandKey,
        command: &dyn DynCommand,
        origin: Origin,
        source: CommandSource,
        report: &mut TickReport,
    ) -> Result<(), TickError> {
        let snapshot = self.world.snapshot();
        let checked = command.dyn_validate(&snapshot, key.issuer);
        // Release the snapshot first: while it lives, every write copies a chunk.
        drop(snapshot);
        let keep = self.causality.is_some();
        // What the causality log keeps: the whole refusal, and the draws taken.
        let mut refusal: Option<Denial> = None;
        let mut draws = 0u32;
        // Set when a command refused although it declared it never does.
        let mut broken_promise: Option<TickError> = None;
        let outcome = match checked {
            Err(denial) if keep => {
                let outcome = CommandOutcome::Rejected {
                    key: denial.key.clone(),
                };
                refusal = Some(denial);
                outcome
            }
            Err(denial) => CommandOutcome::Rejected { key: denial.key },
            Ok(()) => {
                // A failed `apply` may have written before it refused; keep the
                // pre-command state (a pointer copy) to restore. While it lives
                // every write copies a chunk, so a command that does not refuse
                // here goes without it.
                let backup = (!command.dyn_apply_never_refuses()).then(|| self.world.clone());
                // A refused command takes its notifications with it.
                let mut raised = Notes::new(self.config.max_notifications);
                // A panic is let through, but only once the command is on
                // record: a replay has to feed it to reach the same panic.
                let applied = catch_unwind(AssertUnwindSafe(|| {
                    let journal = journal_of(&mut self.causality);
                    let mut ctx = ApplyCtx::new(
                        &mut self.world,
                        None,
                        info,
                        &self.handlers,
                        Outputs {
                            notes: &mut raised,
                            history_capacity: self.config.event_history_capacity,
                            probe: self.probe.as_ref(),
                        },
                        self.config.seed,
                        origin,
                    )
                    .with_journal(journal);
                    let result = command.dyn_apply(&mut ctx);
                    draws = ctx.rng_calls();
                    result
                }));
                let result = applied.unwrap_or_else(|panic| {
                    self.log_command(
                        CommandRecord {
                            tick: key.tick,
                            issuer: key.issuer,
                            seq: key.seq,
                            kind: command.dyn_kind().to_owned(),
                            payload: command.dyn_payload(),
                            outcome: CommandOutcome::Rejected {
                                key: APPLY_PANICKED.to_owned(),
                            },
                        },
                        source,
                    );
                    resume_unwind(panic)
                });
                match result {
                    Ok(()) => {
                        self.notes.append(raised);
                        CommandOutcome::Applied
                    }
                    Err(denial) => {
                        match backup {
                            Some(backup) => {
                                self.world = backup;
                                // Its postings went with what it wrote.
                                if let Some(log) = self.causality.as_mut() {
                                    log.pending.clear();
                                }
                            }
                            // What it wrote stays and the tick fails, once the
                            // command is on record: a replay of the run has to
                            // feed it to reach the same refusal.
                            None => {
                                broken_promise = Some(TickError::CommandApplyRefused {
                                    tick: info.tick,
                                    issuer: key.issuer,
                                    seq: key.seq,
                                    kind: command.dyn_kind(),
                                    key: denial.key.clone(),
                                });
                            }
                        }
                        if keep {
                            let outcome = CommandOutcome::Rejected {
                                key: denial.key.clone(),
                            };
                            refusal = Some(denial);
                            outcome
                        } else {
                            CommandOutcome::Rejected { key: denial.key }
                        }
                    }
                }
            }
        };
        let writer = Writer::Command {
            issuer: key.issuer,
            seq: key.seq,
            kind: command.dyn_kind(),
            source,
        };
        // What a command that broke its promise posted stays, as what it wrote.
        if let Some(log) = self.causality.as_mut() {
            log.commit_postings(info.tick, writer);
        }
        match outcome {
            CommandOutcome::Applied => {
                report.commands_applied += 1;
                self.attribution.mark(&self.world, info.tick, writer);
            }
            CommandOutcome::Rejected { .. } => {
                report.commands_rejected += 1;
                self.count_rejected(source);
            }
        }
        let payload = command.dyn_payload();
        if let Some(log) = self.causality.as_mut() {
            log.push(
                info.tick,
                Decision::Command(CommandDecision {
                    issuer: key.issuer,
                    seq: key.seq,
                    kind: command.dyn_kind().to_owned(),
                    source,
                    payload: payload.clone(),
                    outcome: match refusal {
                        Some(denial) => DecisionOutcome::Rejected(denial),
                        None => DecisionOutcome::Applied,
                    },
                    rng: origin.coord(),
                    rng_calls: draws,
                }),
            );
        }
        self.log_command(
            CommandRecord {
                tick: key.tick,
                issuer: key.issuer,
                seq: key.seq,
                kind: command.dyn_kind().to_owned(),
                payload,
                outcome,
            },
            source,
        );
        broken_promise.map_or(Ok(()), Err)
    }

    /// Counts a refused command against the system that asked for it, when one of
    /// this simulation did.
    fn count_rejected(&mut self, source: CommandSource) {
        let CommandSource::Internal { system } = source else {
            return;
        };
        let counted = self
            .systems
            .by_key(system)
            .and_then(|system| counters_of(&mut self.counters, system.id()));
        if let Some(counters) = counted {
            counters.rejected += 1;
        }
    }

    /// Adds what a run of `system` tallied to its counters, writes what its rows
    /// decided into the causality log, and tells the presentation of the failed
    /// rows it reports.
    fn count_run(
        counters: &mut [SystemCounters],
        notes: &mut Notes,
        causality: Option<&mut CausalityLog>,
        tick: u64,
        system: &RegisteredSystem,
        tally: Tally,
    ) {
        if let Some(log) = causality {
            for mut decision in tally.records {
                decision.system_name = system.name();
                log.push_ai(tick, decision);
            }
        }
        if let Some(counters) = counters_of(counters, system.id()) {
            counters.decisions += tally.decisions;
            counters.truncated += tally.truncated;
            counters.row_errors += tally.errors;
        }
        for row in tally.reported {
            let mut note = Notification::new(ROW_FAILED_NOTIFICATION)
                .param("system", DenialValue::Text(system.name().to_owned()))
                .param("reason", DenialValue::Text(row.failure.to_string()))
                .subject_raw(row.table, row.raw);
            note.tick = tick;
            notes.push(note);
        }
    }

    fn run_events(&mut self, info: &TickInfo, report: &mut TickReport) -> Result<(), TickError> {
        let limit = self.config.max_events_per_tick;
        // How many events of each identity have run this tick.
        let mut identical: BTreeMap<u64, u64> = BTreeMap::new();
        while let Some((handle, kind, payload)) = self.world.pop_due_event(info.tick) {
            let subscribers = self.handlers.subscribers(kind);
            if subscribers.is_empty() {
                return Err(TickError::UnhandledEvent(kind));
            }
            let identity = event_identity(&self.world, kind, handle.order_key, &payload);
            let count = identical.entry(identity).or_default();
            let nth = *count;
            *count += 1;
            for (index, handler) in subscribers.iter().enumerate() {
                let origin = Origin::event(handle.seq, identity, nth, handler.key);
                // The rows of the history this subscriber adds are the ones past
                // what was there when it started: whatever wrote before it (a
                // command, a system, another subscriber) is not its.
                let history_before =
                    if self.causality.is_some() && handler.access().can_write("event_history") {
                        Some(history_next_seq(&self.world))
                    } else {
                        None
                    };
                let mut ctx = ApplyCtx::new(
                    &mut self.world,
                    Some(handler.access()),
                    info,
                    &self.handlers,
                    Outputs {
                        notes: &mut self.notes,
                        history_capacity: self.config.event_history_capacity,
                        probe: self.probe.as_ref(),
                    },
                    self.config.seed,
                    origin,
                )
                .with_journal(journal_of(&mut self.causality));
                if let Some(filter) = handler.filter
                    && !filter(&ctx, &payload)
                {
                    continue;
                }
                if report.events_run >= limit {
                    return Err(TickError::EventStorm {
                        tick: info.tick,
                        limit,
                    });
                }
                report.events_run += 1;
                (handler.run)(&mut ctx, &payload).map_err(|source| TickError::Event {
                    name: handler.name(),
                    kind,
                    source,
                })?;
                let draws = ctx.rng_calls();
                let writer = Writer::Event {
                    kind,
                    seq: handle.seq,
                    subscriber: u32::try_from(index).unwrap_or(u32::MAX),
                };
                self.attribution.mark(&self.world, info.tick, writer);
                if let Some(log) = self.causality.as_mut() {
                    log.commit_postings(info.tick, writer);
                }
                if let Some(log) = self.causality.as_mut() {
                    let fired = history_before
                        .map(|before| new_history_rows(&self.world, before))
                        .unwrap_or_default();
                    log.push(
                        info.tick,
                        Decision::Event(EventDecision {
                            kind,
                            event_seq: handle.seq,
                            due: handle.tick,
                            subscriber: u32::try_from(index).unwrap_or(u32::MAX),
                            handler: handler.name(),
                            payload: payload.clone(),
                            rng: origin.coord(),
                            rng_calls: draws,
                            fired,
                        }),
                    );
                }
            }
        }
        Ok(())
    }

    fn run_systems(&mut self, info: &TickInfo, report: &mut TickReport) -> Result<(), TickError> {
        let due: Vec<(&RegisteredSystem, Slice)> = self
            .systems
            .iter()
            .filter_map(|system| Some((system, system.schedule().slice_at(info)?)))
            .collect();

        // Observe + Decide.
        self.observers.phase(TickPhase::Decide, Boundary::Begin);
        let mut pending: Vec<PendingEffect> = Vec::new();
        let mut asked: Vec<PendingCommand> = Vec::new();
        if due
            .iter()
            .any(|(system, _)| system.phase() == Phase::Decide)
        {
            let snapshot = self.world.snapshot();
            // Set when a system failed or panicked on a worker.
            let mut failed_on_workers = Vec::new();
            // A phase that runs again after that runs the way one thread does:
            // its rows are not split.
            let mut again = false;
            // With a probe the systems report as they run: one after the other.
            let tried = match &self.workers {
                Some(workers) if self.probe.is_none() => decide_on_workers(
                    workers,
                    &mut self.observers,
                    &snapshot,
                    info,
                    &self.config,
                    &due,
                    Dispatch {
                        threshold: self.dispatch_threshold,
                        record: self.causality.is_some(),
                    },
                )
                .map_err(|failed| {
                    again = !failed.is_empty();
                    failed_on_workers = failed;
                })
                .ok(),
                _ => None,
            };
            if let Some(tried) = tried {
                // One result for each due decide system, in the order of `due`.
                let deciding = due
                    .iter()
                    .filter(|(system, _)| system.phase() == Phase::Decide);
                for (&(system, _), emitted) in deciding.zip(tried) {
                    Sim::count_run(
                        &mut self.counters,
                        &mut self.notes,
                        self.causality.as_mut(),
                        info.tick,
                        system,
                        emitted.tally,
                    );
                    pending.extend(emitted.effects);
                    asked.extend(emitted.commands);
                    report.decide_systems_run += 1;
                }
            } else {
                let split = match &self.workers {
                    // With a probe the rows report as they run, too.
                    Some(workers) if self.probe.is_none() && !again => Some(RowSplit {
                        workers,
                        threshold: self.dispatch_threshold,
                        tried: false,
                    }),
                    _ => None,
                };
                for (system, slice) in &due {
                    let SystemFn::Decide(run) = system.run else {
                        continue;
                    };
                    let ctx = DecideCtx {
                        snapshot: &snapshot,
                        access: system.access(),
                        info,
                        slice: *slice,
                        system: system.key(),
                        seed: self.config.seed,
                        probe: self.probe.as_ref(),
                    };
                    let mut sink = EffectSink::new(system.id());
                    if self.causality.is_some() {
                        sink.record_decisions();
                    }
                    self.observers.system(
                        system.id(),
                        system.name(),
                        Stage::Decide,
                        Boundary::Begin,
                    );
                    let ran = run.run(&ctx, self.config.strict, split, &mut sink);
                    self.observers
                        .system(system.id(), system.name(), Stage::Decide, Boundary::End);
                    let emitted = sink.into_emitted();
                    // Before the run can end the tick: a failing row counts too.
                    Sim::count_run(
                        &mut self.counters,
                        &mut self.notes,
                        self.causality.as_mut(),
                        info.tick,
                        system,
                        emitted.tally,
                    );
                    let repeated = ran.map_err(|abort| match abort {
                        RowAbort::System(source) => TickError::System {
                            name: system.name(),
                            source,
                        },
                        RowAbort::Row { row, failure } => TickError::Row {
                            name: system.name(),
                            row,
                            failure,
                        },
                    })?;
                    if repeated {
                        failed_on_workers.push(system);
                    }
                    pending.extend(emitted.effects);
                    asked.extend(emitted.commands);
                    report.decide_systems_run += 1;
                }
                // Every system ran here, so what failed on a worker did so only
                // there.
                for system in failed_on_workers {
                    self.observers.decide_repeated(system.id(), system.name());
                }
            }
            // Dropped here: applying effects must not copy chunks the snapshot shares.
        }
        self.observers.phase(TickPhase::Decide, Boundary::End);
        self.observers.phase(TickPhase::Apply, Boundary::Begin);

        // Apply: effects in a total order, then the exclusive systems.
        pending.sort_by_key(|effect| (effect.system, effect.entity, effect.seq));
        if let Some(shuffle) = self.shuffle {
            pending = shuffle_effects(&shuffle, info.tick, &self.systems, pending);
        }
        // While shuffling: the queue as of the end of the last stage.
        let mut queue_mark = self.shuffle.map(|_| self.world.events().state_hash());
        // With entity shuffling: where the entity orders are drawn from.
        let mut entities = self
            .shuffle
            .filter(|shuffle| shuffle.entities)
            .map(|shuffle| shuffle.entity_stream(info.tick));
        // Effects of one system are contiguous: each run is one stage.
        for run in pending.chunk_by(|a, b| a.system == b.system) {
            let Some(system) = run.first().and_then(|first| self.systems.get(first.system)) else {
                continue;
            };
            let (id, name) = (system.id(), system.name());
            self.observers
                .system(id, name, Stage::Effects, Boundary::Begin);
            let stage = EffectStage {
                handlers: &self.handlers,
                config: &self.config,
                info,
                system,
            };
            let outputs = Outputs {
                notes: &mut self.notes,
                history_capacity: self.config.event_history_capacity,
                probe: self.probe.as_ref(),
            };
            let journal = journal_of(&mut self.causality);
            let applied = match entities.as_mut() {
                Some(rng) => stage.apply_shuffled(&mut self.world, outputs, journal, run, rng),
                None => stage.apply(&mut self.world, outputs, journal, run),
            };
            self.observers
                .system(id, name, Stage::Effects, Boundary::End);
            applied.map_err(|source| TickError::System { name, source })?;
            report.effects_applied = report
                .effects_applied
                .saturating_add(u32::try_from(run.len()).unwrap_or(u32::MAX));
            let writer = Writer::Effects { system: id };
            self.attribution.mark(&self.world, info.tick, writer);
            if let Some(log) = self.causality.as_mut() {
                log.commit_postings(info.tick, writer);
            }
            check_event_access(&mut queue_mark, &self.world, &self.systems, id, info.tick)?;
        }
        self.observers.phase(TickPhase::Apply, Boundary::End);
        self.observers.phase(TickPhase::Exclusive, Boundary::Begin);
        // Registration order, unless shuffling reorders it (the only case that
        // builds a list).
        let shuffled: Option<Vec<&RegisteredSystem>> = self.shuffle.map(|shuffle| {
            let exclusive: Vec<&RegisteredSystem> = due
                .iter()
                .map(|(system, _)| *system)
                .filter(|system| system.phase() == Phase::Exclusive)
                .collect();
            shuffle_exclusive(&shuffle, info.tick, exclusive)
        });
        let count = shuffled.as_ref().map_or(due.len(), Vec::len);
        for position in 0..count {
            let system = match &shuffled {
                Some(order) => order[position],
                None => due[position].0,
            };
            let SystemFn::Exclusive(run) = system.run else {
                continue;
            };
            let mut ctx = ApplyCtx::new(
                &mut self.world,
                Some(system.access()),
                info,
                &self.handlers,
                Outputs {
                    notes: &mut self.notes,
                    history_capacity: self.config.event_history_capacity,
                    probe: self.probe.as_ref(),
                },
                self.config.seed,
                Origin::system(system.key()),
            )
            .with_journal(journal_of(&mut self.causality));
            self.observers.system(
                system.id(),
                system.name(),
                Stage::Exclusive,
                Boundary::Begin,
            );
            let ran = run(&mut ctx);
            self.observers
                .system(system.id(), system.name(), Stage::Exclusive, Boundary::End);
            ran.map_err(|source| TickError::System {
                name: system.name(),
                source,
            })?;
            let writer = Writer::Exclusive {
                system: system.id(),
            };
            self.attribution.mark(&self.world, info.tick, writer);
            if let Some(log) = self.causality.as_mut() {
                log.commit_postings(info.tick, writer);
            }
            check_event_access(
                &mut queue_mark,
                &self.world,
                &self.systems,
                system.id(),
                info.tick,
            )?;
            report.exclusive_systems_run += 1;
        }
        self.observers.phase(TickPhase::Exclusive, Boundary::End);
        self.observers.phase(TickPhase::Queue, Boundary::Begin);
        self.queue_internal_commands(info, asked)?;
        self.observers.phase(TickPhase::Queue, Boundary::End);
        Ok(())
    }

    /// Queues the commands decide systems asked for at the next tick boundary,
    /// in the world's event queue: the state a save and the hash see.
    fn queue_internal_commands(
        &mut self,
        info: &TickInfo,
        mut asked: Vec<PendingCommand>,
    ) -> Result<(), TickError> {
        if asked.is_empty() {
            return Ok(());
        }
        asked.sort_by_key(|command| (command.system, command.entity, command.seq));
        let due = info.tick.saturating_add(1);
        let share = usize::try_from(self.config.internal_commands_per_system).unwrap_or(usize::MAX);
        let mut used: BTreeMap<u32, usize> = BTreeMap::new();
        for (position, command) in asked.into_iter().enumerate() {
            let system = self.systems.get(command.system);
            if !self.commands.contains(command.kind) {
                let name = system.map_or("<unknown>", RegisteredSystem::name);
                return Err(TickError::System {
                    name,
                    source: SystemError::Failed(format!(
                        "asked for command kind `{}`, which is not registered",
                        command.kind
                    )),
                });
            }
            let count = used.entry(command.system).or_default();
            *count += 1;
            // A row system was bounded row by row, at its sink.
            let by_row = system
                .is_some_and(|system| matches!(system.run, SystemFn::Decide(DecideRun::Rows(_))));
            let overflow = !by_row && *count > share;
            if let Some(counters) = counters_of(&mut self.counters, command.system) {
                counters.commands += 1;
            }
            let envelope = InternalEnvelope {
                issuer: command.issuer,
                // A system emitted it, so it is registered.
                system: system.map_or(u32::MAX, |system| system.key().0),
                overflow,
                kind: command.kind.to_owned(),
                // The refused excess is only logged: do not keep what it carried.
                payload: if overflow {
                    Vec::new()
                } else {
                    command.payload
                },
            };
            self.world.schedule_event(
                due,
                u64::try_from(position).unwrap_or(u64::MAX),
                EventKind::INTERNAL_COMMAND,
                envelope.encode(),
            );
        }
        Ok(())
    }
}

/// One due decide system, to be run on a worker.
struct DecideJob<'a> {
    system: &'a RegisteredSystem,
    run: DecideRun,
    slice: Slice,
    span: Option<Box<dyn SystemSpan>>,
}

/// Where the ledger's postings go while the causality log is on.
fn journal_of(causality: &mut Option<CausalityLog>) -> Option<&mut Vec<Vec<Posting>>> {
    causality.as_mut().map(|log| &mut log.pending)
}

/// The counters of the system with registration index `id`.
fn counters_of(counters: &mut [SystemCounters], id: u32) -> Option<&mut SystemCounters> {
    counters.get_mut(usize::try_from(id).ok()?)
}

/// The rows of the tables `system` declares, its share of them when staggered.
fn declared_rows(snapshot: &Snapshot, system: &RegisteredSystem, slice: Slice) -> u64 {
    let rows: u64 = system
        .access()
        .tables()
        .map(|table| snapshot.as_world().live_rows(table))
        .sum();
    rows / slice.count().max(1)
}

/// How the decide systems of a tick are to be tried on the workers.
#[derive(Clone, Copy)]
struct Dispatch {
    /// The rows from which the workers are worth it.
    threshold: u64,
    /// Whether the rows' decisions are recorded.
    record: bool,
}

/// Runs the due decide systems on the workers and returns what each emitted, in
/// registration order, after telling the observer of them in that order.
///
/// An error, with the observer told of no stage, when the caller has to run them
/// one by one: empty when the tick is not worth the workers, otherwise the
/// systems that failed or panicked on one.
fn decide_on_workers<'a>(
    workers: &Workers,
    observers: &mut Observers,
    snapshot: &Snapshot,
    info: &TickInfo,
    config: &SimConfig,
    due: &[(&'a RegisteredSystem, Slice)],
    dispatch: Dispatch,
) -> Result<Vec<Emitted>, Vec<&'a RegisteredSystem>> {
    let rows = due
        .iter()
        .filter(|(system, _)| system.phase() == Phase::Decide)
        .map(|&(system, slice)| declared_rows(snapshot, system, slice));
    if !worth_dispatching(rows, dispatch.threshold) {
        return Err(Vec::new());
    }
    let mut jobs: Vec<DecideJob<'a>> = due
        .iter()
        .filter_map(|&(system, slice)| match system.run {
            SystemFn::Decide(run) => Some(DecideJob {
                system,
                run,
                slice,
                span: None,
            }),
            SystemFn::Exclusive(_) => None,
        })
        .collect();
    for job in &mut jobs {
        job.span = observers.decide_span(job.system.id(), job.system.name());
    }
    let (seed, strict) = (config.seed, config.strict);
    let split = Some(RowSplit {
        workers,
        threshold: dispatch.threshold,
        tried: true,
    });
    let tried = workers.try_all(&mut jobs, |job| {
        let ctx = DecideCtx {
            snapshot,
            access: job.system.access(),
            info,
            slice: job.slice,
            system: job.system.key(),
            seed,
            probe: None,
        };
        let mut sink = EffectSink::new(job.system.id());
        if dispatch.record {
            sink.record_decisions();
        }
        if let Some(span) = job.span.as_mut() {
            span.boundary(Boundary::Begin);
        }
        let ran = job.run.run(&ctx, strict, split, &mut sink);
        if let Some(span) = job.span.as_mut() {
            span.boundary(Boundary::End);
        }
        ran.ok()?;
        Some(sink.into_emitted())
    });
    if tried.iter().any(Option::is_none) {
        return Err(jobs
            .iter()
            .zip(&tried)
            .filter(|(_, emitted)| emitted.is_none())
            .map(|(job, _)| job.system)
            .collect());
    }
    for job in jobs {
        match job.span {
            Some(span) => span.join(),
            None => {
                let (id, name) = (job.system.id(), job.system.name());
                observers.system(id, name, Stage::Decide, Boundary::Begin);
                observers.system(id, name, Stage::Decide, Boundary::End);
            }
        }
    }
    Ok(tried.into_iter().flatten().collect())
}

/// What the effects of one entity take from the allocators the engine hands out
/// in order.
#[derive(Clone, Copy, Default)]
struct Taken {
    /// Event sequence numbers.
    events: u64,
    /// Whether a row was taken or freed.
    rows: bool,
}

/// What the effects of one system are applied with.
struct EffectStage<'a> {
    handlers: &'a EventHandlers,
    config: &'a SimConfig,
    info: &'a TickInfo,
    system: &'a RegisteredSystem,
}

impl EffectStage<'_> {
    /// Applies `effects`, in the order given, with the system's declared access.
    fn apply(
        &self,
        world: &mut World,
        outputs: Outputs<'_>,
        mut journal: Option<&mut Vec<Vec<Posting>>>,
        effects: &[PendingEffect],
    ) -> Result<(), SystemError> {
        for effect in effects {
            let mut ctx = ApplyCtx::new(
                world,
                Some(self.system.access()),
                self.info,
                self.handlers,
                Outputs {
                    notes: &mut *outputs.notes,
                    history_capacity: outputs.history_capacity,
                    probe: outputs.probe,
                },
                self.config.seed,
                Origin::system(self.system.key()),
            )
            .with_journal(journal.as_deref_mut());
            effect.effect.apply(&mut ctx)?;
        }
        Ok(())
    }

    /// Applies the effects of one system with its entities in an order drawn from
    /// `rng`, giving every entity what entity order would have given it from the
    /// engine's allocators (see [`shuffle`](crate::shuffle)).
    fn apply_shuffled(
        &self,
        world: &mut World,
        outputs: Outputs<'_>,
        mut journal: Option<&mut Vec<Vec<Posting>>>,
        run: &[PendingEffect],
        rng: &mut RngStream,
    ) -> Result<(), SystemError> {
        let blocks: Vec<&[PendingEffect]> = run.chunk_by(|a, b| a.entity == b.entity).collect();
        if blocks.len() < 2 {
            return self.apply(world, outputs, journal, run);
        }
        let taken = self.trial(world, &blocks);

        let pinned: Vec<bool> = taken.iter().map(|taken| taken.rows).collect();
        let total: u64 = taken.iter().map(|taken| taken.events).sum();
        // Where each block's sequence numbers start, in entity order.
        let starts: Vec<u64> = if total == 0 {
            Vec::new()
        } else {
            taken
                .iter()
                .scan(world.reserve_event_seqs(total), |next, taken| {
                    let start = *next;
                    *next = next.wrapping_add(taken.events);
                    Some(start)
                })
                .collect()
        };
        let mut result = Ok(());
        for block in entity_order(&pinned, rng) {
            if let Some(start) = starts.get(block) {
                world.use_reserved_event_seqs(*start, taken[block].events);
            }
            result = self.apply(
                world,
                Outputs {
                    notes: &mut *outputs.notes,
                    history_capacity: outputs.history_capacity,
                    probe: outputs.probe,
                },
                journal.as_deref_mut(),
                blocks[block],
            );
            if result.is_err() {
                break;
            }
        }
        if total != 0 {
            world.end_event_reservation();
        }
        result
    }

    /// Applies the blocks in entity order to a copy of `world` that is thrown
    /// away, and reports what each takes. No probe hears of it.
    fn trial(&self, world: &World, blocks: &[&[PendingEffect]]) -> Vec<Taken> {
        let mut taken = vec![Taken::default(); blocks.len()];
        let mut trial = world.clone();
        let mut discarded = Notes::new(self.config.max_notifications);
        let mut rows = row_allocators(&trial, self.system.access());
        for (block, taken) in blocks.iter().zip(&mut taken) {
            let events = trial.events().next_seq();
            let outputs = Outputs {
                notes: &mut discarded,
                history_capacity: self.config.event_history_capacity,
                probe: None,
            };
            // A failing effect ends the trial: the real run reports it.
            if self.apply(&mut trial, outputs, None, block).is_err() {
                break;
            }
            taken.events = trial.events().next_seq().wrapping_sub(events);
            let now = row_allocators(&trial, self.system.access());
            taken.rows = now != rows;
            rows = now;
        }
        taken
    }
}

/// While shuffling (`mark` is `Some`): stops the tick when the stage of system
/// `id` changed the event queue and the system declares no event access.
fn check_event_access(
    mark: &mut Option<u64>,
    world: &World,
    systems: &SystemRegistry,
    id: u32,
    tick: u64,
) -> Result<(), TickError> {
    let Some(mark) = mark.as_mut() else {
        return Ok(());
    };
    let now = world.events().state_hash();
    if now == *mark {
        return Ok(());
    }
    *mark = now;
    match systems.get(id) {
        Some(system) if !system.access().uses_event_queue() => {
            Err(TickError::UndeclaredEventAccess {
                tick,
                system: system.name(),
            })
        }
        _ => Ok(()),
    }
}

/// One more than the highest `seq` the `event_history` ring holds; `0` when it is
/// empty or the world has no such table.
fn history_next_seq(world: &World) -> u64 {
    world.table::<EventHistoryTable>().map_or(0, |history| {
        history
            .ids()
            .filter_map(|id| history.get_seq(id))
            .max()
            .map_or(0, |highest| highest.saturating_add(1))
    })
}

/// The `event_history` rows with `seq` from `from` on, oldest first. Nothing when
/// the world has no such table.
fn new_history_rows(world: &World, from: u64) -> Vec<EventFiring> {
    let Some(history) = world.table::<EventHistoryTable>() else {
        return Vec::new();
    };
    let mut rows: Vec<EventFiring> = history
        .ids()
        .filter_map(|id| {
            let history_seq = history.get_seq(id)?;
            (history_seq >= from).then_some(EventFiring {
                history_seq,
                def: history.get_def(id)?,
                scope: history.get_scope(id)?,
                option: history.get_option(id)?,
            })
        })
        .collect();
    rows.sort_by_key(|row| row.history_seq);
    rows
}
