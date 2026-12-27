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
//! A system has two identities (ADR-010). Its **registration index**
//! ([`RegisteredSystem::id`]) orders the systems of this build: their effects and
//! commands, and who the write attribution says wrote a cell. Its **key**
//! ([`SystemKey`]), a hash of its name, is what outlives the build: it keys the
//! random streams and names the system in the queue of waiting commands, in the
//! command log and in replays. So adding, removing or moving a system changes no
//! other system's draws, while renaming one changes its own.

use std::any::Any;
use std::sync::Arc;

use parva_det::{CanonWriter, RngStream, StableHasher};

use crate::calendar::{Date, TickInfo};
use crate::effect::{ApplyCtx, COMMAND_STREAM, EVENT_STREAM, EffectSink, Probe};
use crate::events::{EventAccessError, EventKind};
use crate::resource::{Resource, ResourceError};
use crate::schedule::{Schedule, ScheduleError, Slice};
use crate::table::Table;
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
        Ok(match any.slot_info(slot) {
            Some((generation, true)) => Some((u64::from(generation) << 32) | u64::from(slot)),
            _ => None,
        })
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
/// its tasks may take up another decide system that wants the same lock.
pub type DecideFn = fn(&DecideCtx<'_>, &mut EffectSink) -> Result<(), SystemError>;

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
    Decide(DecideFn),
    Exclusive(ExclusiveFn),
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
            run: SystemFn::Decide(run),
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
