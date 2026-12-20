//! The scheduled event queue.
//!
//! Delayed orders, news arriving, expiries: anything that must happen at a
//! future tick is an event in the [`EventQueue`]. The queue is **part of the
//! simulation state**: it lives in the [`World`](crate::World), is hashed with
//! it, saved with it, and shared copy-on-write by snapshots.
//!
//! Events are plain data (a numeric [`EventKind`] and a byte payload) so a save
//! needs no code; the game registers one [`EventHandler`] per kind. Events are
//! ordered by `(tick, order_key, seq)`: due tick first, then the caller's
//! tie-break key, then insertion order, so ties never depend on anything but
//! the simulation's own history.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use parva_det::{ByteSink, CanonWriter, StableHasher};

use crate::effect::ApplyCtx;
use crate::system::{Access, AccessError, SystemError};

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

/// Time-ordered queue of future events. See the [module docs](self).
#[derive(Clone, Debug, Default)]
pub struct EventQueue {
    entries: BTreeMap<EventHandle, EventBody>,
    next_seq: u64,
    hash_cache: OnceLock<u64>,
}

impl EventQueue {
    /// Empty queue.
    pub fn new() -> EventQueue {
        EventQueue::default()
    }

    /// Rebuilds a queue from saved state: the sequence counter and the queued
    /// events as `(handle, kind, payload)`.
    ///
    /// The parts are untrusted: a handle whose sequence number is not below
    /// `next_seq`, or that appears twice (as a handle or as a sequence
    /// number), is an error, never a panic.
    pub fn from_parts(
        next_seq: u64,
        events: Vec<(EventHandle, EventKind, Vec<u8>)>,
    ) -> Result<EventQueue, EventError> {
        let mut entries = BTreeMap::new();
        let mut seqs = std::collections::BTreeSet::new();
        for (handle, kind, payload) in events {
            if handle.seq >= next_seq {
                return Err(EventError::InvalidQueue(
                    "an event's sequence number is not below the counter",
                ));
            }
            if !seqs.insert(handle.seq) {
                return Err(EventError::InvalidQueue(
                    "two events share a sequence number",
                ));
            }
            entries.insert(handle, EventBody { kind, payload });
        }
        Ok(EventQueue {
            entries,
            next_seq,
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
        let handle = EventHandle {
            tick,
            order_key,
            seq: self.next_seq,
        };
        self.next_seq = self.next_seq.wrapping_add(1);
        self.entries.insert(handle, EventBody { kind, payload });
        self.hash_cache = OnceLock::new();
        handle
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

/// How a kind of event is handled, and which tables the handler may touch.
#[derive(Clone, Debug)]
pub struct EventHandler {
    pub(crate) kind: EventKind,
    pub(crate) name: &'static str,
    pub(crate) access: Access,
    pub(crate) run: EventFn,
}

impl EventHandler {
    /// Handler `run` for events of `kind`, allowed to touch what `access` declares.
    pub fn new(kind: EventKind, name: &'static str, access: Access, run: EventFn) -> EventHandler {
        EventHandler {
            kind,
            name,
            access,
            run,
        }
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
}

/// A system or handler cancelled an event of a kind it did not declare
/// ([`Access::events`]). A bug in the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("event kind {kind:?} was not declared for scheduling or cancelling")]
pub struct EventAccessError {
    /// The kind that was refused.
    pub kind: EventKind,
}

/// The registered handler of every event kind.
#[derive(Clone, Debug, Default)]
pub struct EventHandlers {
    handlers: BTreeMap<EventKind, EventHandler>,
}

impl EventHandlers {
    /// No handlers.
    pub fn new() -> EventHandlers {
        EventHandlers::default()
    }

    /// Registers a handler.
    pub fn add(&mut self, handler: EventHandler) -> Result<(), EventError> {
        handler
            .access
            .validate()
            .map_err(|source| EventError::Access {
                name: handler.name,
                source,
            })?;
        if self.handlers.contains_key(&handler.kind) {
            return Err(EventError::DuplicateKind(handler.kind));
        }
        if handler.kind == EventKind::INTERNAL_COMMAND {
            return Err(EventError::ReservedKind(handler.kind));
        }
        self.handlers.insert(handler.kind, handler);
        Ok(())
    }

    /// The handler of `kind`.
    pub fn get(&self, kind: EventKind) -> Option<&EventHandler> {
        self.handlers.get(&kind)
    }

    /// Whether `kind` has a handler.
    pub fn contains(&self, kind: EventKind) -> bool {
        self.handlers.contains_key(&kind)
    }

    /// Handlers in kind order.
    pub fn iter(&self) -> impl Iterator<Item = &EventHandler> + '_ {
        self.handlers.values()
    }
}
