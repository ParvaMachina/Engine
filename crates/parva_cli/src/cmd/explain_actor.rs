//! The decisions of one actor: `explain --actor`.
//!
//! A row system ([`parva_sim::SystemSpec::decide_each`]) leaves one record per
//! row in the causality log: what was looked at, what was chosen, what was asked
//! for and whether the row did anything. The replay is played with that log on
//! and, for a game whose actors decide with `parva_ai`, with a
//! [`DecisionTracer`] watching the actor, which captures the candidates and
//! their score trees **as the decision is taken**, on the state it was taken on
//! (ADR-021). What became of an order is read from the command records of the
//! next tick.

use std::collections::BTreeSet;
use std::sync::Arc;

use parva_ai::{CandidateTrace, DecisionTracer, KnowledgeRead, TurnKind, TurnTrace, Verdict};
use parva_sim::{
    AiDecision, AiOrder, AiOutcome, AiRecord, CausalityLog, CommandSource, Decision,
    DecisionOutcome, Sim, Source, TaggedRow,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::explain::{DenialOut, ExplainOut};
use super::state::State;
use crate::codes;
use crate::output::CliError;

/// The eliminated candidates of a turn that are shown, the best ones first.
pub const ELIMINATED_SHOWN: usize = 5;
/// The ticks a `state.no_decision` error names, the latest ones.
const TICKS_NAMED: usize = 8;

/// The actor `--actor` names, before the table is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActorSpec {
    /// The actor table; `None` when only the slot was given.
    pub(crate) table: Option<String>,
    /// The slot of the row.
    pub(crate) row: u32,
}

impl ActorSpec {
    /// Reads `SLOT` or `TABLE=SLOT`.
    pub(crate) fn parse(text: &str) -> Result<ActorSpec, CliError> {
        let malformed = || {
            CliError::new(
                codes::USAGE_INVALID,
                format!("--actor `{text}` is not SLOT or TABLE=SLOT"),
            )
        };
        let (table, slot) = match text.split_once('=') {
            Some((table, slot)) => (Some(table.trim().to_owned()), slot),
            None => (None, text),
        };
        if table.as_ref().is_some_and(String::is_empty) {
            return Err(malformed());
        }
        let row = slot.trim().parse().map_err(|_| malformed())?;
        Ok(ActorSpec { table, row })
    }

    /// The table of the row systems of `sim` the actor is a row of.
    pub(crate) fn table_in(&self, sim: &Sim) -> Result<&'static str, CliError> {
        let tables: BTreeSet<&'static str> = sim
            .systems()
            .iter()
            .filter_map(|system| system.row_table())
            .collect();
        let listed = || {
            tables
                .iter()
                .map(|table| format!("`{table}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if tables.is_empty() {
            return Err(CliError::new(
                codes::QUERY_REJECTED,
                "no system of this game decides row by row, so there is no actor to explain",
            ));
        }
        match &self.table {
            Some(wanted) => tables
                .iter()
                .copied()
                .find(|table| *table == wanted.as_str())
                .ok_or_else(|| {
                    CliError::new(
                        codes::QUERY_REJECTED,
                        format!(
                            "--actor `{wanted}={}`: no system decides for the rows of `{wanted}`; they do for those of {}",
                            self.row,
                            listed()
                        ),
                    )
                }),
            None => match (tables.first(), tables.len()) {
                (Some(table), 1) => Ok(table),
                _ => Err(CliError::new(
                    codes::USAGE_INVALID,
                    format!(
                        "--actor {}: systems decide for the rows of {}; name one as TABLE=SLOT",
                        self.row,
                        listed()
                    ),
                )),
            },
        }
    }
}

/// An actor being watched while a replay is played.
pub(crate) struct Watched {
    /// Its table.
    pub(crate) table: &'static str,
    /// The slot of its row.
    pub(crate) row: u32,
    /// The tick asked for; `None` for the last one it decided in.
    pub(crate) tick: Option<u64>,
    /// The latest ticks, before the one asked for, in which it decided, oldest
    /// first. They are noted as the replay is played, since the ring of the
    /// causality log may have pushed their records out by the end of it.
    pub(crate) decided: Vec<u64>,
    /// What captures its turns.
    pub(crate) tracer: Arc<DecisionTracer>,
}

impl Watched {
    /// Notes whether the actor decided in the tick `sim` just played.
    pub(crate) fn note(&mut self, sim: &Sim) {
        let (Some(log), Some(tick)) = (sim.causality(), sim.tick().checked_sub(1)) else {
            return;
        };
        if self.tick.is_some_and(|wanted| tick >= wanted) {
            return;
        }
        let decided = log
            .ai_decisions()
            .rev()
            .take_while(|record| record.tick == tick)
            .any(|record| self.is_of(record));
        if decided {
            self.decided.push(tick);
            if self.decided.len() > TICKS_NAMED {
                self.decided.remove(0);
            }
        }
    }

    fn is_of(&self, record: &AiRecord) -> bool {
        record.decision.table == self.table && slot_of(record.decision.actor) == self.row
    }

    /// The last tick the actor decided in, when that was asked for and the log no
    /// longer holds it: the replay then has to be played to that tick.
    pub(crate) fn pushed_out(&self, sim: &Sim) -> Option<u64> {
        let last = self
            .decided
            .last()
            .copied()
            .filter(|_| self.tick.is_none())?;
        let held = sim.causality().is_some_and(|log| {
            log.ai_decisions()
                .any(|record| record.tick == last && self.is_of(record))
        });
        (!held).then_some(last)
    }
}

/// Something an actor chose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChosenOut {
    /// The action or goal.
    pub name: String,
    /// The row it is about, `table index:generation`.
    pub target: Option<String>,
    /// The score it was chosen with.
    pub score: String,
}

/// A command an actor asked for, and what became of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct OrderOut {
    /// Who it was issued for.
    pub issuer: u32,
    /// The command's kind.
    pub command: String,
    /// The tick at whose boundary it runs: the one after the decision.
    pub tick: u64,
    /// `applied`, `rejected`, `pending` (the replay ends before that tick) or
    /// `unknown` (the log no longer holds it).
    pub outcome: String,
    /// Why it was refused.
    pub denial: Option<DenialOut>,
}

/// What was used of a turn's budget.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BudgetOut {
    /// Candidates offered.
    pub candidates: u32,
    /// Nodes visited.
    pub nodes: u32,
    /// Route searches made.
    pub routes: u32,
    /// Orders given.
    pub orders: u32,
}

/// A feature a candidate was offered with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FeatureOut {
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: String,
}

/// A cell the rules of a candidate read, and how old that knowledge is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct KnowledgeOut {
    /// `table.column`.
    pub column: String,
    /// The slot of the row.
    pub row: u32,
    /// What the rules read; absent when nothing is known.
    pub value: Option<String>,
    /// `live`, `report` or `unknown`.
    pub source: String,
    /// Ticks since the report was taken; `0` for `live` and `unknown`.
    pub age: u64,
}

/// One candidate of a turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CandidateOut {
    /// Its place in the ranking, from `1`.
    pub rank: u32,
    /// The action or goal.
    pub name: String,
    /// The row it is about, `table index:generation`.
    pub target: Option<String>,
    /// The weighted score; absent for an ineligible candidate.
    pub score: Option<String>,
    /// `chosen`, `ineligible`, `not_positive`, `backing_off`, `outranked`,
    /// `declined` or `over_budget`.
    pub verdict: String,
    /// For `backing_off`: the first tick it may be ordered again.
    pub retry_at: Option<u64>,
    /// The weight of its rule, in percent; absent when its rule was not worked
    /// out in this turn (it has no `tree` then).
    pub weight: Option<u32>,
    /// The features the game offered it with.
    pub features: Vec<FeatureOut>,
    /// The rule's condition, part by part.
    pub condition: Option<ExplainOut>,
    /// The score expression, part by part; the score is its value times the weight.
    pub tree: Option<ExplainOut>,
    /// The cells the rules read, with their age.
    pub knowledge: Vec<KnowledgeOut>,
    /// The commands asked for when it was chosen.
    pub orders: Vec<OrderOut>,
}

/// One turn of the actor, worked out again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TurnOut {
    /// `strategy` or `operation`.
    pub turn: String,
    /// What was used of the budget.
    pub budget: BudgetOut,
    /// Whether a limit left something out.
    pub truncated: bool,
    /// The candidates chosen, best first.
    pub chosen: Vec<CandidateOut>,
    /// The best of the others, best first.
    pub eliminated: Vec<CandidateOut>,
    /// Eliminated candidates not shown.
    pub eliminated_omitted: u32,
}

/// What one system decided for the actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ActorDecisionOut {
    /// The system.
    pub system: String,
    /// `acted`, `nothing` or `failed`.
    pub outcome: String,
    /// For `failed`: how.
    pub failure: Option<String>,
    /// Candidates looked at.
    pub considered: u32,
    /// Candidates that got a score.
    pub scored: u32,
    /// Nodes walked to find candidates.
    pub nodes: u32,
    /// Route searches made.
    pub routes: u32,
    /// Units taken of the row's work budget.
    pub work: u32,
    /// Whether a limit left something out.
    pub truncated: bool,
    /// What was chosen, with the scores of the run.
    pub chosen: Vec<ChosenOut>,
    /// The commands asked for, and what became of them.
    pub orders: Vec<OrderOut>,
    /// The turns behind it, with their candidates and score trees; empty when
    /// the system took no `parva_ai` turn for the actor.
    pub turns: Vec<TurnOut>,
}

/// The decisions of one actor in one tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ActorOut {
    /// The actor table.
    pub table: String,
    /// The slot of the row.
    pub row: u32,
    /// The row's id, `index:generation`.
    pub actor: String,
    /// The tick the decisions were taken in.
    pub decided_tick: u64,
    /// Records the ring of decisions pushed out.
    pub dropped: u64,
    /// One entry for each system that decided for it, in the order they ran.
    pub decisions: Vec<ActorDecisionOut>,
}

/// Explains the decisions of the watched actor of a replayed `state`.
pub(super) fn explain(state: &State) -> Result<ActorOut, CliError> {
    let (Some(sim), Some(watched)) = (state.sim(), state.watched()) else {
        return Err(super::state::needs_replay(state, "--actor"));
    };
    let Some(log) = sim.causality() else {
        return Err(CliError::new(
            codes::INTERNAL,
            "the causality log was not switched on".to_owned(),
        ));
    };
    let decided_tick = watched.tick.or_else(|| watched.decided.last().copied());
    let at: Vec<&AiRecord> = log
        .ai_decisions()
        .filter(|record| Some(record.tick) == decided_tick && watched.is_of(record))
        .collect();
    let (Some(decided_tick), Some(first)) = (decided_tick, at.first()) else {
        return Err(no_decision(sim, watched));
    };
    let actor = super::cells::id_text(first.decision.actor);
    let turns = watched.tracer.turns();
    let decisions = at
        .iter()
        .map(|record| {
            let turns: Vec<&TurnTrace> = turns
                .iter()
                .filter(|turn| turn.tick == decided_tick && turn.system == record.decision.system)
                .collect();
            decision_out(sim, log, record, &turns)
        })
        .collect();
    Ok(ActorOut {
        table: watched.table.to_owned(),
        row: watched.row,
        actor,
        decided_tick,
        dropped: log.ai_dropped(),
        decisions,
    })
}

fn slot_of(raw: u64) -> u32 {
    u32::try_from(raw & u64::from(u32::MAX)).unwrap_or(u32::MAX)
}

/// Why there is nothing to explain: no such actor, or one that did not decide then.
fn no_decision(sim: &Sim, watched: &Watched) -> CliError {
    let Watched {
        table,
        row,
        tick,
        ref decided,
        ..
    } = *watched;
    let live = sim
        .world()
        .any_table(table)
        .and_then(|rows| rows.slot_info(row))
        .is_some_and(|(_, live)| live);
    if !live && decided.is_empty() {
        return CliError::new(
            codes::QUERY_REJECTED,
            format!("row {row} of `{table}` is not a live row"),
        );
    }
    let ticks = decided;
    let when = tick.map_or_else(
        || "in the ticks played".to_owned(),
        |tick| format!("in tick {tick}"),
    );
    let known = if ticks.is_empty() {
        String::new()
    } else {
        let listed: Vec<String> = ticks.iter().map(u64::to_string).collect();
        format!("; it decided in tick(s) {}", listed.join(", "))
    };
    CliError::new(
        codes::STATE_NO_DECISION,
        format!("row {row} of `{table}` made no decision {when}{known}"),
    )
    .with_details(serde_json::json!({
        "table": table,
        "row": row,
        "tick": tick,
        "decided_ticks": ticks,
    }))
}

/// `table index:generation`, or the table's tag when the world has no such table.
fn row_text(sim: &Sim, row: TaggedRow) -> String {
    let table = sim
        .world()
        .table_by_tag(row.table)
        .map_or_else(|| format!("table#{}", row.table.0), str::to_owned);
    format!("{table} {}", super::cells::id_text(row.raw))
}

/// The orders of one record, each with what became of it at the next boundary.
fn resolve(sim: &Sim, log: &CausalityLog, record: &AiRecord) -> Vec<OrderOut> {
    let decision = &record.decision;
    let tick = record.tick.saturating_add(1);
    let commands: Vec<_> = log
        .at_tick(tick)
        .filter_map(|logged| match &logged.decision {
            Decision::Command(command)
                if command.source
                    == CommandSource::Internal {
                        system: decision.system,
                    } =>
            {
                Some(command)
            }
            _ => None,
        })
        .collect();
    let same = |one: &AiOrder, other: &AiOrder| one == other;
    // The commands of one system run in row order, so identical ones asked for
    // by earlier rows come first.
    let earlier: Vec<&AiOrder> = log
        .ai_decisions()
        .filter(|other| {
            other.tick == record.tick
                && other.id < record.id
                && other.decision.system == decision.system
        })
        .flat_map(|other| other.decision.orders.iter())
        .collect();
    decision
        .orders
        .iter()
        .enumerate()
        .map(|(index, order)| {
            let skip = earlier.iter().filter(|other| same(other, order)).count()
                + decision.orders[..index]
                    .iter()
                    .filter(|other| same(other, order))
                    .count();
            let found = commands
                .iter()
                .filter(|command| {
                    command.issuer == order.issuer
                        && command.kind == order.kind
                        && command.payload == order.payload
                })
                .nth(skip);
            let (outcome, denial) = match found.map(|command| &command.outcome) {
                Some(DecisionOutcome::Applied) => ("applied", None),
                Some(DecisionOutcome::Rejected(denial)) => {
                    ("rejected", Some(DenialOut::of(denial)))
                }
                None if sim.tick() <= tick => ("pending", None),
                None => ("unknown", None),
            };
            OrderOut {
                issuer: order.issuer.0,
                command: order.kind.to_owned(),
                tick,
                outcome: outcome.to_owned(),
                denial,
            }
        })
        .collect()
}

fn decision_out(
    sim: &Sim,
    log: &CausalityLog,
    record: &AiRecord,
    turns: &[&TurnTrace],
) -> ActorDecisionOut {
    let AiDecision {
        system_name,
        considered,
        scored,
        nodes,
        routes,
        work,
        truncated,
        ref chosen,
        ref orders,
        ref outcome,
        ..
    } = record.decision;
    let resolved = resolve(sim, log, record);
    let (outcome, failure) = match outcome {
        AiOutcome::Acted => ("acted", None),
        AiOutcome::Nothing => ("nothing", None),
        AiOutcome::Failed(failure) => ("failed", Some(failure.to_string())),
    };
    // The orders of the candidates, in the order they were asked for.
    let mut open: Vec<(&AiOrder, &OrderOut)> = orders.iter().zip(&resolved).collect();
    let turns = turns
        .iter()
        .map(|turn| turn_out(sim, turn, &mut open))
        .collect();
    ActorDecisionOut {
        system: system_name.to_owned(),
        outcome: outcome.to_owned(),
        failure,
        considered,
        scored,
        nodes,
        routes,
        work,
        truncated,
        chosen: chosen
            .iter()
            .map(|one| ChosenOut {
                name: one.name.to_owned(),
                target: one.target.map(|row| row_text(sim, row)),
                score: one.score.to_string(),
            })
            .collect(),
        orders: resolved,
        turns,
    }
}

fn turn_out(sim: &Sim, turn: &TurnTrace, open: &mut Vec<(&AiOrder, &OrderOut)>) -> TurnOut {
    let mut chosen = Vec::new();
    let mut eliminated = Vec::new();
    let mut omitted = 0u32;
    for (rank, candidate) in (1u32..).zip(&turn.candidates) {
        if candidate.verdict == Verdict::Chosen {
            let orders = candidate
                .orders
                .iter()
                .filter_map(|order| {
                    let index = open.iter().position(|(asked, _)| *asked == order)?;
                    Some(open.remove(index).1.clone())
                })
                .collect();
            chosen.push(candidate_out(sim, rank, candidate, orders));
        } else if eliminated.len() < ELIMINATED_SHOWN {
            eliminated.push(candidate_out(sim, rank, candidate, Vec::new()));
        } else {
            omitted = omitted.saturating_add(1);
        }
    }
    TurnOut {
        turn: match turn.kind {
            TurnKind::Strategy => "strategy",
            TurnKind::Operation => "operation",
        }
        .to_owned(),
        budget: BudgetOut {
            candidates: turn.used.candidates,
            nodes: turn.used.nodes,
            routes: turn.used.routes,
            orders: turn.used.orders,
        },
        truncated: turn.truncated,
        chosen,
        eliminated,
        eliminated_omitted: omitted,
    }
}

fn candidate_out(
    sim: &Sim,
    rank: u32,
    candidate: &CandidateTrace,
    orders: Vec<OrderOut>,
) -> CandidateOut {
    let (verdict, retry_at) = match candidate.verdict {
        Verdict::Chosen => ("chosen", None),
        Verdict::Ineligible => ("ineligible", None),
        Verdict::NotPositive => ("not_positive", None),
        Verdict::BackingOff { until } => ("backing_off", Some(until)),
        Verdict::Outranked => ("outranked", None),
        Verdict::Declined => ("declined", None),
        Verdict::OverBudget => ("over_budget", None),
    };
    CandidateOut {
        rank,
        name: candidate.name.to_owned(),
        target: candidate.target.map(|row| row_text(sim, row)),
        score: candidate.score.map(|score| score.to_string()),
        verdict: verdict.to_owned(),
        retry_at,
        weight: candidate.weight,
        features: candidate
            .features
            .iter()
            .map(|(name, value)| FeatureOut {
                name: (*name).to_owned(),
                value: value.to_string(),
            })
            .collect(),
        condition: candidate.condition.as_ref().map(ExplainOut::of),
        tree: candidate.tree.as_ref().map(ExplainOut::of),
        knowledge: candidate.reads.iter().map(knowledge_out).collect(),
        orders,
    }
}

fn knowledge_out(read: &KnowledgeRead) -> KnowledgeOut {
    KnowledgeOut {
        column: format!("{}.{}", read.table, read.column),
        row: read.row,
        value: read.value.map(|value| value.to_string()),
        source: match read.source {
            Source::Live => "live",
            Source::Report => "report",
            Source::Unknown => "unknown",
        }
        .to_owned(),
        age: read.age,
    }
}

impl ActorOut {
    /// The text form.
    pub(super) fn text(&self) -> String {
        let mut text = format!(
            "{} {} in tick {}: {} decision(s)",
            self.table,
            self.actor,
            self.decided_tick,
            self.decisions.len()
        );
        for decision in &self.decisions {
            text.push_str(&format!(
                "\n{}: {} ({} looked at, {} scored{})",
                decision.system,
                decision.outcome,
                decision.considered,
                decision.scored,
                if decision.truncated {
                    ", truncated"
                } else {
                    ""
                }
            ));
            if let Some(failure) = &decision.failure {
                text.push_str(&format!("\n  {failure}"));
            }
            for turn in &decision.turns {
                text.push_str(&format!("\n  {} turn", turn.turn));
                for candidate in turn.chosen.iter().chain(&turn.eliminated) {
                    candidate.render(&mut text);
                }
                if turn.eliminated_omitted > 0 {
                    text.push_str(&format!(
                        "\n    and {} more eliminated",
                        turn.eliminated_omitted
                    ));
                }
            }
            // What a system chose without a turn the tracer saw.
            if decision.turns.is_empty() {
                for chosen in &decision.chosen {
                    text.push_str(&format!(
                        "\n  chose {}{} = {}",
                        chosen.name,
                        on(chosen.target.as_deref()),
                        chosen.score
                    ));
                }
            }
            for order in decision.orders_outside_candidates() {
                order.render("\n  ", &mut text);
            }
        }
        text
    }
}

impl ActorDecisionOut {
    /// The orders no candidate shown asked for: the ones the system gave
    /// outside its turns, and all of them when it took none.
    fn orders_outside_candidates(&self) -> Vec<&OrderOut> {
        let mut left: Vec<&OrderOut> = self.orders.iter().collect();
        let candidates = self
            .turns
            .iter()
            .flat_map(|turn| turn.chosen.iter().chain(&turn.eliminated));
        for shown in candidates.flat_map(|candidate| &candidate.orders) {
            if let Some(index) = left.iter().position(|order| *order == shown) {
                left.remove(index);
            }
        }
        left
    }
}

fn on(target: Option<&str>) -> String {
    target.map_or(String::new(), |target| format!(" on {target}"))
}

impl OrderOut {
    fn render(&self, lead: &str, text: &mut String) {
        text.push_str(&format!(
            "{lead}order {} (issuer {}) at tick {}: {}",
            self.command, self.issuer, self.tick, self.outcome
        ));
        if let Some(denial) = &self.denial {
            text.push_str(&format!(" ({})", denial.key));
        }
    }
}

impl CandidateOut {
    fn render(&self, text: &mut String) {
        text.push_str(&format!(
            "\n    {}. {}{}: {}",
            self.rank,
            self.name,
            on(self.target.as_deref()),
            self.verdict
        ));
        if let Some(score) = &self.score {
            text.push_str(&format!(", score {score}"));
            match self.weight {
                Some(weight) => text.push_str(&format!(" (weight {weight}%)")),
                None => text.push_str(" (kept, not worked out again)"),
            }
        }
        if let Some(until) = self.retry_at {
            text.push_str(&format!(", again at tick {until}"));
        }
        let mut tree = String::new();
        for (label, node) in [("when", &self.condition), ("score", &self.tree)] {
            if let Some(node) = node {
                tree.push_str(&format!("      {label}:\n"));
                node.render(4, &mut tree);
            }
        }
        for read in &self.knowledge {
            tree.push_str(&format!(
                "      knows {}[{}] = {} ({}{})\n",
                read.column,
                read.row,
                read.value.as_deref().unwrap_or("?"),
                read.source,
                if read.source == "report" {
                    format!(", {} tick(s) old", read.age)
                } else {
                    String::new()
                }
            ));
        }
        if !tree.is_empty() {
            text.push('\n');
            text.push_str(tree.trim_end_matches('\n'));
        }
        for order in &self.orders {
            order.render("\n      ", text);
        }
    }
}
