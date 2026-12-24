//! Notifications: what the simulation tells the presentation (ADR-009, ADR-015).
//!
//! A notification is a **tick output, not state**: it is in neither the world
//! hash nor a save, and a replay need not reproduce it (it reproduces anyway,
//! since the simulation is deterministic). What it carries is only a
//! localisation key, named parameters and the rows it is about; the text is the
//! presentation's business.
//!
//! Handlers, effects, exclusive systems and commands raise one with
//! [`ApplyCtx::notify`](crate::ApplyCtx::notify). The simulation keeps them in a
//! bounded buffer; the host collects what piled up since the last publication
//! with [`Sim::drain_notifications`](crate::Sim::drain_notifications) and
//! hands it to the readers next to the snapshot. When the buffer is full the
//! **oldest** notification goes and a counter ([`NotificationBatch::dropped`])
//! says how many did, so a reader can tell a quiet world from a missed one.
//!
//! A command that is refused (or fails after it wrote) takes its notifications
//! with it: they only count once the command applied.

use std::collections::VecDeque;

use crate::command::DenialValue;
use crate::id::RowId;

/// A row of any table: the table's name and the row's packed raw id
/// ([`RowId::to_raw`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnyRowId {
    /// Name of the table.
    pub table: &'static str,
    /// The raw id (`generation << 32 | index`).
    pub raw: u64,
}

impl AnyRowId {
    /// The row `id` of its table.
    pub fn of<I: RowId>(id: I) -> AnyRowId {
        AnyRowId {
            table: I::TABLE,
            raw: id.to_raw(),
        }
    }
}

/// One message from the simulation to the presentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// The tick it was raised at; [`ApplyCtx::notify`](crate::ApplyCtx::notify)
    /// sets it.
    pub tick: u64,
    /// Localisation key.
    pub key: String,
    /// Named parameters of the text, in a fixed order.
    pub params: Vec<(String, DenialValue)>,
    /// The rows it is about, in a fixed order.
    pub subjects: Vec<AnyRowId>,
}

impl Notification {
    /// A notification with the localisation key `key`.
    pub fn new(key: impl Into<String>) -> Notification {
        Notification {
            tick: 0,
            key: key.into(),
            params: Vec::new(),
            subjects: Vec::new(),
        }
    }

    /// Adds a parameter.
    #[must_use]
    pub fn param(mut self, name: impl Into<String>, value: DenialValue) -> Notification {
        self.params.push((name.into(), value));
        self
    }

    /// Adds a row the notification is about.
    #[must_use]
    pub fn subject<I: RowId>(mut self, id: I) -> Notification {
        self.subjects.push(AnyRowId::of(id));
        self
    }

    /// Adds a row by table name and raw id.
    #[must_use]
    pub fn subject_raw(mut self, table: &'static str, raw: u64) -> Notification {
        self.subjects.push(AnyRowId { table, raw });
        self
    }
}

/// What a drain returns: the notifications, oldest first, and how many were
/// lost to the bound since the previous drain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationBatch {
    /// The notifications that are left, oldest first.
    pub items: Vec<Notification>,
    /// Notifications dropped (oldest first) because the buffer was full.
    pub dropped: u64,
}

/// The bounded buffer behind [`NotificationBatch`].
#[derive(Debug)]
pub(crate) struct Notes {
    items: VecDeque<Notification>,
    dropped: u64,
    capacity: usize,
}

impl Notes {
    pub(crate) fn new(capacity: u32) -> Notes {
        Notes {
            items: VecDeque::new(),
            dropped: 0,
            capacity: usize::try_from(capacity).unwrap_or(usize::MAX),
        }
    }

    /// Adds a notification; at capacity the oldest goes.
    pub(crate) fn push(&mut self, note: Notification) {
        if self.capacity == 0 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        if self.items.len() >= self.capacity {
            self.items.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.items.push_back(note);
    }

    /// Moves everything of `other` after what is held.
    pub(crate) fn append(&mut self, other: Notes) {
        self.dropped = self.dropped.saturating_add(other.dropped);
        for note in other.items {
            self.push(note);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn drain(&mut self) -> NotificationBatch {
        NotificationBatch {
            items: self.items.drain(..).collect(),
            dropped: std::mem::take(&mut self.dropped),
        }
    }
}
