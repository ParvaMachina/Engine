//! Order shuffling: a probe for hidden order dependence (a development-mode tool).
//!
//! Inside one tick some orders are free: two systems whose declared accesses do
//! not conflict (neither writes what the other reads or writes, and they do not
//! cancel the same event kind, and not both use the event queue) commute, so applying their effects or running
//! them in either order must give the same state. A game that does not, has a
//! dependence its declarations do not say, and shuffling finds it:
//!
//! - with [`Shuffle`] on ([`Sim::set_shuffle`](crate::Sim::set_shuffle)) the
//!   effect groups of the decide systems, and the exclusive systems, run in a
//!   random order instead of the registration order. The order is a random linear
//!   extension of the registration order that keeps every conflicting pair where
//!   it was, drawn from the shuffle seed and the tick, so a run is repeatable;
//! - with [`Shuffle::entities`] the entities inside one system's effect group are
//!   permuted too. That is stronger: it also asks whether the effects of two
//!   entities of one system commute, which the declarations cannot promise. What
//!   the engine itself hands out in order stays what it is in entity order, for
//!   no game can make that commute: an event an entity schedules gets the same
//!   sequence number, and the entities that take or free a table row keep their
//!   order among themselves (the row ids are state), while everything else moves
//!   around them. To know which entity takes what, the group is first applied in
//!   entity order to a throwaway copy of the world, so an effect must keep
//!   nothing outside the [`ApplyCtx`](crate::ApplyCtx) it is given. **A
//!   dependence among the entities that take or free rows is therefore not
//!   found**: they are never run in another order, so a green run says nothing
//!   about them (say, several effects that each remove a row and read a counter
//!   the others write). A dependence between one of them and an entity that
//!   takes no row still shows;
//! - the random streams of a system are keyed by its name
//!   ([`SystemKey`](crate::SystemKey)), not by its position, so the order does
//!   not change what any system draws;
//! - an event is the exception to "declared accesses say it all": the queue hands
//!   out every event's sequence number from one counter, and the number is state.
//!   Systems that **declare** event access ([`Access::events`](crate::Access::events)
//!   or [`Access::schedules`](crate::Access::schedules)) are treated as conflicting
//!   with one another whatever their tables say, and keep their order. A system
//!   that changes the queue without declaring it is not guessed at: while shuffling
//!   is on the tick stops with
//!   [`TickError::UndeclaredEventAccess`](crate::TickError::UndeclaredEventAccess),
//!   which names it, instead of letting the order it was run in show up as a
//!   different hash. With shuffling off nothing is checked. What this leaves out
//!   is an order dependence **through** the queue between declared systems: it
//!   cannot be told from an order the engine needs.
//!
//! The state must come out the same hash as without shuffling. When it does not,
//! the games' declared accesses are missing something (an effect that reads state
//! its system did not declare, a dependence between the entities of one system
//! that only [`Shuffle::entities`] shows). Commands, events and the commands' own
//! order are never shuffled: they are ordered by the engine's contract, not by
//! registration.

use parva_det::RngStream;

use crate::column::AnyColumn;
use crate::effect::PendingEffect;
use crate::reflect::ColumnMeta;
use crate::system::{Access, RegisteredSystem, SystemRegistry};
use crate::visit::TableVisitor;
use crate::world::World;

/// Tags that keep the shuffle's random streams of the stages apart.
const EFFECT_GROUPS: u32 = 1;
const EFFECT_ENTITIES: u32 = 2;
const EXCLUSIVE_ORDER: u32 = 3;

/// Switches order shuffling on, with its seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shuffle {
    /// The seed the orders are drawn from. Not the world seed, and not part of
    /// any hash: change it to try another order.
    pub seed: u64,
    /// Also permute the entities inside one system's effects (the engine's own
    /// allocations keep what entity order gives them, see the [module
    /// docs](self)).
    pub entities: bool,
}

impl Shuffle {
    /// Shuffles the systems only.
    pub fn systems(seed: u64) -> Shuffle {
        Shuffle {
            seed,
            entities: false,
        }
    }

    /// Shuffles the systems and the entities inside each system's effects.
    pub fn with_entities(seed: u64) -> Shuffle {
        Shuffle {
            seed,
            entities: true,
        }
    }

    fn stream(&self, tick: u64, stage: u32) -> RngStream {
        RngStream::new(self.seed, tick, stage, 0, 0)
    }

    /// The stream the entity orders of one tick are drawn from, system after
    /// system in the order their effects are applied.
    pub(crate) fn entity_stream(&self, tick: u64) -> RngStream {
        self.stream(tick, EFFECT_ENTITIES)
    }
}

/// Whether two systems may run in either order: their declared accesses do not
/// conflict, and they do not both use the event queue.
///
/// The queue is a write target shared by everything that schedules, publishes or
/// cancels an event: every event's sequence number comes from one counter, and the
/// number is state (the hash, the draws of the subscribers). Two systems that use
/// it leave different states in different orders, whatever their tables, so what
/// they **declare** about it ([`Access::events`](crate::Access::events),
/// [`Access::schedules`](crate::Access::schedules)) decides: both declaring means
/// they conflict. A system that uses the queue without declaring it is not
/// guessed at here: the tick reports it by name
/// ([`TickError::UndeclaredEventAccess`](crate::TickError::UndeclaredEventAccess)).
fn commute(a: &RegisteredSystem, b: &RegisteredSystem) -> bool {
    a.access().conflicts_with(b.access()).is_empty()
        && !a
            .access()
            .event_kinds()
            .iter()
            .any(|kind| b.access().can_cancel_event(*kind))
        && !(a.access().uses_event_queue() && b.access().uses_event_queue())
}

/// A random order of `0..count` that keeps every pair `conflicts` reports where
/// registration order has it: repeatedly picks, among the positions with no
/// earlier conflicting position still waiting, one at random.
fn linear_extension(
    count: usize,
    conflicts: impl Fn(usize, usize) -> bool,
    rng: &mut RngStream,
) -> Vec<usize> {
    let mut waiting: Vec<usize> = (0..count).collect();
    let mut order = Vec::with_capacity(count);
    while !waiting.is_empty() {
        let ready: Vec<usize> = (0..waiting.len())
            .filter(|at| {
                waiting[..*at]
                    .iter()
                    .all(|earlier| !conflicts(*earlier, waiting[*at]))
            })
            .collect();
        // The first waiting position is always ready, so `ready` is never empty.
        let pick = ready[bound(rng, ready.len())];
        order.push(waiting.remove(pick));
    }
    order
}

/// A number below `len` (which is not zero).
fn bound(rng: &mut RngStream, len: usize) -> usize {
    usize::try_from(rng.next_below(len as u64)).unwrap_or(0)
}

/// Reorders the effects, given sorted by `(system, entity, seq)`, system by
/// system as `shuffle` says. The effects of one system stay together, in entity
/// order: [`entity_order`] permutes them when they are applied.
pub(crate) fn shuffle_effects(
    shuffle: &Shuffle,
    tick: u64,
    systems: &SystemRegistry,
    pending: Vec<PendingEffect>,
) -> Vec<PendingEffect> {
    // Cut into one run per system.
    let mut runs: Vec<Vec<PendingEffect>> = Vec::new();
    for effect in pending {
        match runs.last_mut() {
            Some(run) if run.first().map(|first| first.system) == Some(effect.system) => {
                run.push(effect);
            }
            _ => runs.push(vec![effect]),
        }
    }

    let owners: Vec<Option<&RegisteredSystem>> = runs
        .iter()
        .map(|run| run.first().and_then(|first| systems.get(first.system)))
        .collect();
    let conflicts = |a: usize, b: usize| match (owners[a], owners[b]) {
        (Some(a), Some(b)) => !commute(a, b),
        _ => true,
    };
    let mut rng = shuffle.stream(tick, EFFECT_GROUPS);
    let order = linear_extension(runs.len(), conflicts, &mut rng);

    let mut slots: Vec<Option<Vec<PendingEffect>>> = runs.into_iter().map(Some).collect();
    let mut out = Vec::new();
    for index in order {
        out.extend(slots[index].take().into_iter().flatten());
    }
    out
}

/// A random order of the entity blocks of one system, `pinned.len()` of them,
/// in which the pinned ones keep their order among themselves.
pub(crate) fn entity_order(pinned: &[bool], rng: &mut RngStream) -> Vec<usize> {
    let mut order: Vec<usize> = (0..pinned.len()).collect();
    // Fisher-Yates, then the pinned blocks take the places they drew in their
    // own order.
    for at in (1..order.len()).rev() {
        let with = bound(rng, at + 1);
        order.swap(at, with);
    }
    let mut in_order = (0..pinned.len()).filter(|block| pinned[*block]);
    for block in &mut order {
        if pinned[*block] {
            *block = in_order.next().unwrap_or(*block);
        }
    }
    order
}

/// The allocator columns and scalars of every table `access` may write: they
/// change exactly when a row is taken or freed.
pub(crate) fn row_allocators(world: &World, access: &Access) -> Vec<u64> {
    let mut seen = Allocators(Vec::new());
    for name in world.table_names().filter(|name| access.can_write(name)) {
        if let Some(table) = world.any_table(name) {
            table.visit_dyn(&mut seen);
        }
    }
    seen.0
}

struct Allocators(Vec<u64>);

impl TableVisitor for Allocators {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        // `$` starts no column of a game: these are the allocator's.
        if meta.name.starts_with('$') {
            self.0.push(column.len() as u64);
            self.0.push(column.root_hash());
        }
    }

    fn scalar(&mut self, _name: &'static str, value: u64) {
        self.0.push(value);
    }
}

/// Reorders the exclusive systems due this tick, given in registration order.
pub(crate) fn shuffle_exclusive<'a>(
    shuffle: &Shuffle,
    tick: u64,
    due: Vec<&'a RegisteredSystem>,
) -> Vec<&'a RegisteredSystem> {
    let mut rng = shuffle.stream(tick, EXCLUSIVE_ORDER);
    let order = linear_extension(due.len(), |a, b| !commute(due[a], due[b]), &mut rng);
    order.into_iter().map(|index| due[index]).collect()
}
