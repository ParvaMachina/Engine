//! The two turns of an actor.
//!
//! A **strategy** turn, run rarely, keeps the actor's goals: the game offers the
//! goals it could have, the profile scores them, and the best [`MAX_GOALS`] are
//! the goals the actor holds.
//!
//! An **operation** turn, run often, acts on them: the game offers actions, the
//! profile scores them, and the best are turned into commands, which run at the
//! next tick boundary and are validated there like anyone's (ADR-011).
//!
//! Both are run from a row system over the actor table, one row and so one actor
//! at a time: an error or a panic in one actor's turn drops only that actor's
//! turn. Staggering the two systems spreads the actors over the period; offset
//! them ([`Schedule::starting_after`](parva_sim::Schedule::starting_after)) to
//! keep them off the day everything else runs on.
//!
//! # Targets
//!
//! A target is a row, not a slot: an offer or a held goal whose row is gone is
//! never scored against whatever took its slot. That a row exists is no secret
//! (ADR-031), so this is read from the state, and a system declares the tables
//! of its targets for reading.
//!
//! # Order
//!
//! Candidates are ranked by score, highest first; equal scores by the name of
//! the goal kind or action, then by target row (no target first, then slot), and
//! last by the order they were offered in.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::sync::Arc;

use parva_det::{Fx, RngStream};
use parva_rules::{ColumnRef, Ctx, DataSource, ExplainNode, KnownData};
use parva_sim::{
    ActorView, AiOrder, ChosenOption, DecideCtx, EffectSink, LiveRows, RawRef, RowId, Source,
    SystemError, TaggedRow, WorkBudget,
};

use crate::budget::{Budget, Limits, Usage};
use crate::effects::{Advance, Prune, Remember, SetGoals, Wanted};
use crate::profile::{Binding, Confirm, Profile};
use crate::score::{Rule, Scoring};
use crate::tables::{AiGoalTable, AiMemoryTable, Goal, MAX_GOALS, Memory};
use crate::trace::{CandidateTrace, DecisionTracer, KnowledgeRead, TurnKind, TurnTrace};

/// Where the work towards a goal stands. The game says what each means for each
/// of its goals; there is no planning beyond it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Getting ready.
    Prepare,
    /// Putting together what is needed.
    Gather,
    /// Doing it.
    Execute,
    /// Wrapping up.
    Finish,
}

impl Stage {
    pub(crate) fn from_cell(value: u32) -> Stage {
        match value {
            0 => Stage::Prepare,
            1 => Stage::Gather,
            2 => Stage::Execute,
            _ => Stage::Finish,
        }
    }
}

/// What the game says of a goal at the start of an operation turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// It goes on, at this stage.
    At(Stage),
    /// It is over: the goal is closed.
    Done,
}

/// A goal the actor could have.
#[derive(Clone, Debug)]
pub struct GoalOffer {
    /// The goal kind (an index of the vocabulary).
    pub kind: u32,
    /// The row it would be aimed at: of the table of the kind's target scope. A
    /// row that is no longer live makes the offer [`Verdict::Ineligible`].
    pub target: Option<TaggedRow>,
    /// The candidate's features by name.
    pub features: Vec<(&'static str, Fx)>,
}

impl GoalOffer {
    /// An offer of `kind` with no target and no features.
    pub fn new(kind: u32) -> GoalOffer {
        GoalOffer {
            kind,
            target: None,
            features: Vec::new(),
        }
    }

    /// Aimed at `target`.
    #[must_use]
    pub fn at(mut self, target: TaggedRow) -> GoalOffer {
        self.target = Some(target);
        self
    }

    /// With the feature `name`; one not set reads as zero.
    #[must_use]
    pub fn feature(mut self, name: &'static str, value: Fx) -> GoalOffer {
        self.features.push((name, value));
        self
    }
}

/// An action the actor could take.
#[derive(Clone, Debug)]
pub struct ActionOffer {
    /// The action (an index of the vocabulary).
    pub action: u32,
    /// The row it would act on: of the table of the action's target scope. A
    /// row that is no longer live makes the offer [`Verdict::Ineligible`].
    pub target: Option<TaggedRow>,
    /// Of the offers with one key, at most one is ordered in a turn: the unit
    /// that would move, the setting that would change.
    pub exclusive: Option<u64>,
    /// The candidate's features by name.
    pub features: Vec<(&'static str, Fx)>,
}

impl ActionOffer {
    /// An offer of `action` with no target and no features.
    pub fn new(action: u32) -> ActionOffer {
        ActionOffer {
            action,
            target: None,
            exclusive: None,
            features: Vec::new(),
        }
    }

    /// Acting on `target`.
    #[must_use]
    pub fn at(mut self, target: TaggedRow) -> ActionOffer {
        self.target = Some(target);
        self
    }

    /// One of the offers of `key`, of which at most one is ordered.
    #[must_use]
    pub fn exclusive(mut self, key: u64) -> ActionOffer {
        self.exclusive = Some(key);
        self
    }

    /// With the feature `name`; one not set reads as zero.
    #[must_use]
    pub fn feature(mut self, name: &'static str, value: Fx) -> ActionOffer {
        self.features.push((name, value));
        self
    }
}

/// The action a turn chose, for the game to turn into a command.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    /// The action.
    pub action: u32,
    /// The row it acts on.
    pub target: Option<TaggedRow>,
    /// The key it was offered under.
    pub exclusive: Option<u64>,
    /// Its weighted score.
    pub score: Fx,
}

/// What became of a candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Ordered, or a goal the actor holds.
    Chosen,
    /// The profile's condition does not hold, or the target row is gone.
    Ineligible,
    /// The score is zero or less.
    NotPositive,
    /// The same order was refused; it waits until this tick.
    BackingOff {
        /// The first tick it may be given again.
        until: u64,
    },
    /// Better ones took its place, or it was offered twice.
    Outranked,
    /// The game gave no order for it.
    Declined,
    /// No order was left in the budget.
    OverBudget,
}

/// One candidate of a turn, in rank order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ranked {
    /// The goal kind or the action.
    pub key: u32,
    /// The target row.
    pub target: Option<TaggedRow>,
    /// The key it was offered under.
    pub exclusive: Option<u64>,
    /// The weighted score; `None` when the candidate is
    /// [`Verdict::Ineligible`].
    pub score: Option<Fx>,
    /// What became of it.
    pub verdict: Verdict,
}

/// What one turn of one actor looked at and did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnReport {
    /// The candidates, best first.
    pub ranked: Vec<Ranked>,
    /// What was used of the budget.
    pub used: Usage,
    /// Whether something was left out for a limit.
    pub truncated: bool,
}

/// One actor's turn: who it is, what it knows and what its profile says.
pub struct Turn<'a> {
    ctx: &'a DecideCtx<'a>,
    view: &'a ActorView<'a>,
    truth: &'a dyn DataSource,
    profile: &'a Profile,
    actor: TaggedRow,
    limits: Limits,
}

impl<'a> Turn<'a> {
    /// The turn of the observer of `view`. `truth` is the game's source of the
    /// rule language over the tick's snapshot; expressions read it only where
    /// the actor knows the cell as it is, and the reports elsewhere.
    ///
    /// # Errors
    ///
    /// The observer's row is not live, or its table was not declared.
    pub fn new(
        ctx: &'a DecideCtx<'a>,
        view: &'a ActorView<'a>,
        truth: &'a dyn DataSource,
        profile: &'a Profile,
    ) -> Result<Turn<'a>, SystemError> {
        let observer = view.observer();
        let raw = ctx.row_raw(observer.table, observer.row)?.ok_or_else(|| {
            SystemError::Failed(format!(
                "row {} of `{}` is not live",
                observer.row, observer.table
            ))
        })?;
        Ok(Turn {
            ctx,
            view,
            truth,
            profile,
            actor: TaggedRow::named(observer.table, raw),
            limits: Limits::DEFAULT,
        })
    }

    /// With the game's ceilings instead of [`Limits::DEFAULT`]; the profile can
    /// only narrow them.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Turn<'a> {
        self.limits = limits;
        self
    }

    /// What the actor knows.
    pub fn view(&self) -> &'a ActorView<'a> {
        self.view
    }

    /// The actor's row.
    pub fn actor(&self) -> TaggedRow {
        self.actor
    }

    /// The actor's profile.
    pub fn profile(&self) -> &'a Profile {
        self.profile
    }

    /// The tick.
    pub fn now(&self) -> u64 {
        self.ctx.tick()
    }

    /// The actor's random stream of this tick and system, for `purpose`.
    pub fn rng(&self, purpose: u32) -> RngStream {
        self.ctx.rng(self.actor.raw, purpose)
    }

    /// The goals the actor holds that still stand: not expired, and aimed at a
    /// row that is live. Ascending by place. A [`Strategist`] offers again the
    /// ones it means to keep.
    ///
    /// # Errors
    ///
    /// `ai_goal` or the table of a target was not declared for reading.
    pub fn goals(&self) -> Result<Vec<Goal>, SystemError> {
        let mut goals = self.ctx.table::<AiGoalTable>()?.of(self.actor);
        let now = self.now();
        goals.retain(|goal| goal.expires_at > now);
        let mut standing = Vec::with_capacity(goals.len());
        for goal in goals {
            if self.stands(self.goal_binding(goal.kind), goal.target)? {
                standing.push(goal);
            }
        }
        Ok(standing)
    }

    /// What the actor remembers about `key` and `subject`: a note of its game
    /// ([`Vocabulary::note`](crate::Vocabulary::note)), or the unconfirmed
    /// orders of an action.
    ///
    /// # Errors
    ///
    /// `ai_memory` was not declared for reading.
    pub fn recall(
        &self,
        key: u32,
        subject: Option<TaggedRow>,
    ) -> Result<Option<Memory>, SystemError> {
        let memory = self.ctx.table::<AiMemoryTable>()?;
        Ok(memory.recall(self.actor, key, subject, self.now()))
    }

    fn goal_binding(&self, kind: u32) -> Option<Binding> {
        let targets = &self.profile.layout.goal_targets;
        targets.get(kind as usize).copied().flatten()
    }

    /// Whether `target` is still the row of its slot; `true` with no target.
    fn stands(
        &self,
        binding: Option<Binding>,
        target: Option<TaggedRow>,
    ) -> Result<bool, SystemError> {
        let (Some(binding), Some(target)) = (binding, target) else {
            return Ok(true);
        };
        let slot = RawRef::from_raw(target.raw).index();
        Ok(self.ctx.row_raw(binding.name, slot)? == Some(target.raw))
    }

    fn budget(&self) -> Budget {
        Budget::new(self.limits.narrowed(self.profile.limits()))
    }

    fn known(&self) -> Result<KnownData<'a, 'a>, SystemError> {
        Ok(KnownData::new(self.view, self.truth)?)
    }

    /// The weighted score of `rule` for a candidate; `None` when its condition
    /// does not hold or its target is gone.
    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &self,
        known: KnownData<'a, 'a>,
        rule: &Rule,
        binding: Option<Binding>,
        target: Option<TaggedRow>,
        features: &[(&'static str, Fx)],
        scratch: &mut Scratch<'a>,
        detail: Option<&mut Detail>,
    ) -> Result<Option<Fx>, SystemError> {
        if !scratch.stands(self.ctx, binding, target)? {
            return Ok(None);
        }
        let layout = &self.profile.layout;
        let slot = |raw: u64| u32::try_from(raw & u64::from(u32::MAX)).ok();
        let scopes = &mut scratch.scopes;
        scopes.clear();
        scopes.resize(layout.scopes, None);
        scopes[layout.actor_scope] = slot(self.actor.raw);
        if let Some(binding) = binding {
            scopes[binding.scope] = target.and_then(|target| slot(target.raw));
        }
        if let Some(scope) = layout.feature_scope {
            scopes[scope] = Some(0);
        }
        let reads = detail.as_ref().map(|_| RefCell::default());
        let source = Scoring {
            known,
            feature_table: layout.feature_table.map(|table| table.name),
            features,
            reads: reads.as_ref(),
        };
        let score = rule.evaluate(&source, scopes);
        if let Some(detail) = detail {
            // What the evaluation read, not what explaining it reads again.
            let read = reads.as_ref().map(RefCell::take).unwrap_or_default();
            let source = Scoring {
                reads: None,
                ..source
            };
            let ctx = Ctx::new(&source, scopes);
            detail.weight = Some(rule.weight);
            detail.condition = rule.when.as_ref().map(|when| when.explain(&ctx));
            detail.tree = score.map(|_| rule.score.explain(&ctx));
            for (column, row) in read {
                let read = self.read_of(&source, column, row);
                if !detail.reads.contains(&read) {
                    detail.reads.push(read);
                }
            }
        }
        Ok(score)
    }

    /// What a rule read at a cell, and how old that knowledge is.
    fn read_of(&self, source: &Scoring<'_>, column: ColumnRef, row: u32) -> KnowledgeRead {
        let ColumnRef {
            table,
            column: name,
        } = column;
        let (from, age) = if self.view.reads_live(table, name, row) {
            (Source::Live, 0)
        } else if let Some((_, as_of)) = self.view.known_cell(table, name, row) {
            (Source::Report, self.now().saturating_sub(as_of))
        } else {
            (Source::Unknown, 0)
        };
        KnowledgeRead {
            table,
            column: name,
            row,
            value: source.read(column, row),
            source: from,
            age,
        }
    }

    /// The tracer watching this actor at this tick, when there is one.
    fn tracer(&self) -> Option<Arc<DecisionTracer>> {
        let observer = self.view.observer();
        self.ctx
            .probe::<DecisionTracer>()
            .filter(|tracer| tracer.watches(observer.table, observer.row, self.now()))
    }

    /// Tells the causality log, and the tracer when the turn is watched, what
    /// the turn looked at.
    fn report(
        &self,
        kind: TurnKind,
        ranked: &[Ranked],
        names: impl Fn(u32) -> &'static str,
        budget: &Budget,
        watched: Option<Watched>,
        out: &mut EffectSink,
    ) {
        let used = budget.used();
        if let Some(note) = out.decision_note() {
            let count = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
            note.considered = note.considered.saturating_add(count(ranked.len()));
            note.scored = note.scored.saturating_add(count(
                ranked.iter().filter(|one| one.score.is_some()).count(),
            ));
            note.nodes = note.nodes.saturating_add(used.nodes);
            note.routes = note.routes.saturating_add(used.routes);
            note.truncated |= budget.is_truncated();
            note.chosen.extend(
                ranked
                    .iter()
                    .filter(|one| one.verdict == Verdict::Chosen)
                    .filter_map(|one| {
                        Some(ChosenOption {
                            name: names(one.key),
                            target: one.target,
                            score: one.score?,
                        })
                    }),
            );
        }
        let Some(watched) = watched else {
            return;
        };
        let candidates = ranked
            .iter()
            .zip(watched.details)
            .map(|(one, detail)| CandidateTrace {
                name: names(one.key),
                target: one.target,
                exclusive: one.exclusive,
                score: one.score,
                verdict: one.verdict,
                features: detail.features,
                weight: detail.weight,
                condition: detail.condition,
                tree: detail.tree,
                reads: detail.reads,
                orders: detail.orders,
            })
            .collect();
        watched.tracer.record(TurnTrace {
            tick: self.now(),
            system: self.ctx.system(),
            kind,
            actor: self.actor,
            candidates,
            used,
            truncated: budget.is_truncated(),
        });
    }
}

/// What the candidates of one turn share while they are scored.
#[derive(Default)]
struct Scratch<'a> {
    /// Room for the rows bound to the scopes of a rule.
    scopes: Vec<Option<u32>>,
    /// The table of the last target looked at, found once.
    targets: Option<(&'static str, LiveRows<'a>)>,
}

impl<'a> Scratch<'a> {
    /// [`Turn::stands`] with the table of the last target at hand: the targets
    /// of a turn are mostly rows of one table.
    fn stands(
        &mut self,
        ctx: &'a DecideCtx<'a>,
        binding: Option<Binding>,
        target: Option<TaggedRow>,
    ) -> Result<bool, SystemError> {
        let (Some(binding), Some(target)) = (binding, target) else {
            return Ok(true);
        };
        let rows = match self.targets {
            Some((name, rows)) if name == binding.name => rows,
            _ => {
                let rows = ctx.live_rows(binding.name)?;
                self.targets = Some((binding.name, rows));
                rows
            }
        };
        let slot = RawRef::from_raw(target.raw).index();
        Ok(rows.raw(slot) == Some(target.raw))
    }
}

/// What a watched turn keeps of one candidate beside its [`Ranked`] entry. It is
/// boxed, so that a candidate stays small to move while it is ranked.
#[derive(Default)]
struct Detail {
    features: Vec<(&'static str, Fx)>,
    weight: Option<u32>,
    condition: Option<ExplainNode>,
    tree: Option<ExplainNode>,
    reads: Vec<KnowledgeRead>,
    orders: Vec<AiOrder>,
}

impl Detail {
    /// One for a candidate offered with `features`, when the turn is watched.
    fn watching(watched: bool, features: &[(&'static str, Fx)]) -> Option<Box<Detail>> {
        watched.then(|| {
            Box::new(Detail {
                features: features.to_vec(),
                ..Detail::default()
            })
        })
    }
}

/// The tracer of a watched turn, and the details in rank order.
struct Watched {
    tracer: Arc<DecisionTracer>,
    details: Vec<Detail>,
}

/// Checks that an offer fits the vocabulary: a wiring bug otherwise.
fn check_offer(
    profile: &Profile,
    name: &str,
    binding: Option<Binding>,
    target: Option<TaggedRow>,
    features: &[(&'static str, Fx)],
) -> Result<(), SystemError> {
    let fail = |message: String| Err(SystemError::Failed(format!("ai offer `{name}`: {message}")));
    match (binding, target) {
        (None, None) => {}
        (Some(binding), Some(target)) if binding.table == target.table => {}
        _ => return fail("its target is not of the table of its scope".to_owned()),
    }
    let table = profile.layout.feature_table;
    match features
        .iter()
        .find(|(feature, _)| table.is_none_or(|table| table.column(feature).is_none()))
    {
        Some((feature, _)) => fail(format!("`{feature}` is not a feature")),
        None => Ok(()),
    }
}

/// The goals a game offers in a strategy turn.
pub struct GoalOffers<'a> {
    profile: &'a Profile,
    budget: &'a mut Budget,
    offers: Vec<GoalOffer>,
}

impl GoalOffers<'_> {
    /// Whether the profile pursues `kind`: what it does not is not worth
    /// looking for.
    pub fn wants(&self, kind: u32) -> bool {
        self.profile.has_goal(kind)
    }

    /// The turn's budget, to ask before walking.
    pub fn budget(&mut self) -> &mut Budget {
        self.budget
    }

    /// Offers a goal. `false` when no candidate is left in the budget, so the
    /// game can stop looking. A kind the profile does not pursue is left out at
    /// no cost.
    ///
    /// # Errors
    ///
    /// The kind is not in the vocabulary, or the target or a feature does not
    /// fit it.
    pub fn offer(&mut self, offer: GoalOffer) -> Result<bool, SystemError> {
        let layout = &self.profile.layout;
        let kind = offer.kind as usize;
        let (Some(goal), Some(binding)) = (
            layout.vocabulary.goals.get(kind),
            layout.goal_targets.get(kind),
        ) else {
            return Err(SystemError::Failed(format!("no goal kind {kind}")));
        };
        check_offer(
            self.profile,
            goal.name,
            *binding,
            offer.target,
            &offer.features,
        )?;
        if !self.wants(offer.kind) {
            return Ok(true);
        }
        if !self.budget.candidate() {
            return Ok(false);
        }
        self.offers.push(offer);
        Ok(true)
    }
}

/// The actions a game offers in an operation turn.
pub struct ActionOffers<'a> {
    profile: &'a Profile,
    budget: &'a mut Budget,
    offers: Vec<ActionOffer>,
}

impl ActionOffers<'_> {
    /// Whether the profile takes `action`.
    pub fn wants(&self, action: u32) -> bool {
        self.profile.has_action(action)
    }

    /// The turn's budget, to ask before walking.
    pub fn budget(&mut self) -> &mut Budget {
        self.budget
    }

    /// Offers an action. `false` when no candidate is left in the budget. An
    /// action the profile does not take is left out at no cost.
    ///
    /// # Errors
    ///
    /// The action is not in the vocabulary, or the target or a feature does not
    /// fit it.
    pub fn offer(&mut self, offer: ActionOffer) -> Result<bool, SystemError> {
        let layout = &self.profile.layout;
        let index = offer.action as usize;
        let (Some(action), Some(binding)) = (
            layout.vocabulary.actions.get(index),
            layout.action_targets.get(index),
        ) else {
            return Err(SystemError::Failed(format!("no action {index}")));
        };
        check_offer(
            self.profile,
            action.name,
            *binding,
            offer.target,
            &offer.features,
        )?;
        if !self.wants(offer.action) {
            return Ok(true);
        }
        if !self.budget.candidate() {
            return Ok(false);
        }
        self.offers.push(offer);
        Ok(true)
    }
}

/// What a game does in a strategy turn.
///
/// It is bound by the contract of a decide system, and it looks for candidates
/// through [`Turn::view`], in a fixed order.
pub trait Strategist {
    /// Offers the goals the actor could have, the ones it holds
    /// ([`Turn::goals`]) among them: a goal that is not offered is given up.
    ///
    /// # Errors
    ///
    /// Drops the actor's turn.
    fn goals(&mut self, turn: &Turn<'_>, offers: &mut GoalOffers<'_>) -> Result<(), SystemError>;
}

/// What a game does in an operation turn.
pub trait Operator {
    /// Where a goal stands now; called for each goal before the actions.
    ///
    /// # Errors
    ///
    /// Drops the actor's turn.
    fn progress(
        &mut self,
        turn: &Turn<'_>,
        goal: &Goal,
        budget: &mut Budget,
    ) -> Result<Progress, SystemError> {
        let _ = (turn, budget);
        Ok(Progress::At(goal.stage))
    }

    /// Offers the actions the actor could take, with its open goals, the most
    /// important first.
    ///
    /// # Errors
    ///
    /// Drops the actor's turn.
    fn actions(
        &mut self,
        turn: &Turn<'_>,
        goals: &[Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError>;

    /// Asks for the command of `choice` ([`EffectSink::command`]), one per
    /// call. `false`, with nothing asked for, when it cannot be ordered after
    /// all (no route, say): the next best of its key may then be.
    ///
    /// # Errors
    ///
    /// Drops the actor's turn.
    fn order(
        &mut self,
        turn: &Turn<'_>,
        choice: &Choice,
        budget: &mut Budget,
        out: &mut EffectSink,
    ) -> Result<bool, SystemError>;
}

/// Where a candidate stands among those of the same score: by name, then target
/// row by slot, generation and table.
type RankTie = (&'static str, Option<(u64, u64, u32)>);

fn rank_tie(name: &'static str, target: Option<TaggedRow>) -> RankTie {
    let target = target.map(|row| (row.raw & u64::from(u32::MAX), row.raw >> 32, row.table.0));
    (name, target)
}

/// Where a candidate stands: score highest first, then [`rank_tie`].
type RankKey = (Reverse<Option<Fx>>, RankTie);

fn rank_key(score: Option<Fx>, name: &'static str, target: Option<TaggedRow>) -> RankKey {
    (Reverse(score), rank_tie(name, target))
}

fn finish(ranked: Vec<Ranked>, budget: &Budget, work: &mut WorkBudget) -> TurnReport {
    if budget.is_truncated() {
        work.truncate();
    }
    TurnReport {
        ranked,
        used: budget.used(),
        truncated: budget.is_truncated(),
    }
}

/// Runs the strategy turn of one actor: from a row system whose access has
/// [`access`](crate::access).
///
/// A goal the actor holds and the game still offers keeps its stage and dates;
/// one not offered, no longer worth anything, aimed at a row that is gone or
/// expired is given up (an expired
/// one that is still wanted is adopted anew). When the budget cut the offers
/// short, a held goal that was not offered stays with the priority it had.
///
/// # Errors
///
/// The game's, an offer that does not fit the vocabulary, or a table or report
/// that was not declared.
pub fn strategy<S: Strategist + ?Sized>(
    turn: &Turn<'_>,
    game: &mut S,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<TurnReport, SystemError> {
    let now = turn.now();
    let current = turn.ctx.table::<AiGoalTable>()?.of(turn.actor);
    let known = turn.known()?;
    let profile = turn.profile;
    let mut budget = turn.budget();
    let mut offers = GoalOffers {
        profile,
        budget: &mut budget,
        offers: Vec::new(),
    };
    game.goals(turn, &mut offers)?;
    let offers = offers.offers;
    let layout = &profile.layout;
    let mut watched = turn.tracer().map(|tracer| Watched {
        tracer,
        details: Vec::new(),
    });
    type Candidate = (u32, Option<TaggedRow>, Option<Fx>, Option<Box<Detail>>);
    let mut candidates: Vec<Candidate> = Vec::with_capacity(offers.len());
    let mut scratch = Scratch::default();
    for offer in &offers {
        let kind = offer.kind as usize;
        let mut detail = Detail::watching(watched.is_some(), &offer.features);
        let priority = match &profile.goals[kind] {
            Some(goal) => turn.evaluate(
                known,
                &goal.rule,
                layout.goal_targets[kind],
                offer.target,
                &offer.features,
                &mut scratch,
                detail.as_deref_mut(),
            )?,
            None => None,
        };
        candidates.push((offer.kind, offer.target, priority, detail));
    }
    if budget.is_truncated() {
        for goal in turn.goals()? {
            let offered = offers
                .iter()
                .any(|offer| offer.kind == goal.kind && offer.target == goal.target);
            if !offered && profile.has_goal(goal.kind) {
                let detail = Detail::watching(watched.is_some(), &[]);
                candidates.push((goal.kind, goal.target, Some(goal.priority), detail));
            }
        }
    }
    // A stable sort: equal keys stay in the order they were offered in.
    candidates.sort_by_key(|(kind, target, priority, _)| {
        rank_key(
            *priority,
            layout.vocabulary.goals[*kind as usize].name,
            *target,
        )
    });

    let mut wanted: Vec<Wanted> = Vec::new();
    let mut ranked = Vec::with_capacity(candidates.len());
    for (kind, target, score, detail) in candidates {
        if let (Some(watched), Some(detail)) = (&mut watched, detail) {
            watched.details.push(*detail);
        }
        let verdict = match score {
            None => Verdict::Ineligible,
            Some(score) if score <= Fx::ZERO => Verdict::NotPositive,
            Some(priority) => {
                let taken = wanted.len() >= MAX_GOALS as usize
                    || wanted
                        .iter()
                        .any(|held| held.kind == kind && held.target == target);
                match &profile.goals[kind as usize] {
                    Some(goal) if !taken => {
                        wanted.push(Wanted {
                            kind,
                            target,
                            priority,
                            lifetime: goal.lifetime,
                        });
                        Verdict::Chosen
                    }
                    _ => Verdict::Outranked,
                }
            }
        };
        ranked.push(Ranked {
            key: kind,
            target,
            exclusive: None,
            score,
            verdict,
        });
    }

    let unchanged = current.len() == wanted.len()
        && current.iter().all(|goal| {
            goal.expires_at > now
                && wanted.iter().any(|wanted| {
                    wanted.kind == goal.kind
                        && wanted.target == goal.target
                        && wanted.priority == goal.priority
                })
        });
    if !unchanged {
        out.emit(
            turn.actor.raw,
            SetGoals {
                actor: turn.actor,
                wanted,
            },
        );
    }
    let names = |kind: u32| layout.vocabulary.goals[kind as usize].name;
    turn.report(TurnKind::Strategy, &ranked, names, &budget, watched, out);
    Ok(finish(ranked, &budget, work))
}

/// Runs the operation turn of one actor: from a row system whose access has
/// [`access`](crate::access). A goal whose target row is gone is closed.
///
/// # Errors
///
/// As [`strategy`].
pub fn operation<O: Operator + ?Sized>(
    turn: &Turn<'_>,
    game: &mut O,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<TurnReport, SystemError> {
    let now = turn.now();
    let actor = turn.actor;
    let profile = turn.profile;
    let layout = &profile.layout;
    let mut budget = turn.budget();
    let memory = turn.ctx.table::<AiMemoryTable>()?.of(actor);
    if memory.iter().any(|entry| entry.expires_at <= now) {
        out.emit(actor.raw, Prune { actor });
    }

    let mut goals = turn.goals()?;
    for gone in turn.ctx.table::<AiGoalTable>()?.of(actor) {
        if !turn.stands(turn.goal_binding(gone.kind), gone.target)? {
            out.emit(
                actor.raw,
                Advance {
                    actor,
                    kind: gone.kind,
                    target: gone.target,
                    stage: None,
                },
            );
        }
    }
    goals.retain(|goal| profile.has_goal(goal.kind));
    goals.sort_by_key(|goal| {
        rank_key(
            Some(goal.priority),
            layout.vocabulary.goals[goal.kind as usize].name,
            goal.target,
        )
    });
    let mut open = Vec::with_capacity(goals.len());
    for mut goal in goals {
        let advance = |stage| Advance {
            actor,
            kind: goal.kind,
            target: goal.target,
            stage,
        };
        match game.progress(turn, &goal, &mut budget)? {
            Progress::Done => out.emit(actor.raw, advance(None)),
            Progress::At(stage) => {
                if stage != goal.stage {
                    out.emit(actor.raw, advance(Some(stage)));
                    goal.stage = stage;
                }
                open.push(goal);
            }
        }
    }

    let known = turn.known()?;
    let mut offers = ActionOffers {
        profile,
        budget: &mut budget,
        offers: Vec::new(),
    };
    game.actions(turn, &open, &mut offers)?;
    let offers = offers.offers;
    let mut watched = turn.tracer().map(|tracer| Watched {
        tracer,
        details: Vec::new(),
    });
    let mut candidates: Vec<(ActionOffer, Option<Fx>, Option<Box<Detail>>)> =
        Vec::with_capacity(offers.len());
    let mut scratch = Scratch::default();
    for offer in offers {
        let action = offer.action as usize;
        let mut detail = Detail::watching(watched.is_some(), &offer.features);
        let score = match &profile.actions[action] {
            Some(rule) => turn.evaluate(
                known,
                rule,
                layout.action_targets[action],
                offer.target,
                &offer.features,
                &mut scratch,
                detail.as_deref_mut(),
            )?,
            None => None,
        };
        candidates.push((offer, score, detail));
    }
    // Equal up to the exclusive key; the sort is stable for what is equal in that too.
    let tie = |offer: &ActionOffer| {
        let name = layout.vocabulary.actions[offer.action as usize].name;
        (rank_tie(name, offer.target), offer.exclusive)
    };
    // The score settles most pairs, so the rest of the key is put together only for equal ones.
    candidates.sort_by(|(a, a_score, _), (b, b_score, _)| {
        b_score.cmp(a_score).then_with(|| tie(a).cmp(&tie(b)))
    });

    let mut ordered: Vec<Choice> = Vec::new();
    let mut ranked = Vec::with_capacity(candidates.len());
    for (offer, score, mut detail) in candidates {
        let asked_before = detail.as_ref().map(|_| out.asked().count());
        let ActionOffer {
            action,
            target,
            exclusive,
            ..
        } = offer;
        let tracked = layout.vocabulary.actions[action as usize].confirm == Confirm::ByCommand;
        // Orders in a row of this action on this target that nothing confirmed.
        let refused = tracked
            .then(|| {
                memory.iter().find(|entry| {
                    entry.key == action && entry.subject == target && entry.expires_at > now
                })
            })
            .flatten()
            .map(|entry| {
                let count = u32::try_from(entry.value.to_int()).unwrap_or(0);
                (count, entry.updated_at)
            });
        let waits_until = refused
            .map(|(count, since)| since.saturating_add(profile.backoff.delay(count)))
            .filter(|until| now < *until);
        let verdict = match score {
            None => Verdict::Ineligible,
            Some(score) if score <= Fx::ZERO => Verdict::NotPositive,
            Some(score) => {
                let taken = ordered.iter().any(|choice| {
                    let same = choice.action == action && choice.target == target;
                    match exclusive {
                        Some(_) => choice.exclusive == exclusive,
                        None => same && choice.exclusive.is_none(),
                    }
                });
                let choice = Choice {
                    action,
                    target,
                    exclusive,
                    score,
                };
                if let Some(until) = waits_until {
                    Verdict::BackingOff { until }
                } else if taken {
                    Verdict::Outranked
                } else if !budget.has_order() {
                    Verdict::OverBudget
                } else if game.order(turn, &choice, &mut budget, out)? {
                    budget.count_order();
                    let noted = ordered
                        .iter()
                        .any(|other| other.action == action && other.target == target);
                    if tracked && !noted {
                        let count = refused.map_or(0, |(count, _)| count).saturating_add(1);
                        let backoff = profile.backoff;
                        out.emit(
                            actor.raw,
                            Remember {
                                actor,
                                key: action,
                                subject: target,
                                value: Fx::from_int(i64::from(count)),
                                // The count outlives the wait, so the next
                                // refusal is counted on top of this one.
                                lifetime: backoff
                                    .delay(count)
                                    .saturating_add(u64::from(backoff.max_days)),
                            },
                        );
                    }
                    ordered.push(choice);
                    Verdict::Chosen
                } else {
                    Verdict::Declined
                }
            }
        };
        if let (Some(watched), Some(mut detail)) = (&mut watched, detail.take()) {
            if let Some(before) = asked_before {
                detail.orders = out
                    .asked()
                    .skip(before)
                    .map(|(issuer, kind, payload)| AiOrder {
                        issuer,
                        kind,
                        payload: payload.to_vec(),
                    })
                    .collect();
            }
            watched.details.push(*detail);
        }
        ranked.push(Ranked {
            key: action,
            target,
            exclusive,
            score,
            verdict,
        });
    }
    let names = |action: u32| layout.vocabulary.actions[action as usize].name;
    turn.report(TurnKind::Operation, &ranked, names, &budget, watched, out);
    Ok(finish(ranked, &budget, work))
}
