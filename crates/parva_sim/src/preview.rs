//! Action preview (ADR-011): what a command would do, without doing it.
//!
//! A preview runs the **real** command on a copy of the world: it validates it,
//! applies it, and reports what changed, then throws the copy away. Nothing is
//! written to the simulation: the world, its hash, its command log and its queues
//! are what they were. Copying a world copies pointers (ADR-008), so the cost is
//! the command's own work plus the comparison, which descends the state's Merkle
//! tree and so costs what changed ([`diff`]).
//!
//! The report shows the **immediate** effect only: the cells the command wrote,
//! the events it scheduled and the notifications it raised. It does not show what
//! later ticks do with them.
//!
//! **Randomness.** A command that draws random numbers gets other draws when it
//! really runs (its random stream depends on its sequence number), so a preview
//! shows one possible outcome. The report says when that is the case:
//! [`PreviewReport::random`] is set when the command asked its context for a
//! random stream at all ([`ApplyCtx::rng_calls`]), whatever it did with the draw.

use crate::calendar::Clock;
use crate::command::{Command, Denial, Issuer};
use crate::diff::{Change, diff};
use crate::effect::{ApplyCtx, Origin, Outputs};
use crate::events::EventHandlers;
use crate::notify::{Notes, Notification};
use crate::tick::{Sim, SimConfig};
use crate::world::{Snapshot, World};

/// How many differences a preview reports by default.
pub const DEFAULT_PREVIEW_LIMIT: u32 = 1024;

/// The sequence number a previewed command is given: the real one is not known
/// before the command is submitted.
const PREVIEW_SEQ: u64 = 0;

/// What a preview needs to know about the simulation besides the state.
#[derive(Clone, Copy)]
pub struct PreviewEnv<'a> {
    /// Maps the snapshot's tick to a date.
    pub clock: &'a Clock,
    /// The event handlers (a command may schedule only kinds that have one).
    pub handlers: &'a EventHandlers,
    /// The settings (seed, notification bound, history capacity).
    pub config: &'a SimConfig,
    /// The most differences to report.
    pub limit: u32,
}

impl<'a> PreviewEnv<'a> {
    /// The environment of a simulation, reporting up to
    /// [`DEFAULT_PREVIEW_LIMIT`] differences.
    pub fn new(
        clock: &'a Clock,
        handlers: &'a EventHandlers,
        config: &'a SimConfig,
    ) -> PreviewEnv<'a> {
        PreviewEnv {
            clock,
            handlers,
            config,
            limit: DEFAULT_PREVIEW_LIMIT,
        }
    }

    /// The same environment, reporting up to `limit` differences.
    #[must_use]
    pub fn with_limit(mut self, limit: u32) -> PreviewEnv<'a> {
        self.limit = limit;
        self
    }
}

/// What a command would do. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewReport {
    /// What the command changed, cell by cell (rows added or removed are one
    /// entry per table), tables in name order.
    pub changes: Vec<Change>,
    /// Whether more changed than the limit allowed.
    pub truncated: bool,
    /// How many events the command scheduled.
    pub events_scheduled: u32,
    /// The notifications it raised, oldest first.
    pub notifications: Vec<Notification>,
    /// Whether the command drew random numbers, so that the real run (other
    /// draws) may differ from this one.
    pub random: bool,
}

/// What the run of the command left behind.
struct Outcome {
    world: World,
    notes: Vec<Notification>,
    rng_calls: u32,
}

fn run_on_copy<C: Command>(
    snapshot: &Snapshot,
    env: &PreviewEnv<'_>,
    info: &crate::calendar::TickInfo,
    issuer: Issuer,
    command: &C,
) -> Result<Outcome, Denial> {
    let mut world = snapshot.as_world().clone();
    let mut notes = Notes::new(env.config.max_notifications);
    let rng_calls = {
        let mut ctx = ApplyCtx::new(
            &mut world,
            None,
            info,
            env.handlers,
            Outputs {
                notes: &mut notes,
                history_capacity: env.config.event_history_capacity,
                probe: None,
            },
            env.config.seed,
            Origin::command(issuer, PREVIEW_SEQ),
        );
        command.apply(&mut ctx)?;
        ctx.rng_calls()
    };
    Ok(Outcome {
        world,
        notes: notes.drain().items,
        rng_calls,
    })
}

/// Previews `command` of `issuer` on `snapshot`. See the [module docs](self).
///
/// # Errors
///
/// The [`Denial`] the command gives: from its `validate` against the snapshot, or
/// from its `apply`. `preview.unavailable` when the snapshot's tick has no date.
pub fn preview_on<C: Command>(
    snapshot: &Snapshot,
    env: &PreviewEnv<'_>,
    issuer: Issuer,
    command: &C,
) -> Result<PreviewReport, Denial> {
    command.validate(snapshot, issuer)?;
    let info = env
        .clock
        .info_at(snapshot.tick())
        .map_err(|_| Denial::new("preview.unavailable"))?;
    let outcome = run_on_copy(snapshot, env, &info, issuer, command)?;
    let random = outcome.rng_calls > 0;

    let before = snapshot.as_world();
    let changes = diff(before, &outcome.world, env.limit);
    let events_scheduled = outcome
        .world
        .events()
        .iter()
        .filter(|event| !before.events().contains(event.handle))
        .count();
    Ok(PreviewReport {
        changes: changes.changes,
        truncated: changes.truncated,
        events_scheduled: u32::try_from(events_scheduled).unwrap_or(u32::MAX),
        notifications: outcome.notes,
        random,
    })
}

impl Sim {
    /// Previews `command` of `issuer` against the current state: what it would
    /// change, without changing anything. See the [module docs](self).
    ///
    /// Commands still waiting for their tick boundary are not part of the state
    /// it is previewed on.
    ///
    /// # Errors
    ///
    /// The [`Denial`] the command gives; `preview.unregistered_command` when its
    /// type was not registered (it could never run).
    pub fn preview<C: Command>(
        &self,
        issuer: Issuer,
        command: &C,
    ) -> Result<PreviewReport, Denial> {
        if !self.command_registry().contains(C::KIND) {
            return Err(Denial::new("preview.unregistered_command"));
        }
        let env = PreviewEnv::new(self.clock(), self.event_handlers(), self.config());
        preview_on(&self.snapshot(), &env, issuer, command)
    }
}
