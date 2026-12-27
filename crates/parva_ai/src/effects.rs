//! Everything that writes the two tables.
//!
//! A turn is a decide system, so it changes nothing itself: it emits these
//! effects. The ceilings per actor are kept here, where the rows are written.

use parva_det::Fx;
use parva_sim::{ApplyCtx, Effect, RawRef, SystemError, TaggedRow};

use crate::tables::{
    AiGoal, AiGoalTable, AiMemory, AiMemoryTable, MAX_GOALS, MAX_MEMORIES, Memory, split,
};
use crate::turn::Stage;

fn full(table: &str) -> SystemError {
    SystemError::Failed(format!("the `{table}` table is full"))
}

fn key_of(actor: TaggedRow, place: u32) -> (RawRef, RawRef) {
    (
        RawRef::from_raw(actor.raw),
        RawRef::tagged(place, actor.table),
    )
}

/// A goal a strategy turn wants the actor to hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Wanted {
    pub(crate) kind: u32,
    pub(crate) target: Option<TaggedRow>,
    pub(crate) priority: Fx,
    /// Ticks it holds for, counted when it is adopted.
    pub(crate) lifetime: u64,
}

/// Makes the goals of an actor the wanted ones: a goal it already holds keeps
/// its stage and its dates, one no longer wanted or expired goes, a new one
/// takes a free place.
pub(crate) struct SetGoals {
    pub(crate) actor: TaggedRow,
    /// At most [`MAX_GOALS`], no two alike.
    pub(crate) wanted: Vec<Wanted>,
}

impl Effect for SetGoals {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let now = ctx.tick();
        let table = ctx.table_mut::<AiGoalTable>()?;
        let mut taken = [false; MAX_GOALS as usize];
        let mut held = vec![false; self.wanted.len()];
        for goal in table.of(self.actor) {
            let wanted = self
                .wanted
                .iter()
                .position(|wanted| wanted.kind == goal.kind && wanted.target == goal.target)
                .filter(|_| goal.expires_at > now);
            let (actor, place) = key_of(self.actor, goal.place);
            match wanted {
                Some(index) if !held[index] => {
                    held[index] = true;
                    taken[goal.place as usize % taken.len()] = true;
                    if goal.priority != self.wanted[index].priority
                        && let Some(id) = table.find(actor, place)
                    {
                        table.set_priority(id, self.wanted[index].priority);
                    }
                }
                _ => {
                    table.remove_pair(actor, place);
                }
            }
        }
        let new = self.wanted.iter().zip(held).filter(|(_, held)| !held);
        for (wanted, _) in new {
            let Some(free) = taken.iter().position(|taken| !taken) else {
                break;
            };
            taken[free] = true;
            let (actor, place) = key_of(self.actor, u32::try_from(free).unwrap_or(MAX_GOALS));
            let (target_table, target) = split(wanted.target);
            table
                .upsert(AiGoal {
                    actor,
                    place,
                    kind: wanted.kind,
                    target_table,
                    target,
                    priority: wanted.priority,
                    stage: Stage::Prepare as u32,
                    adopted_at: now,
                    expires_at: now.saturating_add(wanted.lifetime),
                })
                .map_err(|_| full("ai_goal"))?;
        }
        Ok(())
    }
}

/// Moves a goal to a stage, or closes it.
pub(crate) struct Advance {
    pub(crate) actor: TaggedRow,
    pub(crate) kind: u32,
    pub(crate) target: Option<TaggedRow>,
    /// The new stage; `None` closes the goal.
    pub(crate) stage: Option<Stage>,
}

impl Effect for Advance {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let table = ctx.table_mut::<AiGoalTable>()?;
        // By what the goal is, not by its place: a strategy turn of the same tick
        // may have given the place to another goal.
        let Some(goal) = table
            .of(self.actor)
            .into_iter()
            .find(|goal| goal.kind == self.kind && goal.target == self.target)
        else {
            return Ok(());
        };
        let (actor, place) = key_of(self.actor, goal.place);
        match self.stage {
            Some(stage) => {
                if let Some(id) = table.find(actor, place) {
                    table.set_stage(id, stage as u32);
                }
            }
            None => {
                table.remove_pair(actor, place);
            }
        }
        Ok(())
    }
}

/// Writes a memory entry of an actor: the one about the same key and subject, or
/// else a free place, or else the entry that expires soonest.
///
/// A game emits it for a note of its own ([`Vocabulary`](crate::Vocabulary));
/// the framework writes the entries of actions itself.
#[derive(Clone, Copy, Debug)]
pub struct Remember {
    /// Who remembers.
    pub actor: TaggedRow,
    /// What it is about.
    pub key: u32,
    /// The row it is about.
    pub subject: Option<TaggedRow>,
    /// What is remembered.
    pub value: Fx,
    /// Ticks until it is forgotten.
    pub lifetime: u64,
}

impl Effect for Remember {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let now = ctx.tick();
        let table = ctx.table_mut::<AiMemoryTable>()?;
        let entries = table.of(self.actor);
        let same = entries
            .iter()
            .find(|entry| entry.key == self.key && entry.subject == self.subject);
        let free =
            || (0..MAX_MEMORIES).find(|place| entries.iter().all(|entry| entry.place != *place));
        let soonest = || {
            entries
                .iter()
                .min_by_key(|entry| (entry.expires_at, entry.place))
                .map(|entry| entry.place)
        };
        let place = same
            .map(|entry| entry.place)
            .or_else(free)
            .or_else(soonest)
            .unwrap_or(0);
        let (actor, place) = key_of(self.actor, place);
        let (subject_table, subject) = split(self.subject);
        table
            .upsert(AiMemory {
                actor,
                place,
                key: self.key,
                subject_table,
                subject,
                value: self.value,
                updated_at: now,
                expires_at: now.saturating_add(self.lifetime),
            })
            .map_err(|_| full("ai_memory"))?;
        Ok(())
    }
}

/// Removes the entries of `actor` that `gone` picks; says whether there was one.
fn remove_where(
    ctx: &mut ApplyCtx<'_>,
    actor: TaggedRow,
    gone: impl Fn(&Memory) -> bool,
) -> Result<bool, SystemError> {
    // Looked up for reading first: a write copies the chunk it touches.
    let places: Vec<u32> = ctx
        .table::<AiMemoryTable>()?
        .of(actor)
        .into_iter()
        .filter(gone)
        .map(|entry| entry.place)
        .collect();
    if places.is_empty() {
        return Ok(false);
    }
    let table = ctx.table_mut::<AiMemoryTable>()?;
    for place in places {
        let (actor, place) = key_of(actor, place);
        table.remove_pair(actor, place);
    }
    Ok(true)
}

/// Forgets what an actor remembers about a key and a subject.
#[derive(Clone, Copy, Debug)]
pub struct Forget {
    /// Who forgets.
    pub actor: TaggedRow,
    /// What it was about.
    pub key: u32,
    /// The row it was about.
    pub subject: Option<TaggedRow>,
}

impl Effect for Forget {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        remove_where(ctx, self.actor, |entry| {
            entry.key == self.key && entry.subject == self.subject
        })?;
        Ok(())
    }
}

/// Drops the entries of an actor that have expired.
pub(crate) struct Prune {
    pub(crate) actor: TaggedRow,
}

impl Effect for Prune {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let now = ctx.tick();
        remove_where(ctx, self.actor, |entry| entry.expires_at <= now)?;
        Ok(())
    }
}

/// Says that the order of `actor` for the action `action` on `target` went
/// through. A command calls it from [`Command::apply`](parva_sim::Command::apply)
/// with the actor, the action and the target the AI ordered it for.
///
/// This is how a turn learns of a refusal: a refused command leaves no trace in
/// the state, so an order that nothing confirmed by the actor's next turn was
/// refused, and the same order waits longer each time. Calling it for a command
/// no AI asked for does no harm. An action with
/// [`Confirm::ByCommand`](crate::Confirm) whose command never calls it looks
/// refused every time.
///
/// Returns whether an order was waiting.
///
/// # Errors
///
/// The world has no `ai_memory` table, or the context may not write it.
pub fn confirm(
    ctx: &mut ApplyCtx<'_>,
    actor: TaggedRow,
    action: u32,
    target: Option<TaggedRow>,
) -> Result<bool, SystemError> {
    remove_where(ctx, actor, |entry| {
        entry.key == action && entry.subject == target
    })
}

/// Drops every goal and memory of `actor`: for a game that removes the actor's
/// row.
///
/// # Errors
///
/// The world has no such tables, or the context may not write them.
pub fn forget_actor(ctx: &mut ApplyCtx<'_>, actor: TaggedRow) -> Result<(), SystemError> {
    remove_where(ctx, actor, |_| true)?;
    let places: Vec<u32> = ctx
        .table::<AiGoalTable>()?
        .of(actor)
        .into_iter()
        .map(|goal| goal.place)
        .collect();
    if places.is_empty() {
        return Ok(());
    }
    let table = ctx.table_mut::<AiGoalTable>()?;
    for place in places {
        let (actor, place) = key_of(actor, place);
        table.remove_pair(actor, place);
    }
    Ok(())
}
