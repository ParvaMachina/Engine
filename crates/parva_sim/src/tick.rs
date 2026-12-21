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
//! The executor is sequential (ADR-009); the phase split and the declared
//! accesses are what a parallel executor will later rely on.
//!
//! Any error halts the simulation: a failed system or handler may have left a
//! half-applied tick, so further ticks are refused ([`TickError::Halted`]). A
//! command's refusal is not an error: it is a [`CommandOutcome::Rejected`] in the
//! log and the tick goes on.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::calendar::{Calendar, CalendarError, Clock, Date, Day, TickInfo};
use crate::command::{
    Command, CommandKey, CommandQueue, CommandRegistry, CommandRegistryError, CommandTicket,
    Denial, DynCommand, InternalEnvelope, Issuer, SubmitError,
};
use crate::effect::{ApplyCtx, EffectSink, Origin, Outputs, PendingCommand, PendingEffect};
use crate::events::{EventError, EventHandler, EventHandlers, EventKind};
use crate::invariant::{Invariant, InvariantRegistry, InvariantViolation};
use crate::log::{CommandLog, CommandOutcome, CommandRecord, CommandSource, TickHash, TickHashLog};
use crate::notify::{Notes, NotificationBatch};
use crate::observe::{Boundary, Observers, Stage, TickObserver};
use crate::resource::{Resource, ResourceSet, ResourceSetError};
use crate::schedule::Slice;
use crate::system::{
    DecideCtx, Phase, RegisteredSystem, RegistryError, SystemError, SystemFn, SystemRegistry,
    SystemSpec,
};
use crate::world::{Snapshot, World};

/// Log key of an internal command refused because its system asked for too many.
const INTERNAL_QUEUE_FULL: &str = "engine.internal_queue_full";
/// Log key of an internal command whose kind is not registered (a loaded world
/// queued it for another build).
const UNKNOWN_COMMAND: &str = "engine.unknown_command";
/// Log key of an internal command whose payload does not decode.
const UNDECODABLE_COMMAND: &str = "engine.undecodable_command";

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
    /// hands commands over, this one only on the simulation.
    pub internal_commands_per_system: u32,
    /// Whether to keep the tick hash log.
    pub record_hashes: bool,
    /// Most notifications kept between two drains
    /// ([`Sim::drain_notifications`]); the oldest are dropped past it.
    pub max_notifications: u32,
    /// Most rows the `event_history` table keeps; the oldest are dropped past it.
    pub event_history_capacity: u32,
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
            record_hashes: true,
            max_notifications: 1024,
            event_history_capacity: 4096,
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

    /// Registers an invariant.
    pub fn add_invariant(&mut self, invariant: Invariant) -> Result<&mut SimBuilder, SimError> {
        if !self.invariants.add(invariant) {
            return Err(SimError::DuplicateInvariant(invariant.name()));
        }
        Ok(self)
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
        // Internal-lane commands waiting in a loaded world are not events a
        // handler runs.
        if let Some(event) = world.events().iter().find(|event| {
            event.kind != EventKind::INTERNAL_COMMAND && !self.handlers.contains(event.kind)
        }) {
            return Err(SimError::UnhandledQueuedEvent(event.kind));
        }
        let clock = Clock::new(self.calendar, self.config.start_day);
        clock.info_at(world.tick())?;
        world.bind_resources(self.resources);
        let notes = Notes::new(self.config.max_notifications);
        Ok(Sim {
            world,
            notes,
            config: self.config,
            clock,
            systems: self.systems,
            handlers: self.handlers,
            commands: self.commands,
            invariants: self.invariants,
            queue: CommandQueue::default(),
            command_log: CommandLog::new(),
            hash_log: TickHashLog::new(),
            observers: Observers::default(),
            halted: false,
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

    /// The subscribers of every event kind, and the payload layouts they declared
    /// ([`EventHandlers::payload_schema`]): what a save needs to rewrite the
    /// references of queued events.
    pub fn event_handlers(&self) -> &EventHandlers {
        &self.handlers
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

    /// Whether an error stopped the simulation.
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// Every command that reached a tick boundary.
    pub fn command_log(&self) -> &CommandLog {
        &self.command_log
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
        self.run_commands(&info, &mut report)?;
        self.run_events(&info, &mut report)?;
        self.run_systems(&info, &mut report)?;

        self.world.advance_tick();
        let interval = self.config.invariant_interval;
        if interval != 0 && self.world.tick().is_multiple_of(interval) {
            self.invariants
                .check(&self.world)
                .map_err(|violation| TickError::Invariant { tick, violation })?;
        }
        report.hash = self.world.hash();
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
            );
        }
        // Internal lane: what decide systems asked for in the previous tick.
        while let Some((handle, payload)) = self.world.pop_due_internal(info.tick) {
            let envelope = InternalEnvelope::decode(&payload).map_err(|source| {
                TickError::InternalCommand {
                    tick: info.tick,
                    reason: source.to_string(),
                }
            })?;
            let source = CommandSource::Internal {
                system: envelope.system,
            };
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
                    let origin = Origin::internal_command(key.issuer, key.seq);
                    self.run_command(info, key, command.as_ref(), origin, source, report);
                }
                Err(reason) => {
                    report.commands_rejected += 1;
                    self.command_log.push(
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
    ) {
        let snapshot = self.world.snapshot();
        let checked = command.dyn_validate(&snapshot, key.issuer);
        // Release the snapshot first: while it lives, every write copies a chunk.
        drop(snapshot);
        let outcome = match checked {
            Err(denial) => CommandOutcome::Rejected { key: denial.key },
            Ok(()) => {
                // A failed `apply` may have written before it refused; keep the
                // pre-command state (a pointer copy) to restore.
                let backup = self.world.clone();
                // A refused command takes its notifications with it.
                let mut raised = Notes::new(self.config.max_notifications);
                let result = {
                    let mut ctx = ApplyCtx::new(
                        &mut self.world,
                        None,
                        info,
                        &self.handlers,
                        Outputs {
                            notes: &mut raised,
                            history_capacity: self.config.event_history_capacity,
                        },
                        self.config.seed,
                        origin,
                    );
                    command.dyn_apply(&mut ctx)
                };
                match result {
                    Ok(()) => {
                        self.notes.append(raised);
                        CommandOutcome::Applied
                    }
                    Err(denial) => {
                        self.world = backup;
                        CommandOutcome::Rejected { key: denial.key }
                    }
                }
            }
        };
        match outcome {
            CommandOutcome::Applied => report.commands_applied += 1,
            CommandOutcome::Rejected { .. } => report.commands_rejected += 1,
        }
        self.command_log.push(
            CommandRecord {
                tick: key.tick,
                issuer: key.issuer,
                seq: key.seq,
                kind: command.dyn_kind().to_owned(),
                payload: command.dyn_payload(),
                outcome,
            },
            source,
        );
    }

    fn run_events(&mut self, info: &TickInfo, report: &mut TickReport) -> Result<(), TickError> {
        let limit = self.config.max_events_per_tick;
        while let Some((handle, kind, payload)) = self.world.pop_due_event(info.tick) {
            let subscribers = self.handlers.subscribers(kind);
            if subscribers.is_empty() {
                return Err(TickError::UnhandledEvent(kind));
            }
            for (index, handler) in subscribers.iter().enumerate() {
                let mut ctx = ApplyCtx::new(
                    &mut self.world,
                    Some(handler.access()),
                    info,
                    &self.handlers,
                    Outputs {
                        notes: &mut self.notes,
                        history_capacity: self.config.event_history_capacity,
                    },
                    self.config.seed,
                    Origin::event(handle.seq, index),
                );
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
        let mut pending: Vec<PendingEffect> = Vec::new();
        let mut asked: Vec<PendingCommand> = Vec::new();
        if due
            .iter()
            .any(|(system, _)| system.phase() == Phase::Decide)
        {
            let snapshot = self.world.snapshot();
            for (system, slice) in &due {
                let SystemFn::Decide(run) = system.run else {
                    continue;
                };
                let ctx = DecideCtx {
                    snapshot: &snapshot,
                    access: system.access(),
                    info,
                    slice: *slice,
                    system: system.id(),
                    seed: self.config.seed,
                };
                let mut sink = EffectSink::new(system.id());
                self.observers
                    .system(system.id(), system.name(), Stage::Decide, Boundary::Begin);
                let ran = run(&ctx, &mut sink);
                self.observers
                    .system(system.id(), system.name(), Stage::Decide, Boundary::End);
                ran.map_err(|source| TickError::System {
                    name: system.name(),
                    source,
                })?;
                let emitted = sink.into_emitted();
                pending.extend(emitted.effects);
                asked.extend(emitted.commands);
                report.decide_systems_run += 1;
            }
            // Dropped here: applying effects must not copy chunks the snapshot shares.
        }

        // Apply: effects in a total order, then the exclusive systems.
        pending.sort_by_key(|effect| (effect.system, effect.entity, effect.seq));
        // Effects of one system are contiguous: report each run as one stage.
        let mut open: Option<(u32, &'static str)> = None;
        for effect in &pending {
            let Some(system) = self.systems.get(effect.system) else {
                continue;
            };
            if open.map(|(id, _)| id) != Some(system.id()) {
                if let Some((id, name)) = open {
                    self.observers
                        .system(id, name, Stage::Effects, Boundary::End);
                }
                open = Some((system.id(), system.name()));
                self.observers
                    .system(system.id(), system.name(), Stage::Effects, Boundary::Begin);
            }
            let mut ctx = ApplyCtx::new(
                &mut self.world,
                Some(system.access()),
                info,
                &self.handlers,
                Outputs {
                    notes: &mut self.notes,
                    history_capacity: self.config.event_history_capacity,
                },
                self.config.seed,
                Origin::system(system.id()),
            );
            let applied = effect.effect.apply(&mut ctx);
            if let Err(source) = applied {
                self.observers
                    .system(system.id(), system.name(), Stage::Effects, Boundary::End);
                return Err(TickError::System {
                    name: system.name(),
                    source,
                });
            }
            report.effects_applied += 1;
        }
        if let Some((id, name)) = open {
            self.observers
                .system(id, name, Stage::Effects, Boundary::End);
        }
        for (system, _) in &due {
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
                },
                self.config.seed,
                Origin::system(system.id()),
            );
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
            report.exclusive_systems_run += 1;
        }
        self.queue_internal_commands(info, asked)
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
            if !self.commands.contains(command.kind) {
                let name = self
                    .systems
                    .get(command.system)
                    .map_or("<unknown>", RegisteredSystem::name);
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
            let overflow = *count > share;
            let envelope = InternalEnvelope {
                issuer: command.issuer,
                system: command.system,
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
