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
//!   entities of one system commute, which the declarations cannot promise;
//! - the random streams of a system are keyed by its registration index, not by
//!   its position, so the order does not change what any system draws;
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

use crate::effect::PendingEffect;
use crate::system::{RegisteredSystem, SystemRegistry};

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
    /// Also permute the entities inside one system's effects.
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

/// Reorders the effects, given sorted by `(system, entity, seq)`, as `shuffle`
/// says. The effects of one system stay together.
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
    let mut entity_rng = shuffle.stream(tick, EFFECT_ENTITIES);
    let mut out = Vec::new();
    for index in order {
        let Some(run) = slots[index].take() else {
            continue;
        };
        if shuffle.entities {
            out.extend(shuffle_entities(run, &mut entity_rng));
        } else {
            out.extend(run);
        }
    }
    out
}

/// Permutes the blocks of consecutive effects that share an entity, keeping the
/// order inside each block.
fn shuffle_entities(run: Vec<PendingEffect>, rng: &mut RngStream) -> Vec<PendingEffect> {
    let mut blocks: Vec<Vec<PendingEffect>> = Vec::new();
    for effect in run {
        match blocks.last_mut() {
            Some(block) if block.first().map(|first| first.entity) == Some(effect.entity) => {
                block.push(effect);
            }
            _ => blocks.push(vec![effect]),
        }
    }
    // Fisher-Yates over the blocks.
    for at in (1..blocks.len()).rev() {
        let with = bound(rng, at + 1);
        blocks.swap(at, with);
    }
    blocks.into_iter().flatten().collect()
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
