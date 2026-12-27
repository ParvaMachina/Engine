//! Why an actor decided as it did: its turns captured **as they are taken**.
//!
//! The causality log keeps one compact record of every turn and no derivation
//! (ADR-021). To see the candidates, their score trees and what was known, the
//! tick is played again with a [`DecisionTracer`] installed as the simulation's
//! [probe](parva_sim::Sim::set_probe), watching one actor. A turn that is
//! watched writes down what it works out while it works it out, on the snapshot
//! it decides on: the scores are the ones it ranks by, not a second reading of a
//! state that has moved on. Watching changes nothing a turn does: the hashes are
//! the same with a tracer and without.
//!
//! What a profile does not pursue, and what was offered past the budget, is not
//! looked at and so is not here; [`TurnTrace::truncated`] says when the budget
//! cut something.

use std::sync::{Mutex, MutexGuard, PoisonError};

use parva_det::Fx;
use parva_rules::{ExplainNode, Value};
use parva_sim::{AiOrder, Source, SystemKey, TaggedRow};

use crate::budget::Usage;
use crate::turn::Verdict;

/// Which of the two turns was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnKind {
    /// Keeping goals.
    Strategy,
    /// Acting on them.
    Operation,
}

/// A cell a candidate's rules read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeRead {
    /// The table.
    pub table: &'static str,
    /// The column.
    pub column: &'static str,
    /// The slot of the row.
    pub row: u32,
    /// What the rules read; `None` when nothing is known.
    pub value: Option<Value>,
    /// Whether it was read as it is, from a report, or not known.
    pub source: Source,
    /// Ticks since the report was taken; `0` for a cell read as it is and for
    /// one that is not known.
    pub age: u64,
}

/// One candidate of a watched turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateTrace {
    /// The goal kind or action.
    pub name: &'static str,
    /// The row it is about.
    pub target: Option<TaggedRow>,
    /// The key it was offered under.
    pub exclusive: Option<u64>,
    /// The weighted score it was ranked by; `None` when it was
    /// [`Verdict::Ineligible`].
    pub score: Option<Fx>,
    /// What became of it.
    pub verdict: Verdict,
    /// The features the game offered it with.
    pub features: Vec<(&'static str, Fx)>,
    /// The weight of its rule, in percent: the score is the value of
    /// [`tree`](Self::tree) times this. `None` for a candidate whose rule was
    /// not worked out: one the profile has no rule for, one whose target is
    /// gone, and a goal kept with the priority it had because the budget cut the
    /// offers short (that one has a score and no tree).
    pub weight: Option<u32>,
    /// The rule's condition, worked out; `None` when it has none, and for a
    /// candidate that was not evaluated.
    pub condition: Option<ExplainNode>,
    /// The score expression, worked out; `None` when the condition did not hold
    /// or the candidate was not evaluated (its target is gone, or it is a goal
    /// kept because the budget cut the offers short).
    pub tree: Option<ExplainNode>,
    /// The cells of tables the condition and the score read.
    pub reads: Vec<KnowledgeRead>,
    /// The commands the game asked for when it was chosen.
    pub orders: Vec<AiOrder>,
}

/// One watched turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnTrace {
    /// The tick it was taken in.
    pub tick: u64,
    /// The system that took it.
    pub system: SystemKey,
    /// Which turn.
    pub kind: TurnKind,
    /// The actor.
    pub actor: TaggedRow,
    /// Every candidate looked at, best first.
    pub candidates: Vec<CandidateTrace>,
    /// What was used of the budget.
    pub used: Usage,
    /// Whether something was left out for a limit.
    pub truncated: bool,
}

/// Watches the turns of one actor. Share it with the simulation
/// ([`Sim::set_probe`](parva_sim::Sim::set_probe) takes an `Arc`), run, and ask
/// for [`turns`](Self::turns).
#[derive(Debug)]
pub struct DecisionTracer {
    table: String,
    row: u32,
    tick: Option<u64>,
    turns: Mutex<Vec<TurnTrace>>,
}

impl DecisionTracer {
    /// A tracer of the actor at slot `row` of the table called `table`: of its
    /// turns of `tick`, or with `None` of the latest tick in which it took one.
    pub fn new(table: impl Into<String>, row: u32, tick: Option<u64>) -> DecisionTracer {
        DecisionTracer {
            table: table.into(),
            row,
            tick,
            turns: Mutex::new(Vec::new()),
        }
    }

    /// The turns captured, in the order they were taken.
    pub fn turns(&self) -> Vec<TurnTrace> {
        self.lock().clone()
    }

    pub(crate) fn watches(&self, table: &str, row: u32, tick: u64) -> bool {
        self.table == table && self.row == row && self.tick.is_none_or(|wanted| wanted == tick)
    }

    pub(crate) fn record(&self, turn: TurnTrace) {
        let mut turns = self.lock();
        // Without a tick asked for, an earlier one is of no interest any more.
        if self.tick.is_none() && turns.iter().any(|kept| kept.tick != turn.tick) {
            turns.clear();
        }
        turns.push(turn);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<TurnTrace>> {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
