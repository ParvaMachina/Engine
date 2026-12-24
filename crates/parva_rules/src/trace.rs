//! Why a content event did or did not happen, as seen while it was decided
//! (ADR-021): a development tool.
//!
//! A trigger is pure, so its explanation is exact on the state it was evaluated
//! on, and only there: the event runtime weighs an event in the middle of a tick
//! (at the pulse, and again when it fires), and the state at the end of the tick
//! is another one. An [`EventTracer`] installed as the simulation's
//! [probe](parva_sim::Sim::set_probe) is told at those very moments, so a replay
//! played with it can answer:
//!
//! - for every firing decided in one tick: what the trigger said, with every
//!   value, when the event was drawn and when it fired, or which event, option or
//!   recurring action started it, under which conditions;
//! - for one event and one row ([`Watch`]): what the trigger says at that tick,
//!   when the row was last drawn for and how that went, the last firing, and
//!   everything that can start the event with the conditions it last met.
//!
//! The tracer only reads. A run with it is the run without it: same state, same
//! hashes, same draws.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use parva_det::Fx;

use crate::eval::{Ctx, Value};
use crate::event::{EventDef, EventSet};
use crate::explain::ExplainNode;

/// The event and the row a tracer follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
    /// Id of the event definition.
    pub event: String,
    /// Slot of the row, in the table the event is scoped to.
    pub slot: u32,
}

/// What the trigger of an event said on one state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    /// The tick it was evaluated in.
    pub tick: u64,
    /// Whether `once` and `cooldown_days` allowed the event.
    pub history_allows: bool,
    /// The trigger's tree with every value; `None` when the event has none.
    pub trigger: Option<ExplainNode>,
}

impl Evaluation {
    pub(crate) fn of(def: &EventDef, ctx: &Ctx<'_>, slot: u32, tick: u64) -> Evaluation {
        Evaluation {
            tick,
            history_allows: def.history_allows(ctx, slot),
            trigger: def.explain_trigger(ctx),
        }
    }

    /// Whether the trigger held (an event without one always does).
    pub fn holds(&self) -> bool {
        self.trigger
            .as_ref()
            .is_none_or(|tree| tree.value == Value::Bool(true))
    }
}

/// The draw of an event for a row at a pulse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draw {
    /// What the trigger said.
    pub evaluation: Evaluation,
    /// The chance per pulse the draw was made with; `None` when nothing was
    /// drawn, because the trigger or the history did not allow it.
    pub probability: Option<Fx>,
    /// Whether the draw succeeded and queued the event.
    pub drawn: bool,
}

/// One condition on the way to a `trigger_event` effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    /// The value the way there needs.
    pub expected: bool,
    /// The condition's tree with every value.
    pub tree: ExplainNode,
}

impl Condition {
    /// Whether the condition had the value needed.
    pub fn met(&self) -> bool {
        self.tree.value == Value::Bool(self.expected)
    }
}

/// What kind of effect list starts an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StarterKind {
    /// The `immediate` effects of an event.
    Immediate,
    /// The effects of an option of an event.
    Option,
    /// The effects of a recurring action.
    Recurring,
}

/// What starts (or could have started) an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Starter {
    /// What kind of effect list it is.
    pub kind: StarterKind,
    /// Id of the event or recurring action.
    pub id: String,
    /// For an option: its id.
    pub option: Option<String>,
}

/// One run of a [`Starter`] for one row, as far as a started event is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarterRun {
    /// The effect list.
    pub starter: Starter,
    /// The tick it ran (or, for a recurring action whose trigger did not hold,
    /// was weighed) in.
    pub tick: u64,
    /// Table and packed raw id of the row it ran for.
    pub row: (&'static str, u64),
    /// For the options of an event: the one that was taken.
    pub chosen: Option<String>,
    /// The conditions on the way to the `trigger_event` effect, outermost first.
    pub conditions: Vec<Condition>,
    /// Whether it asked for the event.
    pub started: bool,
}

/// Where a firing came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A pulse drew it; `None` when that was before the run began.
    Pulse(Option<Box<Draw>>),
    /// A `trigger_event` effect started it; `None` when that was before the run
    /// began.
    Chain(Option<Box<StarterRun>>),
}

/// Why a queued event did not happen when it came due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// The row the event was queued for is gone (its slot is empty, or holds
    /// another row).
    RowGone,
    /// The tick already had as many firings as chained events may follow.
    ChainBudget,
    /// The trigger, `once` or the cooldown no longer allowed it.
    NotAllowed,
}

/// A queued event coming due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firing {
    /// The tick it came due in.
    pub tick: u64,
    /// Sequence number of the queued event.
    pub event_seq: u64,
    /// Id of the event definition.
    pub event: String,
    /// Table and packed raw id of the row it came due for.
    pub row: (&'static str, u64),
    /// Where it came from.
    pub cause: Cause,
    /// The trigger and the history on the state it came due on. A drawn event
    /// needs both to happen, a chained one only the history. `None` when the row
    /// is gone: there was nothing to evaluate them on.
    pub evaluation: Option<Evaluation>,
    /// Why it did not happen; `None` when it fired.
    pub dropped: Option<Dropped>,
}

/// Where a watched event and row stand in the watched tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The trigger on the state the pulse of the tick sees.
    pub evaluation: Evaluation,
    /// The chance per pulse on that state; `None` for an event only a chain
    /// starts.
    pub probability: Option<Fx>,
    /// Whether the row was live.
    pub live: bool,
}

/// What a tracer saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Traced {
    /// The events that came due in the traced tick.
    pub firings: Vec<Firing>,
    /// The watched event and row in the traced tick.
    pub standing: Option<Standing>,
    /// The last pulse that weighed the watched event for the watched row.
    pub last_draw: Option<Draw>,
    /// The last time the watched event came due for the watched row.
    pub last_firing: Option<Firing>,
    /// The last run of every effect list that can start the watched event,
    /// for the watched row as the target.
    pub starters: Vec<StarterRun>,
}

#[derive(Debug, Default)]
struct State {
    /// Draws of the running tick, by event index and slot, until queued.
    drawn: BTreeMap<(u32, u32), Draw>,
    /// The trigger of a recurring action as it was decided on, by action index
    /// and slot, until the action's effect runs.
    decided: BTreeMap<(usize, u32), ExplainNode>,
    /// What queued an event, by its sequence number, until it comes due.
    queued: BTreeMap<u64, Cause>,
    starters: BTreeMap<(StarterKind, String, Option<String>), StarterRun>,
    seen: Traced,
}

/// Follows the content events of one run; see the [module docs](self).
///
/// Installed with [`Sim::set_probe`](parva_sim::Sim::set_probe) as an
/// `Arc<EventTracer>` before the run is played.
#[derive(Debug)]
pub struct EventTracer {
    tick: u64,
    watch: Option<Watch>,
    state: Mutex<State>,
}

impl EventTracer {
    /// A tracer of the firings decided in `tick`, and of `watch` up to it.
    pub fn new(tick: u64, watch: Option<Watch>) -> EventTracer {
        EventTracer {
            tick,
            watch,
            state: Mutex::default(),
        }
    }

    /// The traced tick.
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// What is followed besides the tick.
    pub fn watch(&self) -> Option<&Watch> {
        self.watch.as_ref()
    }

    /// What was seen so far.
    pub fn traced(&self) -> Traced {
        let state = self.state();
        let mut seen = state.seen.clone();
        seen.starters = state.starters.values().cloned().collect();
        seen
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a firing of `tick` is kept: of the traced tick, or a watched one
    /// up to it.
    pub(crate) fn keeps(&self, tick: u64, watched: bool) -> bool {
        tick == self.tick || (watched && tick <= self.tick)
    }

    /// The event queued as `seq` came due and is of no interest.
    pub(crate) fn forget(&self, seq: u64) {
        self.state().queued.remove(&seq);
    }

    /// The watch, when it is on the event `def` and the row `slot`.
    pub(crate) fn watches(&self, set: &EventSet, def: u32, slot: u32) -> bool {
        self.watch
            .as_ref()
            .is_some_and(|watch| watch.slot == slot && set.index_of(&watch.event) == Some(def))
    }

    /// The recurring action `action` was decided on for `slot`: its trigger on
    /// the state of the decision, which [`EventTracer::take_decided`] hands to
    /// the effect (by then other effects may have changed the state).
    pub(crate) fn decided(&self, action: usize, slot: u32, trigger: ExplainNode) {
        self.state().decided.insert((action, slot), trigger);
    }

    /// The trigger [`EventTracer::decided`] left for the action and the slot.
    pub(crate) fn take_decided(&self, action: usize, slot: u32) -> Option<ExplainNode> {
        self.state().decided.remove(&(action, slot))
    }

    /// A pulse weighed the watched event for the watched row.
    pub(crate) fn weighed(&self, draw: Draw) {
        self.state().seen.last_draw = Some(draw);
    }

    /// A pulse drew `def` for `slot`; [`EventTracer::queued_draw`] follows.
    pub(crate) fn drew(&self, def: u32, slot: u32, draw: Draw) {
        self.state().drawn.insert((def, slot), draw);
    }

    /// The drawn event of `def` and `slot` was queued as `seq`.
    pub(crate) fn queued_draw(&self, def: u32, slot: u32, seq: u64) {
        let mut state = self.state();
        let draw = state.drawn.remove(&(def, slot)).map(Box::new);
        state.queued.insert(seq, Cause::Pulse(draw));
    }

    /// An effect list queued an event as `seq`.
    pub(crate) fn queued_chain(&self, seq: u64, run: Option<StarterRun>) {
        self.state()
            .queued
            .insert(seq, Cause::Chain(run.map(Box::new)));
    }

    /// An effect list that can start the watched event ran.
    pub(crate) fn starter_ran(&self, run: StarterRun) {
        let key = (
            run.starter.kind,
            run.starter.id.clone(),
            run.starter.option.clone(),
        );
        self.state().starters.insert(key, run);
    }

    /// The standing of the watched event and row in the traced tick.
    pub(crate) fn stands(&self, standing: Standing) {
        self.state().seen.standing = Some(standing);
    }

    /// The event queued as `firing.event_seq` came due. `chained` says what it
    /// was when nothing saw it queued.
    pub(crate) fn came_due(&self, mut firing: Firing, chained: bool, watched: bool) {
        let mut state = self.state();
        firing.cause = state
            .queued
            .remove(&firing.event_seq)
            .unwrap_or(if chained {
                Cause::Chain(None)
            } else {
                Cause::Pulse(None)
            });
        if watched && firing.tick <= self.tick {
            state.seen.last_firing = Some(firing.clone());
        }
        if firing.tick == self.tick {
            state.seen.firings.push(firing);
        }
    }
}
