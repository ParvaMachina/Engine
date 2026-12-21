//! Fault injection: a development tool that makes the host's next tick fail on
//! purpose.
//!
//! The failure paths of the host (a halt, the readers keeping the last complete
//! snapshot, the recovery that follows) are worth testing against a game that
//! has no faulty system. A [`FaultPlan`] names a tick and what goes wrong in it;
//! the host raises it right before that tick would run, inside the same
//! protection a real failure has, so the host halts exactly as it would for a
//! system that panicked or returned an error.
//!
//! The fault is raised at a tick boundary, before the tick touches the world:
//! the world stays whole, and the simulation itself does not consider itself
//! halted (only the host does). A test of how a *half-applied* tick is treated
//! needs a faulty system in the game, not this tool.
//!
//! Nothing here changes what the simulation computes. A host without a plan
//! pays one `Option` check per tick; with one, the tick it names is the only
//! one that differs.
//!
//! [`SaveStall`] is the same kind of tool for background saves.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// What goes wrong in the faulted tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// The tick reports an error, as a system returning `Err` does.
    Error,
    /// The tick panics.
    Panic,
}

/// A failure scheduled for one tick.
///
/// A tick is named by the simulation's tick counter when it starts to run (what
/// a system sees as `ctx.tick()`): a plan for tick `5` fires in the tick the
/// simulation runs at counter `5`, and the [`HaltReason`](crate::HaltReason)
/// that follows names tick `5` too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultPlan {
    tick: u64,
    kind: FaultKind,
}

impl FaultPlan {
    /// A plan that makes tick `tick` fail the way `kind` says.
    pub fn new(tick: u64, kind: FaultKind) -> FaultPlan {
        FaultPlan { tick, kind }
    }

    /// A plan that makes tick `tick` panic.
    pub fn panic_at(tick: u64) -> FaultPlan {
        FaultPlan::new(tick, FaultKind::Panic)
    }

    /// A plan that makes tick `tick` report an error.
    pub fn error_at(tick: u64) -> FaultPlan {
        FaultPlan::new(tick, FaultKind::Error)
    }

    /// The tick that fails.
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// How it fails.
    pub fn kind(&self) -> FaultKind {
        self.kind
    }

    /// The message the failure carries, so a log or a halt reason says where it
    /// came from.
    pub(crate) fn message(&self) -> String {
        format!("injected {:?} fault at tick {}", self.kind, self.tick)
    }
}

/// The plan a host holds, fired once.
#[derive(Debug, Default)]
pub(crate) struct FaultSlot {
    plan: Option<FaultPlan>,
}

impl FaultSlot {
    pub(crate) fn set(&mut self, plan: FaultPlan) {
        self.plan = Some(plan);
    }

    pub(crate) fn clear(&mut self) {
        self.plan = None;
    }

    pub(crate) fn pending(&self) -> Option<FaultPlan> {
        self.plan
    }

    /// The plan, taken out, when the tick about to run is the one it names.
    pub(crate) fn take_for(&mut self, tick_about_to_run: u64) -> Option<FaultPlan> {
        match self.plan {
            Some(plan) if plan.tick == tick_about_to_run => self.plan.take(),
            _ => None,
        }
    }
}

/// A latch that holds background saves back until it is released: a development
/// tool for tests that need the simulation to run on while a save is in flight.
///
/// Give one to [`Host::stall_saves`](crate::Host::stall_saves); every background
/// save then waits on it, after it has taken its snapshot and before it writes.
/// A latch nobody releases lets a save wait for [`SaveStall::LIMIT`] and go on.
#[derive(Clone, Debug, Default)]
pub struct SaveStall {
    released: Arc<(Mutex<bool>, Condvar)>,
}

impl SaveStall {
    /// How long a save waits on an unreleased latch before it goes on.
    pub const LIMIT: Duration = Duration::from_secs(30);

    /// A latch that holds.
    pub fn new() -> SaveStall {
        SaveStall::default()
    }

    /// Lets the saves through, now and from then on.
    pub fn release(&self) {
        let (flag, wake) = &*self.released;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
    }

    pub(crate) fn wait(&self) {
        let (flag, wake) = &*self.released;
        let guard = flag.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = wake.wait_timeout_while(guard, SaveStall::LIMIT, |released| !*released);
    }
}
