//! Effects and the mutation context.
//!
//! Decide systems cannot write the world. They describe what should change as
//! [`Effect`]s pushed into an [`EffectSink`]; after all decide systems ran,
//! the tick sorts every effect by `(system order, entity, sequence)` and
//! applies them one by one. The order depends only on what was emitted, never
//! on which system finished first, which keeps a future parallel Decide phase
//! deterministic.
//!
//! Everything that mutates the world (effects, exclusive systems, event
//! handlers, commands) does so through an [`ApplyCtx`]. A context created for a
//! system or handler is restricted to its declared [`Access`]; the one a
//! command gets is not, because commands are the authority on state changes.

use parva_det::RngStream;
use parva_det::rng::mix64;

use crate::calendar::{Date, TickInfo};
use crate::command::Issuer;
use crate::events::{EventHandle, EventHandlers, EventKind};
use crate::system::{Access, AccessMode, SystemError, TableAccessError};
use crate::table::Table;
use crate::world::World;

/// Stream coordinate of random draws taken by commands.
const COMMAND_STREAM: u32 = u32::MAX;
/// Stream coordinate of random draws taken by event handlers.
const EVENT_STREAM: u32 = u32::MAX - 1;

const COMMAND_SALT_TAG: u64 = 0x434D_445F_5341_4C54; // "CMD_SALT"
const EVENT_SALT_TAG: u64 = 0x4556_545F_5341_4C54; // "EVT_SALT"

/// Salt that keeps the random draws of two commands of one tick apart.
fn command_salt(issuer: Issuer, seq: u64) -> u64 {
    mix64(mix64(u64::from(issuer.0) ^ COMMAND_SALT_TAG) ^ seq)
}

/// Salt that keeps the random draws of two events of one tick apart.
fn event_salt(seq: u64) -> u64 {
    mix64(seq ^ EVENT_SALT_TAG)
}

/// What is running in a context: its random-stream coordinates and issuer.
#[derive(Clone, Copy)]
pub(crate) struct Origin {
    stream: u32,
    salt: u64,
    issuer: Option<Issuer>,
}

impl Origin {
    /// A system (or one of its effects); `id` is the system's registration index.
    pub(crate) fn system(id: u32) -> Origin {
        Origin {
            stream: id,
            salt: 0,
            issuer: None,
        }
    }

    /// A command of `issuer` with sequence number `seq`.
    pub(crate) fn command(issuer: Issuer, seq: u64) -> Origin {
        Origin {
            stream: COMMAND_STREAM,
            salt: command_salt(issuer, seq),
            issuer: Some(issuer),
        }
    }

    /// An event handler running the event with sequence number `seq`.
    pub(crate) fn event(seq: u64) -> Origin {
        Origin {
            stream: EVENT_STREAM,
            salt: event_salt(seq),
            issuer: None,
        }
    }
}

/// A change a decide system asks for. Applied later, in a deterministic order,
/// with the emitting system's declared write access.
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

/// Where a decide system puts its effects.
pub struct EffectSink {
    system: u32,
    next_seq: u64,
    pending: Vec<PendingEffect>,
}

impl EffectSink {
    pub(crate) fn new(system: u32) -> EffectSink {
        EffectSink {
            system,
            next_seq: 0,
            pending: Vec::new(),
        }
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

    /// Number of effects emitted so far.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nothing was emitted.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn into_pending(self) -> Vec<PendingEffect> {
        self.pending
    }
}

/// The context everything that mutates the world runs in.
pub struct ApplyCtx<'a> {
    world: &'a mut World,
    access: Option<&'a Access>,
    info: &'a TickInfo,
    handlers: &'a EventHandlers,
    seed: u64,
    stream: u32,
    salt: u64,
    issuer: Option<Issuer>,
}

impl<'a> ApplyCtx<'a> {
    pub(crate) fn new(
        world: &'a mut World,
        access: Option<&'a Access>,
        info: &'a TickInfo,
        handlers: &'a EventHandlers,
        seed: u64,
        origin: Origin,
    ) -> ApplyCtx<'a> {
        ApplyCtx {
            world,
            access,
            info,
            handlers,
            seed,
            stream: origin.stream,
            salt: origin.salt,
            issuer: origin.issuer,
        }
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

    /// Random stream for `(this tick, the running system, entity, purpose)`.
    ///
    /// Commands and event handlers share one stream coordinate per kind, so the
    /// stream is additionally keyed by what is running: a command's
    /// `(issuer, seq)`, an event's sequence number. Two commands or two events
    /// of the same tick therefore never replay each other's draws, even for
    /// the same `entity` and `purpose`.
    pub fn rng(&self, entity: u64, purpose: u32) -> RngStream {
        RngStream::new(
            self.seed,
            self.info.tick,
            self.stream,
            entity ^ self.salt,
            purpose,
        )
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

    /// Cancels a queued event; `false` when it already fired or was cancelled.
    pub fn cancel_event(&mut self, handle: EventHandle) -> bool {
        self.world.cancel_event(handle)
    }
}
