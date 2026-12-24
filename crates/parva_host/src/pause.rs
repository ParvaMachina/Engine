//! Pausing a running host for something that waits outside the simulation.
//!
//! A game gives the host a [`PauseCondition`]: a read-only look at the world that names, as keys
//! of the game's own choosing, what waits for somebody (a decision of the player, say). The host
//! looks after every tick it runs. At the first tick after which a key is there that was not
//! before, it runs no further tick: it pauses, publishes that tick and says why
//! ([`Status::Held`](crate::Status::Held)). Nothing depends on how often anybody looks at the
//! host, so nothing is missed at any speed, or while nobody looks at all.
//!
//! The condition cannot change the simulation, and nothing of it is state: hashes, saves,
//! command logs and replays are those of a run without one.
//!
//! - A key pauses once. While it stays, running on does not pause for it again; when it goes and
//!   comes back, it does.
//! - Stepped ticks count: [`Host::step`](crate::Host::step) stops at the same tick, and the steps
//!   left are dropped.
//! - Setting the speed ends the hold. A player's controls ask with
//!   [`Host::request_speed`](crate::Host::request_speed) instead, which leaves a hold they have
//!   not been shown in force and only changes the speed it goes back to.
//! - A condition set on a host that runs pauses it at once when something waits already.
//! - A seek pauses as always, and what waits at the tick it reaches counts as seen.
//! - A failed tick halts the host as always; the condition is not asked about it.
//! - [`run_headless`](crate::run_headless) and replays have no host and never pause.
//!
//! A host that replaces another around the same simulation takes over what the first remembered
//! ([`PauseMemory`]), so that it does not pause for the same things again.

use std::collections::BTreeSet;
use std::sync::Arc;

use parva_sim::World;

use crate::speed::Speed;

/// What a world has waiting, as keys.
type Look = dyn Fn(&World, &mut BTreeSet<u64>) + Send + Sync;

/// A read-only rule of a game that names what waits in a world. See the [module docs](self).
///
/// The host asks it after every tick, on the thread that runs the ticks: it should be cheap.
#[derive(Clone)]
pub struct PauseCondition(Arc<Look>);

impl PauseCondition {
    /// A condition that collects, into the set it is given, a key for everything that waits in
    /// the world. A key names the same thing from one tick to the next.
    pub fn new(
        waiting: impl Fn(&World, &mut BTreeSet<u64>) + Send + Sync + 'static,
    ) -> PauseCondition {
        PauseCondition(Arc::new(waiting))
    }

    /// The keys that wait in `world`.
    pub fn waiting(&self, world: &World) -> BTreeSet<u64> {
        let mut keys = BTreeSet::new();
        (self.0)(world, &mut keys);
        keys
    }
}

impl std::fmt::Debug for PauseCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PauseCondition").finish_non_exhaustive()
    }
}

/// Why a host paused itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    /// The tick the first of the keys appeared at; the host ran none after it.
    pub tick: u64,
    /// The keys that appeared, ascending. Some may have gone since.
    pub keys: Vec<u64>,
    /// The speed the host ran at when it paused; [`Speed::Paused`] when it was only stepped.
    pub resume: Speed,
}

impl Hold {
    /// Whether this and `other` stop for the same: the speed to go back to aside.
    pub fn same_as(&self, other: &Hold) -> bool {
        self.tick == other.tick && self.keys == other.keys
    }
}

/// What a host with a [`PauseCondition`] remembers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PauseMemory {
    /// The keys that waited at the last look: they do not pause again.
    pub seen: BTreeSet<u64>,
    /// The hold in force.
    pub hold: Option<Hold>,
}
