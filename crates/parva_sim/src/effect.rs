//! Effects and the mutation context.
//!
//! Decide systems cannot write the world. They describe what should change as
//! [`Effect`]s pushed into an [`EffectSink`]; after all decide systems ran,
//! the tick sorts every effect by `(system order, entity, sequence)` and
//! applies them one by one. The order depends only on what was emitted, never
//! on which system finished first, which keeps a parallel Decide phase
//! ([`Sim::set_threads`](crate::Sim::set_threads)) deterministic.
//!
//! Everything that mutates the world (effects, exclusive systems, event
//! handlers, commands) does so through an [`ApplyCtx`]. A context created for a
//! system or handler is restricted to its declared [`Access`]; the one a
//! command gets is not, because commands are the authority on state changes.
//!
//! A decide system that wants something done *as a command* (the AI sending the
//! orders a player would send) says so with [`EffectSink::command`]. The command
//! does not run in the tick that asked for it: it runs at the next tick
//! boundary, in the engine's **internal lane**, after the commands that came from
//! outside, validated and applied exactly like theirs and logged with its source.

use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;

use parva_det::RngStream;
use parva_det::rng::mix64;

use crate::calendar::{Date, TickInfo};
use crate::causality::{AiDecision, DecisionNote};
use crate::command::{Command, DynCommand, Issuer};
use crate::events::{EventAccessError, EventHandle, EventHandlers, EventKind};
use crate::ledger::Posting;
use crate::notify::{Notes, Notification};
use crate::resource::{Resource, ResourceError};
use crate::system::{Access, AccessMode, RowFailure, SystemError, SystemKey, TableAccessError};
use crate::table::Table;
use crate::world::World;

/// Stream coordinate of random draws taken by commands.
pub(crate) const COMMAND_STREAM: u32 = u32::MAX;
/// Stream coordinate of random draws taken by event handlers.
pub(crate) const EVENT_STREAM: u32 = u32::MAX - 1;

const COMMAND_SALT_TAG: u64 = 0x434D_445F_5341_4C54; // "CMD_SALT"
const INTERNAL_SALT_TAG: u64 = 0x494E_545F_5341_4C54; // "INT_SALT"
const EVENT_SALT_TAG: u64 = 0x4556_545F_5341_4C54; // "EVT_SALT"

/// Salt that keeps the random draws of two commands of one tick apart.
fn command_salt(issuer: Issuer, seq: u64) -> u64 {
    mix64(mix64(u64::from(issuer.0) ^ COMMAND_SALT_TAG) ^ seq)
}

/// Salt of an internal command: which system asked, for whom, and which of the
/// issuer's requests to that system this was.
fn internal_command_salt(system: SystemKey, issuer: Issuer, nth: u64) -> u64 {
    mix64(mix64(command_salt(issuer, nth) ^ u64::from(system.0)) ^ INTERNAL_SALT_TAG)
}

/// Salt of one subscriber's run of one event: what the event is, which of the
/// identical ones of the tick it is, and who listens.
fn event_salt(event: u64, nth: u64, subscriber: SystemKey) -> u64 {
    mix64(mix64(mix64(event ^ EVENT_SALT_TAG) ^ nth) ^ u64::from(subscriber.0))
}

/// What a development tool hands the game code of a running simulation
/// ([`Sim::set_probe`](crate::Sim::set_probe)) to report to, so that the tool can
/// see a decision **at the moment it is taken**, on the state it was taken on.
/// The code asks for its own type ([`ApplyCtx::probe`],
/// [`DecideCtx::probe`](crate::DecideCtx::probe)) and does nothing when there is
/// none.
///
/// A probe is not state and must not change what the code does: it is in neither
/// the hash nor a save, and a run with one is the run without one.
pub type Probe = Arc<dyn Any + Send + Sync>;

/// What a context writes besides the world: the notification buffer, the
/// ceiling of the event history and the installed probe.
pub(crate) struct Outputs<'a> {
    pub(crate) notes: &'a mut Notes,
    pub(crate) history_capacity: u32,
    pub(crate) probe: Option<&'a Probe>,
}

/// Where the random draws of a command, an event subscriber or a system come
/// from: the part of a stream's coordinate that the thing running fixes. The rest
/// is the world seed, the tick, and the `entity` and `purpose` the caller asks
/// [`ApplyCtx::rng`] with; [`RngCoord::rng`] puts them together and gives the
/// very stream `ApplyCtx::rng` handed out, which is how a recorded decision
/// shows which draw it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RngCoord {
    /// The stream coordinate: a system's key ([`SystemKey`]),
    /// or the one shared by commands, or the one shared by event subscribers.
    pub stream: u32,
    /// What keeps two commands or two subscribers of one tick apart (`0` for a
    /// system); folded into the entity coordinate.
    pub salt: u64,
}

impl RngCoord {
    /// The stream for `(seed, tick, entity, purpose)` at this coordinate.
    pub fn rng(&self, seed: u64, tick: u64, entity: u64, purpose: u32) -> RngStream {
        RngStream::new(seed, tick, self.stream, entity ^ self.salt, purpose)
    }
}

/// What is running in a context: its random-stream coordinates and issuer.
#[derive(Clone, Copy)]
pub(crate) struct Origin {
    stream: u32,
    salt: u64,
    issuer: Option<Issuer>,
    event_seq: Option<u64>,
}

impl Origin {
    /// The coordinate its random draws come from.
    pub(crate) fn coord(&self) -> RngCoord {
        RngCoord {
            stream: self.stream,
            salt: self.salt,
        }
    }

    /// A system (or one of its effects), by its key.
    pub(crate) fn system(key: SystemKey) -> Origin {
        Origin {
            stream: key.0,
            salt: 0,
            issuer: None,
            event_seq: None,
        }
    }

    /// A command of `issuer` with sequence number `seq`.
    pub(crate) fn command(issuer: Issuer, seq: u64) -> Origin {
        Origin {
            stream: COMMAND_STREAM,
            salt: command_salt(issuer, seq),
            issuer: Some(issuer),
            event_seq: None,
        }
    }

    /// The internal-lane command that `system` asked for on behalf of `issuer`,
    /// the `nth` (from `0`) it asked for that issuer in that tick. Where it
    /// stands among the commands of the boundary does not matter, so another
    /// system's requests move none of its draws (ADR-010).
    ///
    /// Keyed apart from [`Origin::command`]: an issuer's external command and its
    /// internal one must not replay each other's draws.
    pub(crate) fn internal_command(system: SystemKey, issuer: Issuer, nth: u64) -> Origin {
        Origin {
            stream: COMMAND_STREAM,
            salt: internal_command_salt(system, issuer, nth),
            issuer: Some(issuer),
            event_seq: None,
        }
    }

    /// The `subscriber` running an event: `event` says what the event is
    /// ([`event_identity`](crate::events::event_identity)) and `nth` how many
    /// identical ones ran before it in the tick (from `0`). Its sequence number
    /// `seq` names it to tools and keys nothing: everybody who schedules takes
    /// numbers from one counter.
    pub(crate) fn event(seq: u64, event: u64, nth: u64, subscriber: SystemKey) -> Origin {
        Origin {
            stream: EVENT_STREAM,
            salt: event_salt(event, nth, subscriber),
            issuer: None,
            event_seq: Some(seq),
        }
    }
}

/// A change a decide system asks for. Applied later, in a deterministic order,
/// with the emitting system's declared write access.
///
/// What an effect does must go through its context: with entity
/// [shuffling](crate::shuffle) on, it is applied once to a throwaway copy of the
/// world before it is applied for real.
pub trait Effect: Send + 'static {
    /// Applies the change. It sees the state left by the effects before it.
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError>;
}

pub(crate) struct PendingEffect {
    pub(crate) system: u32,
    pub(crate) entity: u64,
    pub(crate) seq: u64,
    pub(crate) effect: Box<dyn Effect>,
}

/// A command a decide system asked for; queued for the next tick boundary.
pub(crate) struct PendingCommand {
    pub(crate) system: u32,
    pub(crate) entity: u64,
    pub(crate) seq: u64,
    pub(crate) issuer: Issuer,
    pub(crate) kind: &'static str,
    pub(crate) payload: Vec<u8>,
}

/// A row of a row system that failed, to be told as a notification.
pub(crate) struct FailedRow {
    pub(crate) table: &'static str,
    pub(crate) raw: u64,
    pub(crate) failure: RowFailure,
}

/// What one run of a decide system adds to its counters. It travels with what
/// the run emitted, so that a run that is thrown away counts for nothing.
#[derive(Default)]
pub(crate) struct Tally {
    pub(crate) decisions: u64,
    pub(crate) truncated: u64,
    /// Rows that failed.
    pub(crate) errors: u64,
    /// The first of them, up to
    /// [`ROW_FAILED_NOTIFICATION_LIMIT`](crate::ROW_FAILED_NOTIFICATION_LIMIT).
    pub(crate) reported: Vec<FailedRow>,
    /// What each row decided, for the causality log; empty when it is off.
    pub(crate) records: Vec<AiDecision>,
}

/// What a decide system emitted in one run.
pub(crate) struct Emitted {
    pub(crate) effects: Vec<PendingEffect>,
    pub(crate) commands: Vec<PendingCommand>,
    pub(crate) tally: Tally,
}

/// Where a decide system puts its effects and the commands it asks for.
pub struct EffectSink {
    system: u32,
    next_seq: u64,
    pending: Vec<PendingEffect>,
    commands: Vec<PendingCommand>,
    /// The most commands this sink takes; `None` for the sink of a whole system,
    /// whose ceiling is checked when the commands are queued.
    command_limit: Option<u32>,
    /// Whether a command was left out for the limit.
    cut: bool,
    /// What the row says of its decision; `None` while nothing records it.
    note: Option<Box<DecisionNote>>,
    /// Whether the row asked for its note.
    noted: bool,
    pub(crate) tally: Tally,
}

impl EffectSink {
    pub(crate) fn new(system: u32) -> EffectSink {
        EffectSink {
            system,
            next_seq: 0,
            pending: Vec::new(),
            commands: Vec::new(),
            command_limit: None,
            cut: false,
            note: None,
            noted: false,
            tally: Tally::default(),
        }
    }

    /// An empty sink for one row of a row system, which takes at most
    /// `command_limit` commands. [`EffectSink::append_row`] numbers what it took
    /// after what `self` holds.
    pub(crate) fn row_sink(&self, command_limit: u32) -> EffectSink {
        EffectSink {
            command_limit: Some(command_limit),
            note: self.note.as_ref().map(|_| Box::default()),
            ..EffectSink::new(self.system)
        }
    }

    /// Takes over what the row sink `row` holds, after what is there.
    pub(crate) fn append_row(&mut self, mut row: EffectSink) {
        // A row numbers what it emits from `0`, so that rows can run side by
        // side: here it moves behind the rows before it.
        for effect in &mut row.pending {
            effect.seq += self.next_seq;
        }
        for command in &mut row.commands {
            command.seq += self.next_seq;
        }
        self.next_seq += row.next_seq;
        self.pending.append(&mut row.pending);
        self.commands.append(&mut row.commands);
    }

    /// Keeps what the rows say of their decisions: the causality log is on.
    pub(crate) fn record_decisions(&mut self) {
        self.note = Some(Box::default());
    }

    /// Whether decisions are recorded.
    pub(crate) fn records_decisions(&self) -> bool {
        self.note.is_some()
    }

    /// Where a row says how it decided, for the
    /// [causality log](crate::causality); `None` when nothing records it, and the
    /// row then need not work it out. What is written here changes nothing of the
    /// simulation, and only a [row system](crate::SystemSpec::decide_each) is
    /// recorded.
    pub fn decision_note(&mut self) -> Option<&mut DecisionNote> {
        self.noted = true;
        self.note.as_deref_mut()
    }

    /// The note the row wrote, when it asked for one.
    pub(crate) fn take_note(&mut self) -> Option<DecisionNote> {
        let note = self.note.as_deref_mut().map(std::mem::take);
        note.filter(|_| self.noted)
    }

    /// The commands asked for so far (of this row, in a row system), oldest
    /// first: issuer, kind and canonical payload.
    pub fn asked(&self) -> impl Iterator<Item = (Issuer, &'static str, &[u8])> + '_ {
        self.commands
            .iter()
            .map(|command| (command.issuer, command.kind, command.payload.as_slice()))
    }

    /// Whether the command limit left a command out.
    pub(crate) fn cut(&self) -> bool {
        self.cut
    }

    /// Queues `effect` about `entity` (an entity's raw id or row index; it is
    /// the middle sort key, so effects are applied entity by entity).
    pub fn emit(&mut self, entity: u64, effect: impl Effect) {
        self.pending.push(PendingEffect {
            system: self.system,
            entity,
            seq: self.next_seq,
            effect: Box::new(effect),
        });
        self.next_seq += 1;
    }

    /// Asks for `command` to be run on behalf of `issuer`: the way a system (the
    /// AI, say) sends a command (ADR-011).
    ///
    /// The command runs at the **next** tick boundary, after the commands that
    /// reached the engine from outside, in `(system, issuer, emission order)`
    /// order. It is validated against the state of that boundary, applied if it
    /// passes and logged either way, with the system as its source; a refusal is
    /// an ordinary outcome that costs the tick nothing. Its `seq` in the log is its
    /// position among the internal commands of that boundary, and it takes no part
    /// in the issuer's idempotency (that is the external lane's). The random
    /// draws it takes when it runs depend on this system's key, on `issuer` and
    /// on how many commands the system asked for that issuer before it in this
    /// tick, not on its `seq`.
    ///
    /// A system that emits more than
    /// [`SimConfig::internal_commands_per_system`](crate::SimConfig::internal_commands_per_system)
    /// commands in one tick has the excess refused with `engine.internal_queue_full`.
    /// A [row system](crate::SystemSpec::decide_each) is bounded row by row
    /// instead: what one row asks for past
    /// [`ROW_COMMAND_LIMIT`](crate::ROW_COMMAND_LIMIT) is left out, and the row is
    /// counted as truncated.
    /// A command type the simulation has not registered halts the tick, like any
    /// other wiring bug.
    pub fn command<C: Command>(&mut self, issuer: Issuer, command: C) {
        if let Some(limit) = self.command_limit
            && self.commands.len() >= usize::try_from(limit).unwrap_or(usize::MAX)
        {
            self.cut = true;
            return;
        }
        self.commands.push(PendingCommand {
            system: self.system,
            entity: u64::from(issuer.0),
            seq: self.next_seq,
            issuer,
            kind: C::KIND,
            payload: command.dyn_payload(),
        });
        self.next_seq += 1;
    }

    /// Number of effects and commands emitted so far (of this row, in a row
    /// system).
    pub fn len(&self) -> usize {
        self.pending.len() + self.commands.len()
    }

    /// Whether nothing was emitted.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.commands.is_empty()
    }

    pub(crate) fn into_emitted(self) -> Emitted {
        Emitted {
            effects: self.pending,
            commands: self.commands,
            tally: self.tally,
        }
    }
}

/// The context everything that mutates the world runs in.
pub struct ApplyCtx<'a> {
    world: &'a mut World,
    access: Option<&'a Access>,
    info: &'a TickInfo,
    handlers: &'a EventHandlers,
    notes: &'a mut Notes,
    history_capacity: usize,
    seed: u64,
    stream: u32,
    salt: u64,
    issuer: Option<Issuer>,
    event_seq: Option<u64>,
    probe: Option<&'a Probe>,
    /// How many times [`ApplyCtx::rng`] was called: an observation (the action
    /// preview reports it), never state.
    rng_calls: Cell<u32>,
    /// Where the ledger writes what it posted, when a development tool keeps
    /// it: an observation, never state.
    journal: Option<&'a mut Vec<Vec<Posting>>>,
}

impl<'a> ApplyCtx<'a> {
    pub(crate) fn new(
        world: &'a mut World,
        access: Option<&'a Access>,
        info: &'a TickInfo,
        handlers: &'a EventHandlers,
        outputs: Outputs<'a>,
        seed: u64,
        origin: Origin,
    ) -> ApplyCtx<'a> {
        ApplyCtx {
            world,
            access,
            info,
            handlers,
            notes: outputs.notes,
            history_capacity: usize::try_from(outputs.history_capacity).unwrap_or(usize::MAX),
            seed,
            stream: origin.stream,
            salt: origin.salt,
            issuer: origin.issuer,
            event_seq: origin.event_seq,
            probe: outputs.probe,
            rng_calls: Cell::new(0),
            journal: None,
        }
    }

    /// Keeps the legs of what this context posts in `journal`.
    pub(crate) fn with_journal(
        mut self,
        journal: Option<&'a mut Vec<Vec<Posting>>>,
    ) -> ApplyCtx<'a> {
        self.journal = journal;
        self
    }

    /// Where the ledger writes what it posted, when something keeps it.
    pub(crate) fn journal(&mut self) -> Option<&mut Vec<Vec<Posting>>> {
        self.journal.as_deref_mut()
    }

    /// The table of type `T`, for reading.
    pub fn table<T: Table>(&self) -> Result<&T, TableAccessError> {
        let name = T::table_meta().name;
        if let Some(access) = self.access
            && !access.can_read(name)
        {
            return Err(TableAccessError::Undeclared {
                table: name,
                mode: AccessMode::Read,
            });
        }
        self.world
            .table::<T>()
            .ok_or(TableAccessError::Missing { table: name })
    }

    /// The table of type `T`, for writing.
    pub fn table_mut<T: Table>(&mut self) -> Result<&mut T, TableAccessError> {
        let name = T::table_meta().name;
        if let Some(access) = self.access
            && !access.can_write(name)
        {
            return Err(TableAccessError::Undeclared {
                table: name,
                mode: AccessMode::Write,
            });
        }
        self.world
            .table_mut::<T>()
            .ok_or(TableAccessError::Missing { table: name })
    }

    /// The resource of type `R`: shared, immutable game data (see
    /// [`resource`](crate::resource)). Refused when the system or handler did not
    /// declare it; a command's context may use any.
    pub fn resource<R: Resource>(&self) -> Result<&R, ResourceError> {
        if let Some(access) = self.access
            && !access.can_use_resource(R::NAME)
        {
            return Err(ResourceError::Undeclared { resource: R::NAME });
        }
        self.world
            .resource::<R>()
            .ok_or(ResourceError::Missing { resource: R::NAME })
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

    /// Who issued the command being applied; `None` outside commands.
    pub fn issuer(&self) -> Option<Issuer> {
        self.issuer
    }

    /// The sequence number of the event being handled; `None` outside event
    /// handlers.
    pub fn event_seq(&self) -> Option<u64> {
        self.event_seq
    }

    /// The installed [`Probe`], when it is a `T`.
    pub fn probe<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(self.probe?).downcast().ok()
    }

    /// Random stream for `(this tick, the running system, entity, purpose)`.
    ///
    /// All commands share one stream coordinate and all event handlers another,
    /// so the stream is additionally keyed by what is running: a command's
    /// `(issuer, seq)`; for a subscriber its name, what the event is and which
    /// of the identical ones of the tick it is (see [`events`](crate::events)).
    /// Two commands or two events of the same tick therefore never replay each
    /// other's draws, even for the same `entity` and `purpose`.
    pub fn rng(&self, entity: u64, purpose: u32) -> RngStream {
        self.rng_calls.set(self.rng_calls.get().saturating_add(1));
        self.rng_coord()
            .rng(self.seed, self.info.tick, entity, purpose)
    }

    /// Where this context's random draws come from (see [`RngCoord`]).
    pub(crate) fn rng_coord(&self) -> RngCoord {
        RngCoord {
            stream: self.stream,
            salt: self.salt,
        }
    }

    /// How many random streams this context handed out so far ([`ApplyCtx::rng`]).
    /// Not state: it is in neither the hash nor a save, and nothing in a tick
    /// reads it; the action preview uses it to tell whether a command drew.
    pub fn rng_calls(&self) -> u32 {
        self.rng_calls.get()
    }

    /// Schedules an event due at `tick`. A `tick` that is not in the future is
    /// handled as soon as the event queue is next drained.
    pub fn schedule_event(
        &mut self,
        tick: u64,
        order_key: u64,
        kind: EventKind,
        payload: Vec<u8>,
    ) -> Result<EventHandle, SystemError> {
        if !self.handlers.contains(kind) {
            return Err(SystemError::Failed(format!(
                "no handler for event kind {}",
                kind.0
            )));
        }
        Ok(self.world.schedule_event(tick, order_key, kind, payload))
    }

    /// Publishes an event: schedules it for the **current** tick, so every
    /// subscriber of `kind` runs for it the next time the queue is drained (in
    /// the same tick when a handler publishes it, at the next tick boundary when
    /// a system or effect does), in `(order_key, insertion)` order with the other
    /// events due then. There is no immediate path: nothing runs inside this call.
    pub fn publish(
        &mut self,
        kind: EventKind,
        order_key: u64,
        payload: Vec<u8>,
    ) -> Result<EventHandle, SystemError> {
        self.schedule_event(self.info.tick, order_key, kind, payload)
    }

    /// Raises a [notification](crate::notify) for the presentation. It is not
    /// state: it changes neither the hash nor a save. Its tick is set here.
    pub fn notify(&mut self, mut notification: Notification) {
        notification.tick = self.info.tick;
        self.notes.push(notification);
    }

    /// The most rows the `event_history` table keeps
    /// ([`SimConfig::event_history_capacity`](crate::SimConfig::event_history_capacity)).
    pub fn event_history_capacity(&self) -> usize {
        self.history_capacity
    }

    /// The packed raw id (`generation << 32 | slot`) of the live row at `slot`
    /// of `table`, `None` when the slot is free or past the table.
    ///
    /// # Errors
    ///
    /// The table must be declared for reading, and must exist in the world.
    pub fn row_raw(&self, table: &'static str, slot: u32) -> Result<Option<u64>, TableAccessError> {
        if let Some(access) = self.access
            && !access.can_read(table)
        {
            return Err(TableAccessError::Undeclared {
                table,
                mode: AccessMode::Read,
            });
        }
        let any = self
            .world
            .any_table(table)
            .ok_or(TableAccessError::Missing { table })?;
        Ok(match any.slot_info(slot) {
            Some((generation, true)) => Some((u64::from(generation) << 32) | u64::from(slot)),
            _ => None,
        })
    }

    /// Cancels a queued event; `Ok(false)` when it already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// A system or handler may only cancel the kinds its [`Access::events`]
    /// declares; another kind is an [`EventAccessError`]. A command's context may
    /// cancel any.
    pub fn cancel_event(&mut self, handle: EventHandle) -> Result<bool, EventAccessError> {
        if let Some(access) = self.access
            && let Some(kind) = self.world.events().kind_of(handle)
            && !access.can_cancel_event(kind)
        {
            return Err(EventAccessError { kind });
        }
        Ok(self.world.cancel_event(handle))
    }
}
