//! The scheduled event queue.
//!
//! Delayed orders, news arriving, expiries: anything that must happen at a
//! future tick is an event in the [`EventQueue`]. The queue is **part of the
//! simulation state**: it lives in the [`World`], is hashed with
//! it, saved with it, and shared copy-on-write by snapshots.
//!
//! Events are plain data (a numeric [`EventKind`] and a byte payload) so a save
//! needs no code; the game registers one [`EventHandler`] per kind. Events are
//! ordered by `(tick, order_key, seq)`: due tick first, then the caller's
//! tie-break key, then insertion order, so ties never depend on anything but
//! the simulation's own history.
//!
//! **Publishing and subscribing.** A kind may have several subscribers
//! ([`EventHandlers::subscribe`]); a publication ([`ApplyCtx::publish`]) is an
//! event due at the current tick, and each subscriber runs for it, in
//! registration order, unless its [filter](FilterFn) says no. There is no
//! second, immediate path: a subscriber runs when the queue is next drained.
//! Every subscriber call counts against
//! [`SimConfig::max_events_per_tick`](crate::SimConfig::max_events_per_tick).
//!
//! **Randomness.** The draws of a subscriber
//! ([`ApplyCtx::rng`](crate::ApplyCtx::rng)) are keyed by the subscriber's name,
//! by what the event is and by how many identical events ran before it in the
//! tick. What an event is comes from its kind, order key and payload, and no
//! number handed out from a supply that unrelated things share takes part: not
//! the queue's sequence number, and not the row of a pending choice, of a process
//! or of a line of the event history, which the engine's own events carry. For
//! those, what the row holds stands in: the definition and the row a choice is
//! about, the work and its owner for a process. So an event scheduled by someone
//! else moves no draw of an unrelated one, and adding, removing or reordering the
//! other subscribers of a kind moves none either. Renaming a subscriber changes
//! its draws. A game that puts a running number of its own in an order key or a
//! payload gives this up for that kind.
//!
//! One case has nothing to stand in: the deadline of a choice that was answered
//! before it ([`EventKind::CHOICE_TIMEOUT`] whose row is gone). Such leftovers
//! are identical to each other and are counted as they come, so among the
//! leftovers of one tick an earlier one moves the draws of a later one.
//!
//! **Payload layout.** A kind may declare which bytes of its payload and order
//! key are content or row references ([`EventHandler::with_payload`]), so a
//! save can rewrite them when content or rows moved; see [`payload`](crate::payload).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use parva_det::{ByteSink, CanonWriter, StableHasher};

use crate::bus::{PendingChoiceTable, decode_chosen, pending_choice_id};
use crate::effect::ApplyCtx;
use crate::payload::{LayoutError, PayloadLayout, PayloadSchema, RowColumn};
use crate::process::{Completed, DonePayload, ProcessTable, process_id};
use crate::system::{Access, AccessError, SystemError, SystemKey};
use crate::world::World;

/// What an event is. The game assigns the numbers and registers a handler per kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventKind(pub u32);

impl EventKind {
    /// The kind the engine keeps commands of the **internal lane** under between
    /// the tick that emitted them and the boundary they run at (see
    /// [`EffectSink::command`](crate::EffectSink::command)). They are queued as
    /// events so that a save carries them and the world hash covers them. No
    /// handler may be registered for it and a game must not schedule it.
    pub const INTERNAL_COMMAND: EventKind = EventKind(u32::MAX);
}

/// Identifies a queued event; also its sort key. Returned when scheduling and
/// accepted by [`EventQueue::cancel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventHandle {
    /// Tick the event is due at.
    pub tick: u64,
    /// Caller-chosen tie-break among events due the same tick.
    pub order_key: u64,
    /// Insertion counter; makes every handle unique.
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EventBody {
    kind: EventKind,
    payload: Vec<u8>,
}

/// A queued event, as listed by [`EventQueue::iter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduledEvent<'a> {
    /// The event's handle (due tick, order key, sequence).
    pub handle: EventHandle,
    /// The event's kind.
    pub kind: EventKind,
    /// The event's payload.
    pub payload: &'a [u8],
}

/// Sequence numbers set aside for the effects of one entity while entities are
/// applied out of their order (see [`shuffle`](crate::shuffle)).
#[derive(Clone, Copy, Debug)]
struct Reserved {
    next: u64,
    end: u64,
}

/// What an event is, for keying its draws; two events with one identity are
/// identical. It is read before the first subscriber runs, on the `world` the
/// event came due in. See the [module docs](self).
pub(crate) fn event_identity(
    world: &World,
    kind: EventKind,
    order_key: u64,
    payload: &[u8],
) -> u64 {
    let mut writer = CanonWriter::new(StableHasher::new());
    writer.write_u32(kind.0);
    if !write_engine_identity(&mut writer, world, kind, payload) {
        writer.write_u64(order_key).write_bytes_prefixed(payload);
    }
    writer.into_inner().finish()
}

/// Writes what one of the engine's own events is, without the row numbers it
/// carries. `false`, with nothing written, for a game's event and for a payload
/// that is not the engine's.
fn write_engine_identity(
    writer: &mut CanonWriter<StableHasher>,
    world: &World,
    kind: EventKind,
    payload: &[u8],
) -> bool {
    match kind {
        // Not the line of the history.
        EventKind::CHOICE_CHOSEN => {
            let Ok(chosen) = decode_chosen(payload) else {
                return false;
            };
            writer
                .write_u32(chosen.def)
                .write_u64(chosen.scope)
                .write_u32(chosen.option);
        }
        // Not the number of the choice; nothing when it was already answered.
        EventKind::CHOICE_TIMEOUT => {
            let Ok(raw) = <[u8; 8]>::try_from(payload) else {
                return false;
            };
            let id = pending_choice_id(u64::from_le_bytes(raw));
            if let Some(choice) = world
                .table::<PendingChoiceTable>()
                .and_then(|table| table.get(id))
            {
                writer.write_u32(choice.def).write_u64(choice.scope);
            }
        }
        // Not the number of the process.
        EventKind::PROCESS_DONE => {
            let Ok(done) = DonePayload::decode(payload) else {
                return false;
            };
            writer.write_u32(done.plan);
            if let Some(process) = world
                .table::<ProcessTable>()
                .and_then(|table| table.get(process_id(done.process)))
            {
                writer
                    .write_u32(process.kind)
                    .write_u32(process.owner_table)
                    .write_u64(process.owner)
                    .write_u64(process.started);
            }
        }
        EventKind::PROCESS_COMPLETED => {
            let Ok(completed) = Completed::decode(payload) else {
                return false;
            };
            writer
                .write_u32(completed.kind)
                .write_u32(completed.owner.table.0)
                .write_u64(completed.owner.raw)
                .write_u64(completed.started);
        }
        _ => return false,
    }
    true
}

/// Time-ordered queue of future events. See the [module docs](self).
#[derive(Clone, Debug, Default)]
pub struct EventQueue {
    entries: BTreeMap<EventHandle, EventBody>,
    next_seq: u64,
    /// The block of set-aside numbers [`EventQueue::schedule`] takes from first.
    /// Lives only inside the effects stage of a shuffled tick: not state.
    reserved: Option<Reserved>,
    hash_cache: OnceLock<u64>,
}

impl EventQueue {
    /// Empty queue.
    pub fn new() -> EventQueue {
        EventQueue::default()
    }

    /// Rebuilds a queue from saved state: the sequence counter and the queued
    /// events as `(handle, kind, payload)`, taken one at a time.
    ///
    /// The parts are untrusted: a handle whose sequence number is not below
    /// `next_seq`, or that appears twice (as a handle or as a sequence
    /// number), is an error, never a panic.
    pub fn from_parts(
        next_seq: u64,
        events: impl IntoIterator<Item = (EventHandle, EventKind, Vec<u8>)>,
    ) -> Result<EventQueue, EventError> {
        let mut entries = BTreeMap::new();
        let mut seqs = Vec::new();
        for (handle, kind, payload) in events {
            if handle.seq >= next_seq {
                return Err(EventError::InvalidQueue(
                    "an event's sequence number is not below the counter",
                ));
            }
            seqs.push(handle.seq);
            entries.insert(handle, EventBody { kind, payload });
        }
        seqs.sort_unstable();
        if seqs.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(EventError::InvalidQueue(
                "two events share a sequence number",
            ));
        }
        Ok(EventQueue {
            entries,
            next_seq,
            reserved: None,
            hash_cache: OnceLock::new(),
        })
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes the queued events hold: every handle and body, and their
    /// payloads. The tree nodes around them are not counted.
    pub fn memory_bytes(&self) -> u64 {
        let entry = std::mem::size_of::<EventHandle>() + std::mem::size_of::<EventBody>();
        self.entries
            .values()
            .map(|body| (entry + body.payload.len()) as u64)
            .sum()
    }

    /// Whether `handle` is still queued.
    pub fn contains(&self, handle: EventHandle) -> bool {
        self.entries.contains_key(&handle)
    }

    /// The kind of the queued event `handle`, `None` when it is not queued.
    pub fn kind_of(&self, handle: EventHandle) -> Option<EventKind> {
        self.entries.get(&handle).map(|body| body.kind)
    }

    /// Queued events in firing order.
    pub fn iter(&self) -> impl Iterator<Item = ScheduledEvent<'_>> + '_ {
        self.entries.iter().map(|(handle, body)| ScheduledEvent {
            handle: *handle,
            kind: body.kind,
            payload: &body.payload,
        })
    }

    /// The next event due at or before `now`, without removing it.
    pub fn peek_due(&self, now: u64) -> Option<ScheduledEvent<'_>> {
        let (handle, body) = self.entries.first_key_value()?;
        (handle.tick <= now).then_some(ScheduledEvent {
            handle: *handle,
            kind: body.kind,
            payload: &body.payload,
        })
    }

    /// Queues an event due at `tick` and returns its handle.
    pub fn schedule(
        &mut self,
        tick: u64,
        order_key: u64,
        kind: EventKind,
        payload: Vec<u8>,
    ) -> EventHandle {
        let seq = self.take_seq();
        let handle = EventHandle {
            tick,
            order_key,
            seq,
        };
        self.entries.insert(handle, EventBody { kind, payload });
        self.hash_cache = OnceLock::new();
        handle
    }

    fn take_seq(&mut self) -> u64 {
        match self.reserved.as_mut() {
            Some(block) if block.next < block.end => {
                let seq = block.next;
                block.next += 1;
                seq
            }
            _ => {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                seq
            }
        }
    }

    /// The number the next event scheduled outside a reservation gets.
    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Sets `count` sequence numbers aside and returns the first of them: the
    /// counter moves past all of them at once, and [`EventQueue::use_reserved`]
    /// says which part the next events take.
    pub(crate) fn reserve(&mut self, count: u64) -> u64 {
        let start = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(count);
        self.hash_cache = OnceLock::new();
        start
    }

    /// Makes the events scheduled from now on take the `count` set-aside numbers
    /// from `start`, and fresh ones when more are scheduled than that: a number
    /// is never handed out twice.
    pub(crate) fn use_reserved(&mut self, start: u64, count: u64) {
        self.reserved = Some(Reserved {
            next: start,
            end: start.wrapping_add(count),
        });
    }

    /// Goes back to handing out fresh numbers.
    pub(crate) fn end_reservation(&mut self) {
        self.reserved = None;
    }

    /// Removes a queued event; `false` when it already fired or was cancelled.
    pub fn cancel(&mut self, handle: EventHandle) -> bool {
        let removed = self.entries.remove(&handle).is_some();
        if removed {
            self.hash_cache = OnceLock::new();
        }
        removed
    }

    /// Removes and returns the next event due at or before `now`.
    pub(crate) fn pop_due(&mut self, now: u64) -> Option<(EventHandle, EventKind, Vec<u8>)> {
        self.peek_due(now)?;
        let (handle, body) = self.entries.pop_first()?;
        self.hash_cache = OnceLock::new();
        Some((handle, body.kind, body.payload))
    }

    /// The first event of `kind` due at or before `now`.
    pub(crate) fn find_due_of(&self, now: u64, kind: EventKind) -> Option<EventHandle> {
        self.entries
            .iter()
            .take_while(|(handle, _)| handle.tick <= now)
            .find(|(_, body)| body.kind == kind)
            .map(|(handle, _)| *handle)
    }

    /// Removes the queued event `handle` and returns its payload.
    pub(crate) fn take(&mut self, handle: EventHandle) -> Option<Vec<u8>> {
        let body = self.entries.remove(&handle)?;
        self.hash_cache = OnceLock::new();
        Some(body.payload)
    }

    /// Writes the canonical form: the sequence counter, then every event in order.
    pub fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>) {
        writer
            .write_u64(self.next_seq)
            .write_len(self.entries.len());
        for (handle, body) in &self.entries {
            writer
                .write_u64(handle.tick)
                .write_u64(handle.order_key)
                .write_u64(handle.seq)
                .write_u32(body.kind.0)
                .write_bytes_prefixed(&body.payload);
        }
    }

    /// Hash of the canonical form (cached until the queue changes).
    pub fn state_hash(&self) -> u64 {
        *self.hash_cache.get_or_init(|| {
            let mut writer = CanonWriter::new(StableHasher::new());
            self.write_canon(&mut writer);
            writer.into_inner().finish()
        })
    }
}

/// Function that runs one event. It gets the event's payload.
pub type EventFn = fn(&mut ApplyCtx<'_>, &[u8]) -> Result<(), SystemError>;

/// Decides whether a subscriber runs for an event. It reads the world through
/// the same context the subscriber would run in (so only what the subscriber
/// declared) and the event's payload; it cannot write.
pub type FilterFn = fn(&ApplyCtx<'_>, &[u8]) -> bool;

/// How a kind of event is handled, and which tables the handler may touch.
#[derive(Clone, Debug)]
pub struct EventHandler {
    pub(crate) kind: EventKind,
    pub(crate) name: &'static str,
    /// The key of `name`, which keys the handler's draws.
    pub(crate) key: SystemKey,
    pub(crate) access: Access,
    pub(crate) filter: Option<FilterFn>,
    pub(crate) schema: PayloadSchema,
    pub(crate) run: EventFn,
}

/// A subscriber to an event kind: the same value as a handler, registered with
/// [`EventHandlers::subscribe`] or [`SimBuilder::subscribe`](crate::SimBuilder::subscribe).
pub type Subscriber = EventHandler;

impl EventHandler {
    /// Handler `run` for events of `kind`, allowed to touch what `access` declares.
    pub fn new(kind: EventKind, name: &'static str, access: Access, run: EventFn) -> EventHandler {
        EventHandler {
            kind,
            name,
            key: SystemKey::of(name),
            access,
            filter: None,
            schema: PayloadSchema::Opaque,
            run,
        }
    }

    /// The same handler, run only for events `filter` accepts.
    #[must_use]
    pub fn with_filter(mut self, filter: FilterFn) -> EventHandler {
        self.filter = Some(filter);
        self
    }

    /// The same handler, declaring the layout of the kind's payload: which of
    /// its bytes are content or row references (see [`payload`](crate::payload)).
    /// One declaration per kind is enough; another subscriber of the kind that
    /// declares a different one is refused.
    #[must_use]
    pub fn with_payload(mut self, layout: PayloadLayout) -> EventHandler {
        self.schema = PayloadSchema::Declared(layout);
        self
    }

    /// The kind handled.
    pub fn kind(&self) -> EventKind {
        self.kind
    }

    /// Handler name, for diagnostics.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Declared access.
    pub fn access(&self) -> &Access {
        &self.access
    }

    /// The payload declaration of this handler.
    pub fn payload_schema(&self) -> &PayloadSchema {
        &self.schema
    }
}

/// Errors of event registration and scheduling.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// Two handlers for the same kind.
    #[error("event kind {0:?} already has a handler")]
    DuplicateKind(EventKind),
    /// No handler is registered for the kind.
    #[error("event kind {0:?} has no handler")]
    UnknownKind(EventKind),
    /// Saved queue parts are inconsistent.
    #[error("invalid saved event queue: {0}")]
    InvalidQueue(&'static str),
    /// The handler's access declaration is contradictory.
    #[error("handler `{name}`: {source}")]
    Access {
        /// The handler.
        name: &'static str,
        /// What is wrong with its declaration.
        source: AccessError,
    },
    /// The kind belongs to the engine ([`EventKind::INTERNAL_COMMAND`]).
    #[error("event kind {0:?} is reserved by the engine")]
    ReservedKind(EventKind),
    /// A row column is declared twice.
    #[error("row column `{table}.{column}` is declared twice")]
    DuplicateRowColumn {
        /// The table.
        table: &'static str,
        /// The column.
        column: &'static str,
    },
    /// A declared payload layout is not well formed.
    #[error("event kind {kind:?} declares a malformed payload layout: {source}")]
    BadLayout {
        /// The kind.
        kind: EventKind,
        /// What is wrong with it.
        source: LayoutError,
    },
    /// Two subscribers of a kind have names with one key, so they would draw
    /// the same random numbers: the same name twice, or two that collide.
    #[error(
        "event kind {kind:?}: subscriber `{name}` has the key of `{other}`, give it another name"
    )]
    SubscriberCollision {
        /// The kind.
        kind: EventKind,
        /// The subscriber that was refused.
        name: &'static str,
        /// The one registered before it.
        other: &'static str,
    },
    /// Two subscribers of a kind declare different payload layouts.
    #[error("event kind {0:?} is given two different payload layouts")]
    PayloadConflict(EventKind),
}

/// A system or handler cancelled an event of a kind it did not declare
/// ([`Access::events`]). A bug in the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("event kind {kind:?} was not declared for scheduling or cancelling")]
pub struct EventAccessError {
    /// The kind that was refused.
    pub kind: EventKind,
}

/// The subscribers of every event kind, in registration order.
#[derive(Clone, Debug, Default)]
pub struct EventHandlers {
    handlers: BTreeMap<EventKind, Vec<EventHandler>>,
    schemas: BTreeMap<EventKind, PayloadSchema>,
    row_columns: Vec<RowColumn>,
}

impl EventHandlers {
    /// No handlers.
    pub fn new() -> EventHandlers {
        EventHandlers::default()
    }

    /// Registers the **only** handler of a kind. Fails when the kind already
    /// has one (or a subscriber); use [`subscribe`](EventHandlers::subscribe)
    /// for a kind several parties listen to.
    pub fn add(&mut self, handler: EventHandler) -> Result<(), EventError> {
        if self.handlers.contains_key(&handler.kind) {
            return Err(EventError::DuplicateKind(handler.kind));
        }
        self.subscribe(handler)
    }

    /// Adds a subscriber to its kind. Subscribers of one kind run in the order
    /// they were added, and each needs a name of its own
    /// ([`EventError::SubscriberCollision`]).
    pub fn subscribe(&mut self, handler: EventHandler) -> Result<(), EventError> {
        handler
            .access
            .validate()
            .map_err(|source| EventError::Access {
                name: handler.name,
                source,
            })?;
        if handler.kind == EventKind::INTERNAL_COMMAND {
            return Err(EventError::ReservedKind(handler.kind));
        }
        if let Some(other) = self
            .subscribers(handler.kind)
            .iter()
            .find(|other| other.key == handler.key)
        {
            return Err(EventError::SubscriberCollision {
                kind: handler.kind,
                name: handler.name,
                other: other.name,
            });
        }
        if let PayloadSchema::Declared(layout) = &handler.schema {
            layout.validate().map_err(|source| EventError::BadLayout {
                kind: handler.kind,
                source,
            })?;
            match self.schemas.get(&handler.kind) {
                Some(PayloadSchema::Declared(known)) if known != layout => {
                    return Err(EventError::PayloadConflict(handler.kind));
                }
                _ => {
                    self.schemas.insert(handler.kind, handler.schema.clone());
                }
            }
        }
        self.handlers.entry(handler.kind).or_default().push(handler);
        Ok(())
    }

    /// The first subscriber of `kind`.
    pub fn get(&self, kind: EventKind) -> Option<&EventHandler> {
        self.handlers.get(&kind)?.first()
    }

    /// Every subscriber of `kind`, in registration order.
    pub fn subscribers(&self, kind: EventKind) -> &[EventHandler] {
        self.handlers.get(&kind).map_or(&[][..], Vec::as_slice)
    }

    /// Whether `kind` has a subscriber.
    pub fn contains(&self, kind: EventKind) -> bool {
        self.handlers.contains_key(&kind)
    }

    /// Handlers in kind order, a kind's subscribers in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &EventHandler> + '_ {
        self.handlers.values().flatten()
    }

    /// What `kind` declared about its payload: [`PayloadSchema::Opaque`] when
    /// nothing was (and for kinds nobody registered).
    pub fn payload_schema(&self, kind: EventKind) -> &PayloadSchema {
        static OPAQUE: PayloadSchema = PayloadSchema::Opaque;
        self.schemas.get(&kind).unwrap_or(&OPAQUE)
    }

    /// Declares a table column that holds a row reference of a table picked by
    /// another column ([`RowColumn`]). Declaring the same column twice is an
    /// error.
    pub fn declare_row_column(&mut self, column: RowColumn) -> Result<(), EventError> {
        if self
            .row_columns
            .iter()
            .any(|known| known.table == column.table && known.column == column.column)
        {
            return Err(EventError::DuplicateRowColumn {
                table: column.table,
                column: column.column,
            });
        }
        self.row_columns.push(column);
        Ok(())
    }

    /// The row columns declared, in declaration order: what a save needs to
    /// rewrite row references that live in tables.
    pub fn row_columns(&self) -> &[RowColumn] {
        &self.row_columns
    }

    /// Every kind that declared a payload layout, in kind order.
    pub fn payload_schemas(&self) -> impl Iterator<Item = (EventKind, &PayloadSchema)> + '_ {
        self.schemas.iter().map(|(kind, schema)| (*kind, schema))
    }
}
