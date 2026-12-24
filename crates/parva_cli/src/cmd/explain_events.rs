//! The content events of `explain`: why one fired, was started, or did not
//! happen.
//!
//! Everything here comes from an [`EventTracer`] the replay was played with, so
//! a trigger's values are the ones of the state it was evaluated on, in the
//! middle of its tick, and not of the state the tick ended with.

use parva_rules::event::{EventDef, EventRuntime, EventSet};
use parva_rules::{
    Cause, Condition, Draw, Dropped, Evaluation, ExplainKind, Firing, Starter, StarterKind,
    StarterRun, Traced, Value,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::explain::ExplainOut;
use crate::codes;
use crate::output::CliError;

/// What the trigger of an event said on one state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EvaluationOut {
    /// The tick it was evaluated in.
    pub tick: u64,
    /// Whether `once` and `cooldown_days` allowed the event.
    pub history_allows: bool,
    /// Whether the trigger held; `true` for an event without one.
    pub holds: bool,
    /// The trigger with every value; absent for an event without one.
    pub trigger: Option<ExplainOut>,
    /// When the trigger did not hold: the conditions that made it so.
    pub unmet: Vec<ExplainOut>,
}

impl EvaluationOut {
    fn of(evaluation: &Evaluation) -> EvaluationOut {
        EvaluationOut {
            tick: evaluation.tick,
            history_allows: evaluation.history_allows,
            holds: evaluation.holds(),
            trigger: evaluation.trigger.as_ref().map(ExplainOut::of),
            unmet: evaluation
                .trigger
                .iter()
                .flat_map(|tree| tree.unmet())
                .map(ExplainOut::of)
                .collect(),
        }
    }

    fn render(&self, depth: usize, out: &mut String) {
        let holds = match (&self.trigger, self.holds) {
            (None, _) => "no trigger",
            (Some(_), true) => "the trigger holds",
            (Some(_), false) => "the trigger does not hold",
        };
        let history = if self.history_allows {
            ""
        } else {
            ", `once` or the cooldown forbids it"
        };
        line(out, depth, &format!("tick {}: {holds}{history}", self.tick));
        if let Some(tree) = &self.trigger {
            tree.render(depth + 1, out);
        }
        // Their values are in the tree above.
        if !self.unmet.is_empty() {
            line(out, depth + 1, "did not hold:");
            for condition in &self.unmet {
                line(
                    out,
                    depth + 2,
                    &format!("{} = {}", condition.text, condition.value),
                );
            }
        }
    }
}

/// The draw of an event for a row at a pulse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DrawOut {
    /// What the trigger said.
    pub evaluation: EvaluationOut,
    /// The chance per pulse; absent when nothing was drawn, because the trigger
    /// or the history did not allow it.
    pub probability: Option<String>,
    /// Whether the draw succeeded and queued the event.
    pub drawn: bool,
}

impl DrawOut {
    fn of(draw: &Draw) -> DrawOut {
        DrawOut {
            evaluation: EvaluationOut::of(&draw.evaluation),
            probability: draw.probability.map(|chance| chance.to_string()),
            drawn: draw.drawn,
        }
    }

    fn render(&self, depth: usize, out: &mut String) {
        let outcome = match (&self.probability, self.drawn) {
            (None, _) => "not allowed, so nothing was drawn".to_owned(),
            (Some(chance), true) => format!("drawn (chance {chance})"),
            (Some(chance), false) => format!("not drawn (chance {chance})"),
        };
        line(out, depth, &outcome);
        self.evaluation.render(depth + 1, out);
    }
}

/// One condition on the way to a `trigger_event` effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ConditionOut {
    /// The value the way there needs.
    pub expected: bool,
    /// Whether it had that value.
    pub met: bool,
    /// The condition with every value.
    pub tree: ExplainOut,
}

impl ConditionOut {
    fn of(condition: &Condition) -> ConditionOut {
        let mut tree = ExplainOut::of(&condition.tree);
        tree.kind = super::explain::kind_name(ExplainKind::Condition).to_owned();
        ConditionOut {
            expected: condition.expected,
            met: condition.tree.value == Value::Bool(condition.expected),
            tree,
        }
    }
}

/// An effect list that starts, or can start, an event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StarterOut {
    /// `immediate` (the effects of an event when it fires), `option` (the
    /// effects of one of its options) or `recurring_action`.
    pub kind: String,
    /// Id of the event or recurring action.
    pub id: String,
    /// For `option`: the option's id.
    pub option: Option<String>,
    /// The tick it last ran in (or was weighed in); absent when it did not run
    /// for this target since the replay begins.
    pub tick: Option<u64>,
    /// Table of the row it ran for.
    pub table: Option<String>,
    /// The row it ran for (`index:generation`).
    pub scope: Option<String>,
    /// For `option`: the option that was taken.
    pub chosen: Option<String>,
    /// Whether it asked for the event.
    pub started: bool,
    /// The conditions on the way to the `trigger_event`, outermost first.
    pub conditions: Vec<ConditionOut>,
}

fn starter_kind(kind: StarterKind) -> &'static str {
    match kind {
        StarterKind::Immediate => "immediate",
        StarterKind::Option => "option",
        StarterKind::Recurring => "recurring_action",
    }
}

impl StarterOut {
    fn never_ran(starter: &Starter) -> StarterOut {
        StarterOut {
            kind: starter_kind(starter.kind).to_owned(),
            id: starter.id.clone(),
            option: starter.option.clone(),
            tick: None,
            table: None,
            scope: None,
            chosen: None,
            started: false,
            conditions: Vec::new(),
        }
    }

    fn of(run: &StarterRun) -> StarterOut {
        StarterOut {
            tick: Some(run.tick),
            table: Some(run.row.0.to_owned()),
            scope: Some(super::cells::id_text(run.row.1)),
            chosen: run.chosen.clone(),
            started: run.started,
            conditions: run.conditions.iter().map(ConditionOut::of).collect(),
            ..StarterOut::never_ran(&run.starter)
        }
    }

    fn name(&self) -> String {
        match (self.kind.as_str(), &self.option) {
            ("option", Some(option)) => format!("option `{option}` of event `{}`", self.id),
            ("recurring_action", _) => format!("recurring action `{}`", self.id),
            _ => format!("event `{}`", self.id),
        }
    }

    fn render(&self, depth: usize, out: &mut String) {
        let (Some(tick), Some(table), Some(scope)) = (self.tick, &self.table, &self.scope) else {
            let never = "did not run towards this row since the replay begins";
            line(out, depth, &format!("{}: {never}", self.name()));
            return;
        };
        let chosen = self
            .chosen
            .as_ref()
            .filter(|chosen| self.option.as_ref() != Some(*chosen))
            .map_or(String::new(), |chosen| format!(", `{chosen}` was chosen"));
        let started = if self.started {
            "started it"
        } else {
            "did not start it"
        };
        line(
            out,
            depth,
            &format!(
                "{}: tick {tick} for {table} {scope}{chosen}, {started}",
                self.name()
            ),
        );
        for condition in &self.conditions {
            line(out, depth + 1, &format!("needs {}:", condition.expected));
            condition.tree.render(depth + 2, out);
        }
    }
}

/// A queued content event coming due: what made it happen, or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FiringExplanationOut {
    /// The tick it came due in.
    pub tick: u64,
    /// Sequence number of the queued event.
    pub event_seq: u64,
    /// Id of the event definition.
    pub event: String,
    /// Table of the row it came due for.
    pub table: String,
    /// That row (`index:generation`).
    pub scope: String,
    /// `pulse` (drawn) or `chain` (started by an effect).
    pub origin: String,
    /// Whether it fired.
    pub fired: bool,
    /// Why it did not: `row_gone`, `chain_budget` or `not_allowed`.
    pub dropped: Option<String>,
    /// The trigger and the history on the state it came due on. A drawn event
    /// needs both to happen, a chained one only the history. Absent when the row
    /// is gone.
    pub evaluation: Option<EvaluationOut>,
    /// For `pulse`: the draw that queued it; absent when that was before the
    /// replay begins.
    pub draw: Option<DrawOut>,
    /// For `chain`: what started it; absent when that was before the replay
    /// begins.
    pub started_by: Option<StarterOut>,
}

impl FiringExplanationOut {
    pub(crate) fn of(firing: &Firing) -> FiringExplanationOut {
        let (origin, draw, started_by) = match &firing.cause {
            Cause::Pulse(draw) => ("pulse", draw.as_deref().map(DrawOut::of), None),
            Cause::Chain(run) => ("chain", None, run.as_deref().map(StarterOut::of)),
        };
        FiringExplanationOut {
            tick: firing.tick,
            event_seq: firing.event_seq,
            event: firing.event.clone(),
            table: firing.row.0.to_owned(),
            scope: super::cells::id_text(firing.row.1),
            origin: origin.to_owned(),
            fired: firing.dropped.is_none(),
            dropped: firing.dropped.map(|dropped| {
                match dropped {
                    Dropped::RowGone => "row_gone",
                    Dropped::ChainBudget => "chain_budget",
                    Dropped::NotAllowed => "not_allowed",
                }
                .to_owned()
            }),
            evaluation: firing.evaluation.as_ref().map(EvaluationOut::of),
            draw,
            started_by,
        }
    }

    pub(crate) fn render(&self, depth: usize, out: &mut String) {
        let what = match &self.dropped {
            None => "fired".to_owned(),
            Some(reason) => format!("did not fire ({reason})"),
        };
        line(
            out,
            depth,
            &format!(
                "`{}` {what} for {} {} in tick {}",
                self.event, self.table, self.scope, self.tick
            ),
        );
        if let Some(evaluation) = &self.evaluation {
            line(out, depth + 1, "when it came due:");
            evaluation.render(depth + 2, out);
        }
        if self.origin == "chain" {
            match &self.started_by {
                Some(starter) => {
                    line(out, depth + 1, "started by:");
                    starter.render(depth + 2, out);
                }
                None => line(out, depth + 1, "started before the replay begins"),
            }
        } else {
            match &self.draw {
                Some(draw) => {
                    line(out, depth + 1, "queued by a draw:");
                    draw.render(depth + 2, out);
                }
                None => line(out, depth + 1, "queued before the replay begins"),
            }
        }
    }
}

/// One event and one row: where they stand, and what happened before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EventStandingOut {
    /// Id of the event definition.
    pub event: String,
    /// Table of the row.
    pub table: String,
    /// The row's slot.
    pub row: u32,
    /// The tick explained.
    pub decided_tick: u64,
    /// Never drawn: only an effect starts it.
    pub triggered_only: bool,
    /// Fires at most once per row.
    pub once: bool,
    /// Days after a firing during which it cannot fire again for the row.
    pub cooldown_days: u32,
    /// The trigger on the state the draws of `decided_tick` were made on.
    pub now: EvaluationOut,
    /// The chance per pulse on that state; absent for a `triggered_only` event.
    pub probability: Option<String>,
    /// The last pulse that weighed the event for the row.
    pub last_draw: Option<DrawOut>,
    /// The last time it came due for the row.
    pub last_firing: Option<FiringExplanationOut>,
    /// Every effect list that can start the event, with the last time it ran
    /// towards this row.
    pub starters: Vec<StarterOut>,
}

impl EventStandingOut {
    pub(crate) fn render(&self, out: &mut String) {
        line(
            out,
            0,
            &format!(
                "event `{}` for {} row {} in tick {}",
                self.event, self.table, self.row, self.decided_tick
            ),
        );
        line(out, 1, "trigger in this tick:");
        self.now.render(2, out);
        match &self.probability {
            Some(chance) => line(out, 1, &format!("chance per pulse: {chance}")),
            None => line(out, 1, "never drawn: only an effect starts it"),
        }
        if !self.triggered_only {
            match &self.last_draw {
                Some(draw) => {
                    line(out, 1, "last weighed by a pulse:");
                    draw.render(2, out);
                }
                None => line(out, 1, "no pulse weighed it since the replay begins"),
            }
        }
        match &self.last_firing {
            Some(firing) => {
                line(out, 1, "last time it came due:");
                firing.render(2, out);
            }
            None => line(out, 1, "it did not come due since the replay begins"),
        }
        if !self.starters.is_empty() {
            line(out, 1, "what can start it:");
            for starter in &self.starters {
                starter.render(2, out);
            }
        }
    }
}

fn line(out: &mut String, depth: usize, text: &str) {
    out.push_str(&"  ".repeat(depth));
    out.push_str(text);
    out.push('\n');
}

/// Every effect list of `set` that can start the event `id`.
fn starters_of(set: &EventSet, id: &str) -> Vec<Starter> {
    let starts = |program: &parva_rules::EffectProgram| {
        program
            .triggered_events()
            .iter()
            .any(|event| event.id == id)
    };
    let mut out = Vec::new();
    for def in set.events() {
        if starts(def.immediate()) {
            out.push(Starter {
                kind: StarterKind::Immediate,
                id: def.id().to_owned(),
                option: None,
            });
        }
        for option in def.options() {
            if starts(option.effects()) {
                out.push(Starter {
                    kind: StarterKind::Option,
                    id: def.id().to_owned(),
                    option: Some(option.id().to_owned()),
                });
            }
        }
    }
    for def in set.recurring() {
        if starts(def.effects()) {
            out.push(Starter {
                kind: StarterKind::Recurring,
                id: def.id().to_owned(),
                option: None,
            });
        }
    }
    out
}

/// The definition `--event` names.
pub(crate) fn definition<'a>(
    runtime: Option<&'a EventRuntime>,
    id: &str,
) -> Result<&'a EventDef, CliError> {
    let set = runtime
        .ok_or_else(|| {
            CliError::new(
                codes::QUERY_REJECTED,
                "--event: this game has no content events".to_owned(),
            )
        })?
        .set();
    set.index_of(id)
        .and_then(|index| set.get(index))
        .ok_or_else(|| {
            CliError::new(
                codes::QUERY_REJECTED,
                format!("--event `{id}`: the content has no such event"),
            )
        })
}

/// The answer of `--event` for the row `slot`, from what the tracer saw.
pub(crate) fn standing(
    set: &EventSet,
    def: &EventDef,
    slot: u32,
    decided_tick: u64,
    traced: &Traced,
) -> Result<EventStandingOut, CliError> {
    let Some(standing) = traced.standing.as_ref().filter(|standing| standing.live) else {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!(
                "row {slot} of `{}` was not a row the event is weighed for in tick {decided_tick}",
                def.table()
            ),
        ));
    };
    let starters = starters_of(set, def.id())
        .iter()
        .map(|starter| {
            traced
                .starters
                .iter()
                .find(|run| run.starter == *starter)
                .map_or_else(|| StarterOut::never_ran(starter), StarterOut::of)
        })
        .collect();
    Ok(EventStandingOut {
        event: def.id().to_owned(),
        table: def.table().to_owned(),
        row: slot,
        decided_tick,
        triggered_only: def.is_triggered_only(),
        once: def.is_once(),
        cooldown_days: def.cooldown_days(),
        now: EvaluationOut::of(&standing.evaluation),
        probability: standing.probability.map(|chance| chance.to_string()),
        last_draw: traced.last_draw.as_ref().map(DrawOut::of),
        last_firing: traced.last_firing.as_ref().map(FiringExplanationOut::of),
        starters,
    })
}
