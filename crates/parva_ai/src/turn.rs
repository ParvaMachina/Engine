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

use std::cmp::Reverse;

use parva_det::{Fx, RngStream};
use parva_rules::{DataSource, KnownData};
use parva_sim::{
    ActorView, DecideCtx, EffectSink, RawRef, RowId, SystemError, TaggedRow, WorkBudget,
};

use crate::budget::{Budget, Limits, Usage};
use crate::effects::{Advance, Prune, Remember, SetGoals, Wanted};
use crate::profile::{Binding, Confirm, Profile};
use crate::score::{Rule, Scoring};
use crate::tables::{AiGoalTable, AiMemoryTable, Goal, MAX_GOALS, Memory};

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
    fn evaluate(
        &self,
        known: KnownData<'a, 'a>,
        rule: &Rule,
        binding: Option<Binding>,
        target: Option<TaggedRow>,
        features: &[(&'static str, Fx)],
    ) -> Result<Option<Fx>, SystemError> {
        if !self.stands(binding, target)? {
            return Ok(None);
        }
        let layout = &self.profile.layout;
        let slot = |raw: u64| u32::try_from(raw & u64::from(u32::MAX)).ok();
        let mut scopes = vec![None; layout.scopes];
        scopes[layout.actor_scope] = slot(self.actor.raw);
        if let Some(binding) = binding {
            scopes[binding.scope] = target.and_then(|target| slot(target.raw));
        }
        if let Some(scope) = layout.feature_scope {
            scopes[scope] = Some(0);
        }
        let source = Scoring {
            known,
            feature_table: layout.feature_table.map(|table| table.name),
            features,
        };
        Ok(rule.evaluate(&source, &scopes))
    }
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

/// Where a candidate stands: score highest first, then name, then target row by
/// slot, generation and table.
type RankKey = (Reverse<Option<Fx>>, &'static str, Option<(u64, u64, u32)>);

fn rank_key(score: Option<Fx>, name: &'static str, target: Option<TaggedRow>) -> RankKey {
    let target = target.map(|row| (row.raw & u64::from(u32::MAX), row.raw >> 32, row.table.0));
    (Reverse(score), name, target)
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
    let mut candidates: Vec<(u32, Option<TaggedRow>, Option<Fx>)> =
        Vec::with_capacity(offers.len());
    for offer in &offers {
        let kind = offer.kind as usize;
        let priority = match &profile.goals[kind] {
            Some(goal) => turn.evaluate(
                known,
                &goal.rule,
                layout.goal_targets[kind],
                offer.target,
                &offer.features,
            )?,
            None => None,
        };
        candidates.push((offer.kind, offer.target, priority));
    }
    if budget.is_truncated() {
        for goal in turn.goals()? {
            let offered = offers
                .iter()
                .any(|offer| offer.kind == goal.kind && offer.target == goal.target);
            if !offered && profile.has_goal(goal.kind) {
                candidates.push((goal.kind, goal.target, Some(goal.priority)));
            }
        }
    }
    // A stable sort: equal keys stay in the order they were offered in.
    candidates.sort_by_key(|(kind, target, priority)| {
        rank_key(
            *priority,
            layout.vocabulary.goals[*kind as usize].name,
            *target,
        )
    });

    let mut wanted: Vec<Wanted> = Vec::new();
    let mut ranked = Vec::with_capacity(candidates.len());
    for (kind, target, score) in candidates {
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
    let mut candidates: Vec<(ActionOffer, Option<Fx>)> = Vec::with_capacity(offers.len());
    for offer in offers {
        let action = offer.action as usize;
        let score = match &profile.actions[action] {
            Some(rule) => turn.evaluate(
                known,
                rule,
                layout.action_targets[action],
                offer.target,
                &offer.features,
            )?,
            None => None,
        };
        candidates.push((offer, score));
    }
    // Equal up to the exclusive key; the sort is stable for what is equal in that too.
    candidates.sort_by_key(|(offer, score)| {
        let name = layout.vocabulary.actions[offer.action as usize].name;
        (rank_key(*score, name, offer.target), offer.exclusive)
    });

    let mut ordered: Vec<Choice> = Vec::new();
    let mut ranked = Vec::with_capacity(candidates.len());
    for (offer, score) in candidates {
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
        ranked.push(Ranked {
            key: action,
            target,
            exclusive,
            score,
            verdict,
        });
    }
    Ok(finish(ranked, &budget, work))
}
