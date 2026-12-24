//! Content events: definitions, and the runtime that fires them (ADR-009, ADR-016).
//!
//! An event is content: a trigger, a chance, effects, and optionally options a
//! player (or the AI) chooses from. `parva_sim` owns the machinery under it (the
//! event queue, the `event_history` and `pending_choice` tables, the
//! `ChooseOption` command, notifications); this module is what turns a
//! definition into behaviour, because only `parva_rules` can read the rule
//! language.
//!
//! # Definitions
//!
//! [`EventSpec`] is the surface form: `id`, `scope` (the table the event fires
//! for), `trigger`, how often it happens ([`OccurrenceSpec`]: a `chance` per
//! pulse or a mean time to happen in days), `delay_days`, `immediate` effects,
//! `options`, `triggered_only` (never drawn, only started by a chain), `once`
//! and `cooldown_days`. [`RecurringSpec`] is a **recurring action**: every N
//! days, for every row of its scope whose trigger holds, run effects.
//! [`compile_events`] checks all of them together against a [`Schema`]: ids are
//! unique, chains (`trigger_event` effects) and `had_event` calls name events
//! that exist, a chain fires for the table its target is scoped to, and a chain
//! that loops without any delay is refused.
//!
//! The **index** of a definition in the list given to [`compile_events`] is its
//! identity at run time: the queue, the history and the pending choices store
//! it. It must be the index of the event id in the content's id table (kind
//! [`EventConfig::content_kind`]), so that a save follows the content when it is
//! reordered (see [`fire_layout`] and `PayloadLayout`).
//!
//! # Runtime
//!
//! [`EventRuntime`] is a [resource](parva_sim::Resource) holding the compiled
//! [`EventSet`], the game's [`EventBinding`] (how to read and write *its*
//! tables, who owns a row, who is an AI) and an [`EventConfig`]. It
//! [installs](EventRuntime::install) these on a [`SimBuilder`]:
//!
//! - **pulse** (decide, every [`EventConfig::pulse_days`] days, staggered by
//!   row): for each event that is not `triggered_only` and each row of its
//!   scope, if the trigger holds, `once` and `cooldown_days` allow it, and the
//!   draw succeeds (one draw per row and event), the event is queued for
//!   `delay_days` later;
//! - **fire** (`EventKind::FIRE`): re-checks what may have changed while the event
//!   was queued (a chained event is also dropped, with an `event.chain_dropped`
//!   notification, when the tick already had [`EventConfig::chain_fire_budget`]
//!   firings), applies the `immediate` effects, starts the events they chain,
//!   records the firing in `event_history`, raises a notification, and, when
//!   the event has options, opens a `pending_choice` for the row's owner;
//! - **choose** (`EventKind::CHOICE_CHOSEN`, published by the `ChooseOption`
//!   command): applies the option's effects and notes the option in the history;
//! - **timeout** (`EventKind::CHOICE_TIMEOUT`): at the deadline an unanswered
//!   choice takes its default option, unless it was answered in the meantime;
//! - **ai choice** (decide, daily): an AI owner's pending choice is answered
//!   with a `ChooseOption` the system asks for, weighted by the options'
//!   `ai_weight`, so it takes the same road as a player's;
//! - **recurring** (decide, daily): runs the recurring actions that are due.
//!
//! The runtime evaluates rules only through [`DataSource`], and writes only
//! through the game's [`ApplyWritesFn`]: writing cells by reflection is a
//! separate decision (design section b), so the game keeps it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use parva_det::{CanonWriter, Fx};
use parva_sim::{
    Access, ApplyCtx, ByteReader, ChooseOption, DecideCtx, DecodeError, DenialValue, Effect,
    EffectSink, EventHandle, EventHandler, EventHistoryTable, EventKind, FieldKind, Issuer,
    KeyHalf, Notification, OpenChoice, PayloadLayout, PendingChoiceTable, Resource, RowId,
    RowTable, Schedule, SimBuilder, SimError, SystemError, SystemSpec, choose_in_history,
    close_choice, decode_chosen, event_history_id, open_choice, pending_choice_id, record_event,
};

use crate::chance::{Chance, Probability, roll};
use crate::effect::{EffectProgram, EffectSpec, EventPath, PlannedEvent, compile_effects};
use crate::eval::{Ctx, DataSource};
use crate::explain::ExplainNode;
use crate::ir::Program;
use crate::limits::MAX_WEIGHTED_OPTIONS;
use crate::schema::{Schema, Ty};
use crate::trace::{
    Cause, Condition, Draw, Dropped, Evaluation, EventTracer, Firing, Standing, Starter,
    StarterKind, StarterRun,
};
use crate::trigger::{Trigger, TriggerSpec, compile_trigger};
use crate::{Error, LocatedError, PlannedWrite, compile_as};

/// Most options an event may have.
pub const MAX_EVENT_OPTIONS: usize = MAX_WEIGHTED_OPTIONS;

/// How often an event happens, as written in content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OccurrenceSpec {
    /// At every pulse, when the trigger holds.
    Always,
    /// A number expression read as the probability per pulse (`0.1`).
    Chance(String),
    /// A number expression for the mean time to happen, in days: the
    /// probability per pulse is `pulse_days / mean`, clamped. A mean of zero or
    /// less happens at every pulse.
    MeanDays(String),
}

/// Surface form of an event definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventSpec {
    /// Unique id.
    pub id: String,
    /// Name of the schema scope the event fires for (`country`, `province`).
    pub scope: String,
    /// When the event may be drawn; `None` always allows it.
    pub trigger: Option<TriggerSpec>,
    /// How often it is drawn.
    pub occurrence: OccurrenceSpec,
    /// Days between the draw (or the chain) and the firing.
    pub delay_days: u32,
    /// Effects applied when it fires.
    pub immediate: Vec<EffectSpec>,
    /// The options of an event with a choice; empty for an event without one.
    pub options: Vec<EventOptionSpec>,
    /// Never drawn: only a `trigger_event` effect starts it.
    pub triggered_only: bool,
    /// Fires at most once per row.
    pub once: bool,
    /// Days after a firing during which it cannot fire again for the same row.
    pub cooldown_days: u32,
    /// Days an owner has to choose; `None` uses [`EventConfig::default_choice_timeout_days`].
    pub choice_timeout_days: Option<u32>,
    /// Id of the option taken at the deadline; `None` is the first one available.
    pub default_option: Option<String>,
}

impl EventSpec {
    /// An event `id` for `scope` that is drawn at every pulse, has no trigger,
    /// no delay and no options. Fill in the rest with struct update syntax.
    pub fn new(id: impl Into<String>, scope: impl Into<String>) -> EventSpec {
        EventSpec {
            id: id.into(),
            scope: scope.into(),
            trigger: None,
            occurrence: OccurrenceSpec::Always,
            delay_days: 0,
            immediate: Vec::new(),
            options: Vec::new(),
            triggered_only: false,
            once: false,
            cooldown_days: 0,
            choice_timeout_days: None,
            default_option: None,
        }
    }
}

/// Surface form of one option of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventOptionSpec {
    /// Id, unique inside the event.
    pub id: String,
    /// When the option can be chosen; `None` always.
    pub trigger: Option<TriggerSpec>,
    /// Effects applied when it is chosen.
    pub effects: Vec<EffectSpec>,
    /// Number expression for the weight an AI owner picks it with.
    pub ai_weight: String,
}

impl EventOptionSpec {
    /// An option with the given effects, always available, weight `1`.
    pub fn new(id: impl Into<String>, effects: Vec<EffectSpec>) -> EventOptionSpec {
        EventOptionSpec {
            id: id.into(),
            trigger: None,
            effects,
            ai_weight: "1".to_owned(),
        }
    }
}

/// Surface form of a recurring action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecurringSpec {
    /// Unique id (among recurring actions).
    pub id: String,
    /// Name of the schema scope it runs for.
    pub scope: String,
    /// Runs on every tick `t` with `t % every_days == offset_days`.
    pub every_days: u32,
    /// Phase of the period, below `every_days`.
    pub offset_days: u32,
    /// Runs for a row only when it holds; `None` always.
    pub trigger: Option<TriggerSpec>,
    /// What it does.
    pub effects: Vec<EffectSpec>,
}

/// What is wrong with a definition.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EventErrorKind {
    /// Two definitions of one list share an id.
    #[error("the id is used twice")]
    DuplicateId,
    /// The id is empty or too long.
    #[error("an id is between 1 and 64 bytes")]
    BadId,
    /// The scope is not declared by the schema.
    #[error("`{0}` is not a scope of the schema")]
    UnknownScope(String),
    /// A trigger does not compile.
    #[error(transparent)]
    Trigger(#[from] LocatedError),
    /// An expression does not compile.
    #[error(transparent)]
    Expression(#[from] Error),
    /// An effect list does not compile.
    #[error(transparent)]
    Effects(#[from] crate::EffectError),
    /// The chance and the way the event is started do not fit.
    #[error("{0}")]
    Occurrence(&'static str),
    /// More options than a choice can hold.
    #[error("an event has at most {MAX_EVENT_OPTIONS} options")]
    TooManyOptions,
    /// Two options share an id.
    #[error("option id `{0}` is used twice")]
    DuplicateOption(String),
    /// The default option is not one of the options.
    #[error("the default option `{0}` is not an option of the event")]
    UnknownDefaultOption(String),
    /// The period of a recurring action is zero, or its offset is not below it.
    #[error("a recurring action needs `every_days` of at least 1 and an offset below it")]
    BadPeriod,
    /// A chain or `had_event` names an event that does not exist.
    #[error("the event `{0}` does not exist")]
    UnknownEvent(String),
    /// A chain fires an event for a row of another table than the event is scoped to.
    #[error("event `{event}` is scoped to `{expected}`, but the chain gives a row of `{found}`")]
    WrongScopeTable {
        /// The event started.
        event: String,
        /// The table it is scoped to.
        expected: &'static str,
        /// The table the chain gives a row of.
        found: &'static str,
    },
    /// Events start each other without any delay, forever.
    #[error("events start each other without a delay: {0}")]
    ZeroDelayLoop(String),
}

/// A definition that does not compile: which one, where in it, and why.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{subject}{}{location}: {kind}", if .location.is_empty() { "" } else { " at " })]
pub struct EventCompileError {
    /// The id of the event or recurring action.
    pub subject: String,
    /// The part of it (`trigger`, `options[1].effects[0].value`); empty for the whole.
    pub location: String,
    /// What is wrong.
    pub kind: Box<EventErrorKind>,
}

impl EventCompileError {
    fn new(subject: &str, location: impl Into<String>, kind: impl Into<EventErrorKind>) -> Self {
        EventCompileError {
            subject: subject.to_owned(),
            location: location.into(),
            kind: Box::new(kind.into()),
        }
    }
}

/// How often a compiled event is drawn.
#[derive(Clone, Debug)]
enum Occurrence {
    Always,
    Chance(Chance),
    MeanDays(Program),
}

/// A compiled option.
#[derive(Clone, Debug)]
pub struct EventOption {
    id: String,
    trigger: Option<Trigger>,
    effects: EffectProgram,
    ai_weight: Program,
}

impl EventOption {
    /// The option's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The compiled effects.
    pub fn effects(&self) -> &EffectProgram {
        &self.effects
    }
}

/// A compiled event definition.
#[derive(Clone, Debug)]
pub struct EventDef {
    id: String,
    index: u32,
    scope: usize,
    table: &'static str,
    trigger: Option<Trigger>,
    occurrence: Occurrence,
    delay_days: u32,
    immediate: EffectProgram,
    options: Vec<EventOption>,
    triggered_only: bool,
    once: bool,
    cooldown_days: u32,
    choice_timeout_days: Option<u32>,
    default_option: Option<usize>,
    scope_count: usize,
}

impl EventDef {
    /// The id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Position in the list given to [`compile_events`]: the identity the queue,
    /// the history and the pending choices store.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The table of the row the event fires for.
    pub fn table(&self) -> &'static str {
        self.table
    }

    /// Index of the schema scope the event fires for.
    pub fn scope(&self) -> usize {
        self.scope
    }

    /// Whether only a chain starts it.
    pub fn is_triggered_only(&self) -> bool {
        self.triggered_only
    }

    /// Days between the draw and the firing.
    pub fn delay_days(&self) -> u32 {
        self.delay_days
    }

    /// The `immediate` effects.
    pub fn immediate(&self) -> &EffectProgram {
        &self.immediate
    }

    /// The options.
    pub fn options(&self) -> &[EventOption] {
        &self.options
    }

    /// The scope bindings that put row `slot` in the event's scope.
    pub fn bind(&self, slot: u32) -> Vec<Option<u32>> {
        let mut scopes = vec![None; self.scope_count.max(self.scope + 1)];
        scopes[self.scope] = Some(slot);
        scopes
    }

    /// Whether the trigger holds (an event without one always does).
    pub fn trigger_holds(&self, ctx: &Ctx<'_>) -> bool {
        self.trigger
            .as_ref()
            .is_none_or(|trigger| trigger.eval(ctx))
    }

    /// The trigger's explanation tree ([`Trigger::explain`]); `None` for an
    /// event without a trigger.
    pub fn explain_trigger(&self, ctx: &Ctx<'_>) -> Option<ExplainNode> {
        self.trigger.as_ref().map(|trigger| trigger.explain(ctx))
    }

    /// Whether it fires at most once per row.
    pub fn is_once(&self) -> bool {
        self.once
    }

    /// Days after a firing during which it cannot fire again for the same row.
    pub fn cooldown_days(&self) -> u32 {
        self.cooldown_days
    }

    /// Whether `once` and `cooldown_days` allow the event for row `slot`, by the
    /// history the data source reports.
    pub fn history_allows(&self, ctx: &Ctx<'_>, slot: u32) -> bool {
        if !self.once && self.cooldown_days == 0 {
            return true;
        }
        match ctx.source().event_age(&self.id, self.table, slot) {
            None => true,
            Some(age) => !self.once && age >= u64::from(self.cooldown_days),
        }
    }

    /// Whether the event may be drawn for the row bound in `ctx`: trigger, `once`
    /// and cooldown.
    pub fn can_fire(&self, ctx: &Ctx<'_>, slot: u32) -> bool {
        self.history_allows(ctx, slot) && self.trigger_holds(ctx)
    }

    /// The probability of the event happening at one pulse `pulse_days` days
    /// after the previous.
    pub fn pulse_probability(&self, ctx: &Ctx<'_>, pulse_days: u32) -> Probability {
        match &self.occurrence {
            Occurrence::Always => Probability::ONE,
            Occurrence::Chance(chance) => chance.probability(ctx),
            Occurrence::MeanDays(mean) => {
                Probability::from_mean_time(mean.eval_fx(ctx), Fx::from_int(i64::from(pulse_days)))
            }
        }
    }

    /// The options that can be chosen now: bit `i` is option `i`.
    pub fn available_options(&self, ctx: &Ctx<'_>) -> u64 {
        let mut mask = 0u64;
        for (index, option) in self.options.iter().enumerate() {
            if option
                .trigger
                .as_ref()
                .is_none_or(|trigger| trigger.eval(ctx))
            {
                mask |= 1 << index;
            }
        }
        mask
    }

    /// The option taken at the deadline: the declared default if it is
    /// available, else the first available one.
    pub fn default_option(&self, available: u64) -> Option<usize> {
        let first = (0..self.options.len()).find(|index| available >> index & 1 == 1);
        match self.default_option {
            Some(index) if available >> index & 1 == 1 => Some(index),
            _ => first,
        }
    }

    /// The raw weights an AI owner picks with: zero for an option that is not in
    /// `available`, and for a negative weight.
    pub fn ai_weights(&self, ctx: &Ctx<'_>, available: u64) -> Vec<u64> {
        self.options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                if available >> index & 1 == 0 {
                    return 0;
                }
                u64::try_from(option.ai_weight.eval_fx(ctx).raw()).unwrap_or(0)
            })
            .collect()
    }
}

/// A compiled recurring action.
#[derive(Clone, Debug)]
pub struct RecurringDef {
    id: String,
    scope: usize,
    table: &'static str,
    every_days: u32,
    offset_days: u32,
    trigger: Option<Trigger>,
    effects: EffectProgram,
    scope_count: usize,
}

impl RecurringDef {
    /// The id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The table of the rows it runs for.
    pub fn table(&self) -> &'static str {
        self.table
    }

    /// Whether it runs on `tick`.
    pub fn due(&self, tick: u64) -> bool {
        tick % u64::from(self.every_days) == u64::from(self.offset_days)
    }

    /// The scope bindings that put row `slot` in the action's scope.
    pub fn bind(&self, slot: u32) -> Vec<Option<u32>> {
        let mut scopes = vec![None; self.scope_count.max(self.scope + 1)];
        scopes[self.scope] = Some(slot);
        scopes
    }

    /// Whether the trigger holds.
    pub fn trigger_holds(&self, ctx: &Ctx<'_>) -> bool {
        self.trigger
            .as_ref()
            .is_none_or(|trigger| trigger.eval(ctx))
    }

    /// The trigger's explanation tree; `None` for an action without a trigger.
    pub fn explain_trigger(&self, ctx: &Ctx<'_>) -> Option<ExplainNode> {
        self.trigger.as_ref().map(|trigger| trigger.explain(ctx))
    }

    /// The effects.
    pub fn effects(&self) -> &EffectProgram {
        &self.effects
    }
}

/// The compiled events and recurring actions of a content set.
#[derive(Clone, Debug, Default)]
pub struct EventSet {
    events: Vec<EventDef>,
    recurring: Vec<RecurringDef>,
    by_id: BTreeMap<String, u32>,
    reads: BTreeSet<&'static str>,
    writes: BTreeSet<&'static str>,
}

impl EventSet {
    /// The events, in the order they were given.
    pub fn events(&self) -> &[EventDef] {
        &self.events
    }

    /// The event with index `index`.
    pub fn get(&self, index: u32) -> Option<&EventDef> {
        self.events.get(usize::try_from(index).ok()?)
    }

    /// The index of the event `id`.
    pub fn index_of(&self, id: &str) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    /// The recurring actions.
    pub fn recurring(&self) -> &[RecurringDef] {
        &self.recurring
    }

    /// The table every event is scoped to, by event index: what a save needs to
    /// follow the rows in an event's payload.
    pub fn scope_tables(&self) -> Vec<&'static str> {
        self.events.iter().map(|event| event.table).collect()
    }

    /// Every table the triggers, weights and effects read, and the tables the
    /// events are scoped to.
    pub fn read_tables(&self) -> &BTreeSet<&'static str> {
        &self.reads
    }

    /// Every table the effects can write.
    pub fn write_tables(&self) -> &BTreeSet<&'static str> {
        &self.writes
    }
}

/// Days since the event `id` last fired for the row with packed raw id `row`
/// (generation included) of `table`, from the history: the answer for
/// [`DataSource::event_age`]. `None` when it never did, when the id is unknown,
/// or when the event is scoped to another table.
///
/// [`DataSource::event_age`] only gets a slot, and a dynamic table recycles
/// slots: a source should turn the slot into the row's **current** raw id (the
/// table's `slot_state` has the generation) and ask this, so a new row that took
/// a dead row's slot does not inherit its history. [`event_age_days_in_slot`] is
/// the shortcut for tables that never remove rows.
pub fn event_age_days(
    set: &EventSet,
    history: &EventHistoryTable,
    now: u64,
    id: &str,
    table: &str,
    row: u64,
) -> Option<u64> {
    let index = set.index_of(id)?;
    if set.get(index)?.table != table {
        return None;
    }
    let tick = history.latest_tick(index, row)?;
    Some(now.saturating_sub(tick))
}

/// Like [`event_age_days`] for a row known by its slot only: whatever generation
/// the history row was written for matches. Right for a table that never
/// removes rows; for a dynamic one it lets a recycled slot inherit the history
/// of the row that died there.
pub fn event_age_days_in_slot(
    set: &EventSet,
    history: &EventHistoryTable,
    now: u64,
    id: &str,
    table: &str,
    slot: u32,
) -> Option<u64> {
    let index = set.index_of(id)?;
    if set.get(index)?.table != table {
        return None;
    }
    let tick = history.latest_tick_slot(index, slot)?;
    Some(now.saturating_sub(tick))
}

fn compile_trigger_opt(
    subject: &str,
    location: &str,
    spec: Option<&TriggerSpec>,
    schema: &Schema,
) -> Result<Option<Trigger>, EventCompileError> {
    spec.map(|spec| compile_trigger(spec, schema))
        .transpose()
        .map_err(|error| EventCompileError::new(subject, location, error))
}

fn scope_of(
    subject: &str,
    scope: &str,
    schema: &Schema,
) -> Result<(usize, &'static str), EventCompileError> {
    let unknown = || {
        EventCompileError::new(
            subject,
            "scope",
            EventErrorKind::UnknownScope(scope.to_owned()),
        )
    };
    let index = schema.scope_index(scope).ok_or_else(unknown)?;
    let table = schema
        .scope_table(index)
        .and_then(|table| schema.table(table))
        .ok_or_else(unknown)?;
    Ok((index, table.name))
}

fn check_id(subject: &str, id: &str) -> Result<(), EventCompileError> {
    if id.is_empty() || id.len() > crate::limits::MAX_STRING_LEN {
        return Err(EventCompileError::new(subject, "id", EventErrorKind::BadId));
    }
    Ok(())
}

fn effects_of(
    subject: &str,
    location: &str,
    specs: &[EffectSpec],
    schema: &Schema,
) -> Result<EffectProgram, EventCompileError> {
    compile_effects(specs, schema).map_err(|error| {
        EventCompileError::new(subject, format!("{location}{}", error.location), error)
    })
}

/// Compiles event definitions and recurring actions together against `schema`.
///
/// The position of an event in `events` becomes its index
/// ([`EventDef::index`]); see the [module docs](self).
///
/// # Errors
///
/// The first definition that does not compile, with where and why: see
/// [`EventErrorKind`].
pub fn compile_events(
    events: &[EventSpec],
    recurring: &[RecurringSpec],
    schema: &Schema,
) -> Result<EventSet, EventCompileError> {
    let mut by_id = BTreeMap::new();
    for (index, spec) in events.iter().enumerate() {
        check_id(&spec.id, &spec.id)?;
        let index = u32::try_from(index).map_err(|_| {
            EventCompileError::new(&spec.id, "", EventErrorKind::Occurrence("too many events"))
        })?;
        if by_id.insert(spec.id.clone(), index).is_some() {
            return Err(EventCompileError::new(
                &spec.id,
                "",
                EventErrorKind::DuplicateId,
            ));
        }
    }

    let mut set = EventSet {
        by_id,
        ..EventSet::default()
    };
    for (index, spec) in events.iter().enumerate() {
        let def = compile_event(spec, u32::try_from(index).unwrap_or(u32::MAX), schema)?;
        set.events.push(def);
    }
    let mut seen = BTreeSet::new();
    for spec in recurring {
        check_id(&spec.id, &spec.id)?;
        if !seen.insert(spec.id.as_str()) {
            return Err(EventCompileError::new(
                &spec.id,
                "",
                EventErrorKind::DuplicateId,
            ));
        }
        set.recurring.push(compile_recurring(spec, schema)?);
    }
    validate_references(&set)?;
    collect_tables(&mut set);
    Ok(set)
}

fn compile_event(
    spec: &EventSpec,
    index: u32,
    schema: &Schema,
) -> Result<EventDef, EventCompileError> {
    let id = spec.id.as_str();
    let (scope, table) = scope_of(id, &spec.scope, schema)?;
    let trigger = compile_trigger_opt(id, "trigger", spec.trigger.as_ref(), schema)?;
    let occurrence = match &spec.occurrence {
        OccurrenceSpec::Always => Occurrence::Always,
        OccurrenceSpec::Chance(source) => Occurrence::Chance(
            Chance::compile(source, schema)
                .map_err(|error| EventCompileError::new(id, "chance", error))?,
        ),
        OccurrenceSpec::MeanDays(source) => Occurrence::MeanDays(
            compile_as(source, schema, Ty::Fx)
                .map_err(|error| EventCompileError::new(id, "mtth", error))?,
        ),
    };
    if spec.triggered_only && !matches!(spec.occurrence, OccurrenceSpec::Always) {
        return Err(EventCompileError::new(
            id,
            "occurrence",
            EventErrorKind::Occurrence(
                "an event only a chain starts is never drawn, so it has no chance",
            ),
        ));
    }
    let immediate = effects_of(id, "immediate", &spec.immediate, schema)?;
    if spec.options.len() > MAX_EVENT_OPTIONS {
        return Err(EventCompileError::new(
            id,
            "options",
            EventErrorKind::TooManyOptions,
        ));
    }
    let mut options = Vec::with_capacity(spec.options.len());
    let mut names = BTreeSet::new();
    for (position, option) in spec.options.iter().enumerate() {
        let here = format!("options[{position}]");
        check_id(id, &option.id).map_err(|mut error| {
            error.location = format!("{here}.id");
            error
        })?;
        if !names.insert(option.id.as_str()) {
            return Err(EventCompileError::new(
                id,
                format!("{here}.id"),
                EventErrorKind::DuplicateOption(option.id.clone()),
            ));
        }
        options.push(EventOption {
            id: option.id.clone(),
            trigger: compile_trigger_opt(
                id,
                &format!("{here}.trigger"),
                option.trigger.as_ref(),
                schema,
            )?,
            effects: effects_of(id, &format!("{here}.effects"), &option.effects, schema)?,
            ai_weight: compile_as(&option.ai_weight, schema, Ty::Fx)
                .map_err(|error| EventCompileError::new(id, format!("{here}.ai_weight"), error))?,
        });
    }
    let default_option = match &spec.default_option {
        None => None,
        Some(name) => Some(
            options
                .iter()
                .position(|option| &option.id == name)
                .ok_or_else(|| {
                    EventCompileError::new(
                        id,
                        "default_option",
                        EventErrorKind::UnknownDefaultOption(name.clone()),
                    )
                })?,
        ),
    };
    Ok(EventDef {
        id: spec.id.clone(),
        index,
        scope,
        table,
        trigger,
        occurrence,
        delay_days: spec.delay_days,
        immediate,
        options,
        triggered_only: spec.triggered_only,
        once: spec.once,
        cooldown_days: spec.cooldown_days,
        choice_timeout_days: spec.choice_timeout_days,
        default_option,
        scope_count: schema.scope_count(),
    })
}

fn compile_recurring(
    spec: &RecurringSpec,
    schema: &Schema,
) -> Result<RecurringDef, EventCompileError> {
    let id = spec.id.as_str();
    let (scope, table) = scope_of(id, &spec.scope, schema)?;
    if spec.every_days == 0 || spec.offset_days >= spec.every_days {
        return Err(EventCompileError::new(
            id,
            "every_days",
            EventErrorKind::BadPeriod,
        ));
    }
    Ok(RecurringDef {
        id: spec.id.clone(),
        scope,
        table,
        every_days: spec.every_days,
        offset_days: spec.offset_days,
        trigger: compile_trigger_opt(id, "trigger", spec.trigger.as_ref(), schema)?,
        effects: effects_of(id, "effects", &spec.effects, schema)?,
        scope_count: schema.scope_count(),
    })
}

/// Checks that chains and `had_event` calls lead to events that exist, that a
/// chain fires for the table its target is scoped to, and that no chain loops
/// without a delay.
fn validate_references(set: &EventSet) -> Result<(), EventCompileError> {
    let unknown = |subject: &str, location: &str, id: &str| {
        EventCompileError::new(
            subject,
            location,
            EventErrorKind::UnknownEvent(id.to_owned()),
        )
    };
    // `had_event` calls.
    for def in &set.events {
        let mut asked: Vec<(&str, Vec<&str>)> = Vec::new();
        if let Some(trigger) = &def.trigger {
            asked.push(("trigger", trigger.event_ids()));
        }
        match &def.occurrence {
            Occurrence::Chance(chance) => asked.push(("chance", chance.event_ids())),
            Occurrence::MeanDays(mean) => asked.push(("mtth", mean.event_ids())),
            Occurrence::Always => {}
        }
        for option in &def.options {
            if let Some(trigger) = &option.trigger {
                asked.push(("options.trigger", trigger.event_ids()));
            }
        }
        for (location, ids) in asked {
            if let Some(missing) = ids.into_iter().find(|id| !set.by_id.contains_key(*id)) {
                return Err(unknown(&def.id, location, missing));
            }
        }
    }
    for def in &set.recurring {
        if let Some(missing) = def
            .trigger
            .iter()
            .flat_map(Trigger::event_ids)
            .find(|id| !set.by_id.contains_key(*id))
        {
            return Err(unknown(&def.id, "trigger", missing));
        }
    }
    // Chains: every event the effects start exists and is scoped to the right table.
    let mut zero_delay: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    let lists = set
        .events
        .iter()
        .flat_map(|def| {
            std::iter::once((
                def.id.as_str(),
                Some(def.index),
                "immediate",
                &def.immediate,
            ))
            .chain(def.options.iter().map(move |option| {
                (
                    def.id.as_str(),
                    Some(def.index),
                    "options.effects",
                    &option.effects,
                )
            }))
        })
        .chain(
            set.recurring
                .iter()
                .map(|def| (def.id.as_str(), None, "effects", &def.effects)),
        );
    for (subject, from, location, program) in lists {
        for started in program.triggered_events() {
            let Some(target) = set.index_of(&started.id) else {
                return Err(unknown(subject, location, &started.id));
            };
            let expected = set.events[usize::try_from(target).unwrap_or(0)].table;
            if expected != started.table {
                return Err(EventCompileError::new(
                    subject,
                    location,
                    EventErrorKind::WrongScopeTable {
                        event: started.id.clone(),
                        expected,
                        found: started.table,
                    },
                ));
            }
            // The chain's delay and the target's own add up.
            let delay = started
                .delay_days
                .saturating_add(set.events[usize::try_from(target).unwrap_or(0)].delay_days);
            if let (Some(from), 0) = (from, delay) {
                zero_delay.entry(from).or_default().insert(target);
            }
        }
    }
    if let Some(path) = find_cycle(&zero_delay) {
        let names: Vec<&str> = path
            .iter()
            .filter_map(|index| set.get(*index).map(EventDef::id))
            .collect();
        // A loop through tens of thousands of events is named by its ends.
        let shown = if names.len() > 17 {
            format!(
                "{} -> ... ({} events) ... -> {}",
                names[..8].join(" -> "),
                names.len() - 1,
                names[names.len() - 8..].join(" -> ")
            )
        } else {
            names.join(" -> ")
        };
        return Err(EventCompileError::new(
            names.first().copied().unwrap_or(""),
            "",
            EventErrorKind::ZeroDelayLoop(shown),
        ));
    }
    Ok(())
}

/// A cycle of the graph as a path that ends where it starts, if there is one.
///
/// Depth-first, without recursion: a chain of events is as long as the content
/// makes it (tens of thousands of events is a file under the size ceiling), and a
/// recursive walk would use the stack of the thread once per event.
fn find_cycle(edges: &BTreeMap<u32, BTreeSet<u32>>) -> Option<Vec<u32>> {
    let mut done: BTreeSet<u32> = BTreeSet::new();
    let mut on_path: BTreeSet<u32> = BTreeSet::new();
    let mut path: Vec<u32> = Vec::new();
    // The neighbours of each node of `path`, and how many were tried.
    let mut frames: Vec<(Vec<u32>, usize)> = Vec::new();
    for &start in edges.keys() {
        if done.contains(&start) {
            continue;
        }
        let mut entering = Some(start);
        loop {
            if let Some(node) = entering.take() {
                if on_path.contains(&node) {
                    let from = path.iter().position(|seen| *seen == node)?;
                    let mut cycle = path[from..].to_vec();
                    cycle.push(node);
                    return Some(cycle);
                }
                if done.contains(&node) {
                    // Nothing to do: it was explored and has no cycle.
                } else {
                    path.push(node);
                    on_path.insert(node);
                    let next = edges
                        .get(&node)
                        .map(|set| set.iter().copied().collect())
                        .unwrap_or_default();
                    frames.push((next, 0));
                }
            }
            let Some((next, tried)) = frames.last_mut() else {
                break;
            };
            if let Some(&node) = next.get(*tried) {
                *tried += 1;
                entering = Some(node);
            } else {
                frames.pop();
                if let Some(node) = path.pop() {
                    on_path.remove(&node);
                    done.insert(node);
                }
            }
        }
    }
    None
}

fn collect_tables(set: &mut EventSet) {
    let mut reads: BTreeSet<&'static str> = BTreeSet::new();
    let mut writes: BTreeSet<&'static str> = BTreeSet::new();
    let add_trigger = |trigger: &Option<Trigger>, reads: &mut BTreeSet<&'static str>| {
        if let Some(trigger) = trigger {
            reads.extend(trigger.read_set().iter().map(|column| column.table));
            reads.extend(trigger.scanned_tables().iter().copied());
        }
    };
    let add_effects = |program: &EffectProgram,
                       reads: &mut BTreeSet<&'static str>,
                       writes: &mut BTreeSet<&'static str>| {
        reads.extend(program.read_set().iter().map(|column| column.table));
        writes.extend(program.write_set().iter().map(|column| column.table));
    };
    for def in &set.events {
        reads.insert(def.table);
        add_trigger(&def.trigger, &mut reads);
        add_effects(&def.immediate, &mut reads, &mut writes);
        match &def.occurrence {
            Occurrence::Chance(chance) => {
                reads.extend(
                    chance
                        .program()
                        .read_set()
                        .iter()
                        .map(|column| column.table),
                );
            }
            Occurrence::MeanDays(mean) => {
                reads.extend(mean.read_set().iter().map(|column| column.table));
            }
            Occurrence::Always => {}
        }
        for option in &def.options {
            add_trigger(&option.trigger, &mut reads);
            add_effects(&option.effects, &mut reads, &mut writes);
            reads.extend(
                option
                    .ai_weight
                    .read_set()
                    .iter()
                    .map(|column| column.table),
            );
        }
    }
    for def in &set.recurring {
        reads.insert(def.table);
        add_trigger(&def.trigger, &mut reads);
        add_effects(&def.effects, &mut reads, &mut writes);
    }
    set.reads = reads;
    set.writes = writes;
}

// --- runtime ------------------------------------------------------------------------

/// Reads the world for rules, from a decide system. Built by the game.
pub type DecideSourceFn = for<'a, 'b> fn(&'a DecideCtx<'b>) -> Box<dyn DataSource + 'a>;
/// Reads the world for rules, from a handler or an effect. Built by the game.
pub type ApplySourceFn = for<'a, 'b> fn(&'a ApplyCtx<'b>) -> Box<dyn DataSource + 'a>;
/// Applies the writes rules planned to the game's tables.
pub type ApplyWritesFn = fn(&mut ApplyCtx<'_>, &[PlannedWrite]) -> Result<(), SystemError>;
/// The issuer that controls the row `slot` of a table, `None` when nobody does.
pub type OwnerFn = for<'a, 'b> fn(&'a ApplyCtx<'b>, &'static str, u32) -> Option<Issuer>;
/// Whether an issuer is an AI (its choices are made by the engine).
pub type IsAiFn = fn(Issuer) -> bool;

/// How the runtime reaches the game: what only the game knows.
#[derive(Clone, Copy)]
pub struct EventBinding {
    /// A [`DataSource`] over the world, for decide systems. It must answer
    /// [`DataSource::event_age`] from the history ([`event_age_days`]),
    /// [`DataSource::moment`] from the clock and [`DataSource::rows`] from the
    /// scope tables.
    pub decide_source: DecideSourceFn,
    /// The same, for handlers and effects.
    pub apply_source: ApplySourceFn,
    /// Writes planned cells to the game's tables.
    pub apply_writes: ApplyWritesFn,
    /// Who controls a row.
    pub owner_of: OwnerFn,
    /// Whether an issuer is an AI.
    pub is_ai: IsAiFn,
}

/// Settings of the event runtime.
#[derive(Clone, Debug)]
pub struct EventConfig {
    /// Days between the draws of a row (the pulse). A `mtth` is turned into a
    /// probability per pulse with it.
    pub pulse_days: u32,
    /// Name of the content kind the event ids are of (the kind a save declares
    /// its content references with).
    pub content_kind: &'static str,
    /// Days an owner has to choose when the event does not say.
    pub default_choice_timeout_days: u32,
    /// Most rows of one table a pulse looks at.
    pub max_scope_rows: usize,
    /// Tables the binding reads besides the ones rules read (an owner table, say).
    pub extra_read_tables: Vec<&'static str>,
    /// The budget of firings per tick that chained events respect: once a tick
    /// has this many firings, the chained events still due that tick are dropped,
    /// in queue order, and each raises an `event.chain_dropped` notification.
    ///
    /// The firings of the tick are counted in the `event_history` ring, so the
    /// budget is at most the ring's capacity, and **all** firings count, those a
    /// pulse drew as well: a tick in which pulses alone fill the budget drops
    /// every chained event due that tick. Only chained events are dropped; the
    /// pulse's draws never are. `0` drops every chained event; without a history
    /// ring (capacity `0`) there is nothing to count and the budget does not
    /// apply.
    ///
    /// It stops content whose chains fork (an event that starts itself twice,
    /// each a day later) from growing the queue without bound: each tick starts
    /// at most the budget's worth of firings, so what waits in the queue is at
    /// most the budget times the events one firing starts times the longest delay
    /// in days (up to a thousand years of content, so a ceiling to be sized
    /// against memory, not a small number). The count is read from state, so a
    /// tick that stays within the budget behaves, and hashes, exactly as without
    /// one; only a tick that exceeds it differs, deterministically.
    pub chain_fire_budget: u32,
}

impl Default for EventConfig {
    fn default() -> Self {
        EventConfig {
            pulse_days: 30,
            content_kind: "event",
            default_choice_timeout_days: 30,
            max_scope_rows: 65_536,
            extra_read_tables: Vec::new(),
            chain_fire_budget: 1024,
        }
    }
}

/// Why an [`EventRuntime`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    /// The pulse is zero days.
    #[error("`pulse_days` must be at least 1")]
    ZeroPulse,
}

struct Inner {
    set: EventSet,
    binding: EventBinding,
    config: EventConfig,
    fingerprint: [u8; 32],
}

/// The compiled events, the game's binding and the settings, as a
/// [resource](Resource) the systems and handlers read. Cheap to clone.
#[derive(Clone)]
pub struct EventRuntime(Arc<Inner>);

impl std::fmt::Debug for EventRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventRuntime")
            .field("events", &self.0.set.events.len())
            .field("recurring", &self.0.set.recurring.len())
            .finish_non_exhaustive()
    }
}

impl Resource for EventRuntime {
    const NAME: &'static str = "parva.events";

    fn fingerprint(&self) -> [u8; 32] {
        self.0.fingerprint
    }
}

/// Random-stream purpose of the pulse draw; the event index is added.
const PURPOSE_PULSE: u32 = 0x4556_0000;
/// Random-stream purpose of an AI owner's choice.
const PURPOSE_AI_CHOICE: u32 = 0x4149_0000;

/// Who started a firing.
const ORIGIN_PULSE: u8 = 0;
const ORIGIN_CHAIN: u8 = 1;

impl EventRuntime {
    /// A runtime for `set`. `content_fingerprint` is the identity of the content
    /// the set was compiled from (the resource's fingerprint, which the game
    /// writes into its save and replay headers).
    ///
    /// # Errors
    ///
    /// [`RuntimeError::ZeroPulse`].
    pub fn new(
        set: EventSet,
        binding: EventBinding,
        config: EventConfig,
        content_fingerprint: [u8; 32],
    ) -> Result<EventRuntime, RuntimeError> {
        if config.pulse_days == 0 {
            return Err(RuntimeError::ZeroPulse);
        }
        Ok(EventRuntime(Arc::new(Inner {
            set,
            binding,
            config,
            fingerprint: content_fingerprint,
        })))
    }

    /// The compiled events.
    pub fn set(&self) -> &EventSet {
        &self.0.set
    }

    /// The settings.
    pub fn config(&self) -> &EventConfig {
        &self.0.config
    }

    /// The game's binding.
    pub fn binding(&self) -> &EventBinding {
        &self.0.binding
    }

    /// Tables the runtime's systems and handlers read.
    fn reads(&self) -> BTreeSet<&'static str> {
        let mut reads = self.0.set.reads.clone();
        reads.extend(self.0.config.extra_read_tables.iter().copied());
        reads.insert(parva_table_name::<EventHistoryTable>());
        reads.insert(parva_table_name::<PendingChoiceTable>());
        reads
    }

    /// The access of a handler or effect that applies rules: reads what rules
    /// read, writes what effects write and the two engine tables.
    fn writer_access(&self, extra_writes: &[&'static str]) -> Access {
        let mut writes = self.0.set.writes.clone();
        writes.extend(extra_writes.iter().copied());
        let mut access = Access::new().resource::<EventRuntime>();
        for table in self.reads().difference(&writes) {
            access = access.read_named(table);
        }
        for table in &writes {
            access = access.write_named(table);
        }
        access
    }

    /// The access of a decide system that reads for rules.
    fn reader_access(&self) -> Access {
        let mut access = Access::new().resource::<EventRuntime>();
        for table in self.reads() {
            access = access.read_named(table);
        }
        access
    }

    /// Registers everything the events need on `builder`: the resource, the
    /// `ChooseOption` command, the three engine event kinds (with the payload
    /// layouts a save needs to follow content and rows) and the systems.
    ///
    /// The game registers the `event_history` and `pending_choice` tables with
    /// its world itself.
    ///
    /// # Errors
    ///
    /// [`SimError`] when something of the same name is already registered.
    pub fn install(&self, builder: &mut SimBuilder) -> Result<(), SimError> {
        let history = parva_table_name::<EventHistoryTable>();
        let pending = parva_table_name::<PendingChoiceTable>();
        let scope_tables = self.0.set.scope_tables();
        let kind = self.0.config.content_kind;
        let engine = [history, pending];
        builder.resource(Arc::new(self.clone()))?;
        for column in parva_sim::row_columns(kind, scope_tables.clone()) {
            builder.declare_row_column(column)?;
        }
        builder.register_command::<ChooseOption>()?;
        builder.subscribe(
            EventHandler::new(
                EventKind::FIRE,
                "events.fire",
                self.writer_access(&engine)
                    .schedules(&[EventKind::FIRE, EventKind::CHOICE_TIMEOUT]),
                fire,
            )
            .with_payload(fire_layout(kind, scope_tables.clone())),
        )?;
        builder.subscribe(
            EventHandler::new(
                EventKind::CHOICE_CHOSEN,
                "events.choose",
                self.writer_access(&engine).schedules(&[EventKind::FIRE]),
                chosen,
            )
            .with_payload(parva_sim::chosen_layout(kind, scope_tables)),
        )?;
        builder.subscribe(
            EventHandler::new(
                EventKind::CHOICE_TIMEOUT,
                "events.timeout",
                self.writer_access(&engine).schedules(&[EventKind::FIRE]),
                timed_out,
            )
            .with_payload(parva_sim::timeout_layout()),
        )?;
        let pulse_days = u64::from(self.0.config.pulse_days);
        builder.add_system(SystemSpec::decide(
            "events.pulse",
            Schedule::every(pulse_days).staggered(),
            // Its effects queue the firings it drew.
            self.reader_access().schedules(&[EventKind::FIRE]),
            pulse,
        ))?;
        builder.add_system(SystemSpec::decide(
            "events.recurring",
            Schedule::daily(),
            // Its effects start the chains of the recurring actions.
            self.writer_access(&[]).schedules(&[EventKind::FIRE]),
            recurring,
        ))?;
        builder.add_system(SystemSpec::decide(
            "events.ai_choice",
            Schedule::daily(),
            self.reader_access(),
            ai_choice,
        ))?;
        Ok(())
    }
}

fn parva_table_name<T: parva_sim::Reflect>() -> &'static str {
    T::table_meta().name
}

/// The layout of the payload [`EventKind::FIRE`] events carry: the event (a
/// content reference of `content_kind`), the row it fires for (a row of the
/// table that event is scoped to, `scope_tables[event]`) and who started it.
/// The order key is the event's index.
pub fn fire_layout(content_kind: &'static str, scope_tables: Vec<&'static str>) -> PayloadLayout {
    PayloadLayout::plain(vec![
        FieldKind::Content(content_kind),
        FieldKind::RowRaw(RowTable::Indexed {
            content_field: 0,
            tables: scope_tables,
        }),
        FieldKind::U8,
    ])
    .with_order_key(KeyHalf::Plain, KeyHalf::Content(content_kind))
}

struct Fire {
    def: u32,
    scope: u64,
    origin: u8,
}

impl Fire {
    fn encode(&self) -> Vec<u8> {
        let mut out = CanonWriter::new_vec();
        out.write_u32(self.def)
            .write_u64(self.scope)
            .write_u8(self.origin);
        out.into_inner()
    }

    fn decode(payload: &[u8]) -> Result<Fire, SystemError> {
        let failed = |error: DecodeError| SystemError::Failed(format!("event payload: {error}"));
        let mut input = ByteReader::new(payload);
        let fire = Fire {
            def: input.read_u32().map_err(failed)?,
            scope: input.read_u64().map_err(failed)?,
            origin: input.read_u8().map_err(failed)?,
        };
        if !input.is_empty() {
            return Err(failed(DecodeError::TrailingBytes));
        }
        Ok(fire)
    }
}

fn slot_of(raw: u64) -> u32 {
    u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX)
}

fn runtime_of_apply(ctx: &ApplyCtx<'_>) -> Result<EventRuntime, SystemError> {
    Ok(ctx.resource::<EventRuntime>()?.clone())
}

/// Starts the event `def` for the row with raw id `scope`, `delay_days` from now.
fn queue_fire(
    ctx: &mut ApplyCtx<'_>,
    def: &EventDef,
    scope: u64,
    origin: u8,
) -> Result<EventHandle, SystemError> {
    let due = ctx.tick().saturating_add(u64::from(def.delay_days));
    ctx.schedule_event(
        due,
        u64::from(def.index),
        EventKind::FIRE,
        Fire {
            def: def.index,
            scope,
            origin,
        }
        .encode(),
    )
}

/// What a tracer is told about an effect list that runs: taken before its writes
/// apply, so that the conditions have the values the list saw.
struct ListTrace {
    tracer: Arc<EventTracer>,
    /// The run without what is per started event.
    run: StarterRun,
    paths: Vec<EventPath>,
}

impl ListTrace {
    /// The trace of `program`, run for `row` by `starter`; `None` without a
    /// tracer and for a list that starts nothing.
    fn of(
        ctx: &ApplyCtx<'_>,
        program: &EffectProgram,
        rules: &Ctx<'_>,
        starter: Starter,
        row: (&'static str, u64),
        chosen: Option<String>,
    ) -> Option<ListTrace> {
        if program.triggered_events().is_empty() {
            return None;
        }
        let tracer = ctx.probe::<EventTracer>()?;
        Some(ListTrace {
            tracer,
            run: StarterRun {
                starter,
                tick: ctx.tick(),
                row,
                chosen,
                conditions: Vec::new(),
                started: false,
            },
            paths: program.event_paths(rules),
        })
    }

    /// The list's run as it concerns the watched event: the way that started
    /// it, else the first way there. `ran` is false for a list that was not run
    /// (an option not taken).
    fn watch(&self, ran: bool) {
        let Some(watch) = self.tracer.watch() else {
            return;
        };
        let concerns = |path: &&EventPath| path.id == watch.event && path.row == Some(watch.slot);
        let Some(path) = self
            .paths
            .iter()
            .filter(concerns)
            .find(|path| path.taken)
            .or_else(|| self.paths.iter().find(concerns))
        else {
            return;
        };
        self.tracer.starter_ran(StarterRun {
            conditions: path.conditions.clone(),
            started: ran && path.taken,
            ..self.run.clone()
        });
    }

    /// The run that asked for the `index`-th planned event.
    fn cause(&self, index: usize) -> Option<StarterRun> {
        let path = self.paths.iter().filter(|path| path.taken).nth(index)?;
        Some(StarterRun {
            conditions: path.conditions.clone(),
            started: true,
            ..self.run.clone()
        })
    }
}

/// Starts the events the rules asked for.
fn start_chains(
    ctx: &mut ApplyCtx<'_>,
    runtime: &EventRuntime,
    events: &[PlannedEvent],
    trace: Option<&ListTrace>,
) -> Result<(), SystemError> {
    for (position, planned) in events.iter().enumerate() {
        let Some(def) = runtime
            .set()
            .index_of(&planned.id)
            .and_then(|index| runtime.set().get(index))
        else {
            continue;
        };
        let Some(raw) = ctx.row_raw(planned.table, planned.row)? else {
            continue;
        };
        // `delay_days` of the chain adds to the event's own.
        let due = ctx
            .tick()
            .saturating_add(u64::from(planned.delay_days))
            .saturating_add(u64::from(def.delay_days));
        let handle = ctx.schedule_event(
            due,
            u64::from(def.index),
            EventKind::FIRE,
            Fire {
                def: def.index,
                scope: raw,
                origin: ORIGIN_CHAIN,
            }
            .encode(),
        )?;
        if let Some(trace) = trace {
            trace.tracer.queued_chain(handle.seq, trace.cause(position));
        }
    }
    Ok(())
}

/// Tells a tracer, if there is one, that the queued event being handled came
/// due for `row`: the state it came due on, and why it did not happen.
fn trace_due(
    ctx: &ApplyCtx<'_>,
    runtime: &EventRuntime,
    def: &EventDef,
    fire: &Fire,
    dropped: Option<Dropped>,
) {
    let (Some(tracer), Some(event_seq)) = (ctx.probe::<EventTracer>(), ctx.event_seq()) else {
        return;
    };
    let slot = slot_of(fire.scope);
    let watched = tracer.watches(runtime.set(), def.index, slot);
    if !tracer.keeps(ctx.tick(), watched) {
        tracer.forget(event_seq);
        return;
    }
    // The slot of a row that is gone says nothing about that row.
    let evaluation = (dropped != Some(Dropped::RowGone)).then(|| {
        let source = (runtime.binding().apply_source)(ctx);
        let scopes = def.bind(slot);
        Evaluation::of(def, &Ctx::new(&*source, &scopes), slot, ctx.tick())
    });
    let chained = fire.origin == ORIGIN_CHAIN;
    tracer.came_due(
        Firing {
            tick: ctx.tick(),
            event_seq,
            event: def.id.clone(),
            row: (def.table, fire.scope),
            // The tracer knows who queued it.
            cause: Cause::Pulse(None),
            evaluation,
            dropped,
        },
        chained,
        watched,
    );
}

fn notification(key: &str, def: &EventDef, scope: u64) -> Notification {
    Notification::new(key)
        .param("event", DenialValue::Text(def.id.clone()))
        .subject_raw(def.table, scope)
}

/// Whether this tick has already had as many firings as the budget of chained
/// events allows ([`EventConfig::chain_fire_budget`]). Reads the history only.
fn chain_budget_spent(ctx: &ApplyCtx<'_>, runtime: &EventRuntime) -> Result<bool, SystemError> {
    let capacity = ctx.event_history_capacity();
    if capacity == 0 {
        return Ok(false);
    }
    let limit = usize::try_from(runtime.config().chain_fire_budget)
        .unwrap_or(usize::MAX)
        .min(capacity);
    if limit == 0 {
        return Ok(true);
    }
    let now = ctx.tick();
    let history = ctx.table::<EventHistoryTable>()?;
    let mut fired = 0usize;
    for id in history.ids() {
        if history.get_tick(id) == Some(now) {
            fired += 1;
            if fired >= limit {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The event fires.
fn fire(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let fire = Fire::decode(payload)?;
    let runtime = runtime_of_apply(ctx)?;
    let Some(def) = runtime.set().get(fire.def) else {
        return Ok(());
    };
    let slot = slot_of(fire.scope);
    // The row may have gone while the event was queued.
    if ctx.row_raw(def.table, slot)? != Some(fire.scope) {
        trace_due(ctx, &runtime, def, &fire, Some(Dropped::RowGone));
        return Ok(());
    }
    if fire.origin == ORIGIN_CHAIN && chain_budget_spent(ctx, &runtime)? {
        trace_due(ctx, &runtime, def, &fire, Some(Dropped::ChainBudget));
        ctx.notify(notification("event.chain_dropped", def, fire.scope).param(
            "budget",
            DenialValue::Int(i64::from(runtime.config().chain_fire_budget)),
        ));
        return Ok(());
    }
    let (plan, available, trace) = {
        let source = (runtime.binding().apply_source)(ctx);
        let scopes = def.bind(slot);
        let rules = Ctx::new(&*source, &scopes);
        // The world moved on while the event was queued: a drawn event only
        // happens if it still can. A chained one was asked for, so only the
        // history can stop it.
        let allowed = if fire.origin == ORIGIN_PULSE {
            def.can_fire(&rules, slot)
        } else {
            def.history_allows(&rules, slot)
        };
        if !allowed {
            trace_due(ctx, &runtime, def, &fire, Some(Dropped::NotAllowed));
            return Ok(());
        }
        // Before anything is written: the state the event came due on.
        trace_due(ctx, &runtime, def, &fire, None);
        let trace = ListTrace::of(
            ctx,
            &def.immediate,
            &rules,
            Starter {
                kind: StarterKind::Immediate,
                id: def.id.clone(),
                option: None,
            },
            (def.table, fire.scope),
            None,
        );
        (
            def.immediate.plan_full(&rules),
            def.available_options(&rules),
            trace,
        )
    };
    (runtime.binding().apply_writes)(ctx, &plan.writes)?;
    if let Some(trace) = &trace {
        trace.watch(true);
    }
    start_chains(ctx, &runtime, &plan.events, trace.as_ref())?;
    let history = record_event(ctx, def.index, fire.scope, None)?;

    if def.options.is_empty() || available == 0 {
        ctx.notify(notification("event.fired", def, fire.scope));
        return Ok(());
    }
    let default_option = def
        .default_option(available)
        .and_then(|index| u32::try_from(index).ok())
        .unwrap_or(0);
    match (runtime.binding().owner_of)(ctx, def.table, slot) {
        // Nobody to ask: the event takes its default option at once.
        None => {
            ctx.notify(notification("event.fired", def, fire.scope));
            resolve(
                ctx,
                &runtime,
                Resolved {
                    def: fire.def,
                    scope: fire.scope,
                    history: history.to_raw(),
                    option: default_option,
                },
            )
        }
        Some(owner) => {
            let days = def
                .choice_timeout_days
                .unwrap_or(runtime.config().default_choice_timeout_days);
            let choice = open_choice(
                ctx,
                OpenChoice {
                    owner,
                    def: def.index,
                    scope: fire.scope,
                    history,
                    options: available,
                    deadline: ctx.tick().saturating_add(u64::from(days)),
                    default_option,
                },
            )?;
            ctx.notify(
                notification("event.choice", def, fire.scope)
                    .param("choice", DenialValue::Id(choice.to_raw()))
                    .param(
                        "options",
                        DenialValue::Int(i64::try_from(available).unwrap_or(i64::MAX)),
                    ),
            );
            Ok(())
        }
    }
}

/// What a choice resolves: the event, the row it fired for, the history row of
/// the firing and the option taken.
type Resolved = parva_sim::Chosen;

/// Applies the effects of the option for the row, notes it in the history row
/// of the firing and tells the presentation.
fn resolve(
    ctx: &mut ApplyCtx<'_>,
    runtime: &EventRuntime,
    resolved: Resolved,
) -> Result<(), SystemError> {
    let Resolved {
        def,
        scope,
        history,
        option,
    } = resolved;
    let Some(def) = runtime.set().get(def) else {
        return Ok(());
    };
    let Some(chosen) = usize::try_from(option)
        .ok()
        .and_then(|index| def.options.get(index))
    else {
        return Ok(());
    };
    let slot = slot_of(scope);
    if ctx.row_raw(def.table, slot)? != Some(scope) {
        return Ok(());
    }
    let (plan, trace) = {
        let source = (runtime.binding().apply_source)(ctx);
        let scopes = def.bind(slot);
        let rules = Ctx::new(&*source, &scopes);
        let trace_of = |option: &EventOption| {
            ListTrace::of(
                ctx,
                &option.effects,
                &rules,
                Starter {
                    kind: StarterKind::Option,
                    id: def.id.clone(),
                    option: Some(option.id.clone()),
                },
                (def.table, scope),
                Some(chosen.id.clone()),
            )
        };
        // The options not taken could have started events too.
        for option in def.options.iter().filter(|option| option.id != chosen.id) {
            if let Some(trace) = trace_of(option) {
                trace.watch(false);
            }
        }
        (chosen.effects.plan_full(&rules), trace_of(chosen))
    };
    (runtime.binding().apply_writes)(ctx, &plan.writes)?;
    if let Some(trace) = &trace {
        trace.watch(true);
    }
    start_chains(ctx, runtime, &plan.events, trace.as_ref())?;
    choose_in_history(ctx, event_history_id(history), option)?;
    ctx.notify(
        notification("event.resolved", def, scope)
            .param("option", DenialValue::Text(chosen.id.clone())),
    );
    Ok(())
}

/// An option was chosen.
fn chosen(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let chosen = decode_chosen(payload)
        .map_err(|error| SystemError::Failed(format!("event payload: {error}")))?;
    let runtime = runtime_of_apply(ctx)?;
    resolve(ctx, &runtime, chosen)
}

/// A choice reached its deadline.
fn timed_out(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let raw: [u8; 8] = payload
        .try_into()
        .map_err(|_| SystemError::Failed("choice timeout payload is not 8 bytes".to_owned()))?;
    let Some(row) = close_choice(ctx, pending_choice_id(u64::from_le_bytes(raw)))? else {
        // Answered in the meantime.
        return Ok(());
    };
    let runtime = runtime_of_apply(ctx)?;
    resolve(
        ctx,
        &runtime,
        Resolved {
            def: row.def,
            scope: row.scope,
            history: row.history.to_raw(),
            option: row.default_option,
        },
    )
}

/// Queues the firing of an event a pulse drew.
struct QueuePulse {
    def: u32,
    slot: u32,
}

impl Effect for QueuePulse {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let runtime = runtime_of_apply(ctx)?;
        let Some(def) = runtime.set().get(self.def) else {
            return Ok(());
        };
        let Some(raw) = ctx.row_raw(def.table, self.slot)? else {
            return Ok(());
        };
        let handle = queue_fire(ctx, def, raw, ORIGIN_PULSE)?;
        if let Some(tracer) = ctx.probe::<EventTracer>() {
            tracer.queued_draw(def.index, self.slot, handle.seq);
        }
        Ok(())
    }
}

/// Draws the events whose trigger holds, per row, once per pulse.
fn pulse(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = ctx.resource::<EventRuntime>()?;
    let source = (runtime.binding().decide_source)(ctx);
    let config = runtime.config();
    let tracer = ctx.probe::<EventTracer>();
    if let Some(tracer) = tracer.as_ref().filter(|tracer| tracer.tick() == ctx.tick()) {
        trace_standing(tracer, runtime, &*source, ctx.tick());
    }
    for def in runtime.set().events() {
        if def.is_triggered_only() {
            continue;
        }
        for slot in source.rows(def.table, config.max_scope_rows) {
            if !ctx.owns(u64::from(slot)) {
                continue;
            }
            let scopes = def.bind(slot);
            let rules = Ctx::new(&*source, &scopes);
            let watched = tracer
                .as_ref()
                .is_some_and(|tracer| tracer.watches(runtime.set(), def.index, slot));
            let traced = |probability: Option<Probability>, drawn: bool| Draw {
                evaluation: Evaluation::of(def, &rules, slot, ctx.tick()),
                probability: probability.map(Probability::value),
                drawn,
            };
            if !def.can_fire(&rules, slot) {
                if let Some(tracer) = tracer.as_ref().filter(|_| watched) {
                    tracer.weighed(traced(None, false));
                }
                continue;
            }
            let probability = def.pulse_probability(&rules, config.pulse_days);
            let mut stream = ctx.rng(u64::from(slot), PURPOSE_PULSE.wrapping_add(def.index));
            let drawn = roll(probability, &mut stream);
            if let Some(tracer) = tracer.as_ref().filter(|_| watched || drawn) {
                let draw = traced(Some(probability), drawn);
                if watched {
                    tracer.weighed(draw.clone());
                }
                if drawn {
                    tracer.drew(def.index, slot, draw);
                }
            }
            if drawn {
                out.emit(
                    u64::from(slot),
                    QueuePulse {
                        def: def.index,
                        slot,
                    },
                );
            }
        }
    }
    Ok(())
}

/// The watched event and row on the state the pulse of the traced tick sees,
/// whether or not this pulse weighs that row.
fn trace_standing(
    tracer: &EventTracer,
    runtime: &EventRuntime,
    source: &dyn DataSource,
    tick: u64,
) {
    let Some(watch) = tracer.watch() else {
        return;
    };
    let Some(def) = runtime
        .set()
        .index_of(&watch.event)
        .and_then(|index| runtime.set().get(index))
    else {
        return;
    };
    let scopes = def.bind(watch.slot);
    let rules = Ctx::new(source, &scopes);
    tracer.stands(Standing {
        evaluation: Evaluation::of(def, &rules, watch.slot, tick),
        probability: (!def.triggered_only).then(|| {
            def.pulse_probability(&rules, runtime.config().pulse_days)
                .value()
        }),
        live: source
            .rows(def.table, runtime.config().max_scope_rows)
            .contains(&watch.slot),
    });
}

/// Runs a recurring action for one row.
struct RunRecurring {
    index: usize,
    slot: u32,
}

impl Effect for RunRecurring {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let runtime = runtime_of_apply(ctx)?;
        let Some(def) = runtime.set().recurring().get(self.index) else {
            return Ok(());
        };
        // What the decide system saw, not what is there now.
        let decided = ctx
            .probe::<EventTracer>()
            .and_then(|tracer| tracer.take_decided(self.index, self.slot));
        let Some(raw) = ctx.row_raw(def.table, self.slot)? else {
            return Ok(());
        };
        let (plan, trace) = {
            let source = (runtime.binding().apply_source)(ctx);
            let scopes = def.bind(self.slot);
            let rules = Ctx::new(&*source, &scopes);
            let mut trace = ListTrace::of(
                ctx,
                &def.effects,
                &rules,
                recurring_starter(def),
                (def.table, raw),
                None,
            );
            // The action's own trigger is the first condition on every way. The
            // `if`s of the list are read on the state it is applied to.
            if let Some((trace, trigger)) = trace.as_mut().zip(decided) {
                for path in &mut trace.paths {
                    path.conditions.insert(
                        0,
                        Condition {
                            expected: true,
                            tree: trigger.clone(),
                        },
                    );
                }
            }
            (def.effects.plan_full(&rules), trace)
        };
        (runtime.binding().apply_writes)(ctx, &plan.writes)?;
        if let Some(trace) = &trace {
            trace.watch(true);
        }
        start_chains(ctx, &runtime, &plan.events, trace.as_ref())
    }
}

/// Recurring actions: every row of the scope whose trigger holds, on the days
/// the action is due.
fn recurring(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = ctx.resource::<EventRuntime>()?;
    let source = (runtime.binding().decide_source)(ctx);
    let tracer = ctx.probe::<EventTracer>();
    for (index, def) in runtime.set().recurring().iter().enumerate() {
        if !def.due(ctx.tick()) {
            continue;
        }
        for slot in source.rows(def.table, runtime.config().max_scope_rows) {
            let scopes = def.bind(slot);
            let rules = Ctx::new(&*source, &scopes);
            if def.trigger_holds(&rules) {
                if let Some(tracer) = &tracer
                    && !def.effects.triggered_events().is_empty()
                    && let Some(trigger) = def.explain_trigger(&rules)
                {
                    tracer.decided(index, slot, trigger);
                }
                out.emit(u64::from(slot), RunRecurring { index, slot });
            } else if let Some(tracer) = &tracer
                && let Some(raw) = ctx.row_raw(def.table, slot)?
            {
                trace_held_back(tracer, def, &rules, raw, ctx.tick());
            }
        }
    }
    Ok(())
}

fn recurring_starter(def: &RecurringDef) -> Starter {
    Starter {
        kind: StarterKind::Recurring,
        id: def.id.clone(),
        option: None,
    }
}

/// An action whose trigger did not hold for `slot`, told to the tracer when it
/// could have started the watched event.
fn trace_held_back(tracer: &EventTracer, def: &RecurringDef, rules: &Ctx<'_>, row: u64, tick: u64) {
    let Some(watch) = tracer.watch() else {
        return;
    };
    let path = def
        .effects
        .event_paths(rules)
        .into_iter()
        .find(|path| path.id == watch.event && path.row == Some(watch.slot));
    let (Some(path), Some(tree)) = (path, def.explain_trigger(rules)) else {
        return;
    };
    let mut conditions = vec![Condition {
        expected: true,
        tree,
    }];
    conditions.extend(path.conditions);
    tracer.starter_ran(StarterRun {
        starter: recurring_starter(def),
        tick,
        row: (def.table, row),
        chosen: None,
        conditions,
        started: false,
    });
}

/// Answers the pending choices of AI owners, as a command each.
fn ai_choice(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = ctx.resource::<EventRuntime>()?;
    let pending = ctx.table::<PendingChoiceTable>()?;
    let mut source = None;
    for id in pending.ids() {
        let (Some(owner), Some(def), Some(scope), Some(options), Some(default_option)) = (
            pending.get_owner(id),
            pending.get_def(id),
            pending.get_scope(id),
            pending.get_options(id),
            pending.get_default_option(id),
        ) else {
            continue;
        };
        let owner = Issuer(owner);
        if !(runtime.binding().is_ai)(owner) {
            continue;
        }
        let Some(def) = runtime.set().get(def) else {
            continue;
        };
        let source = source.get_or_insert_with(|| (runtime.binding().decide_source)(ctx));
        let scopes = def.bind(slot_of(scope));
        let weights = def.ai_weights(&Ctx::new(&**source, &scopes), options);
        let mut stream = ctx.rng(id.to_raw(), PURPOSE_AI_CHOICE);
        let pick = stream
            .next_weighted(&weights)
            .and_then(|index| u16::try_from(index).ok())
            .unwrap_or_else(|| u16::try_from(default_option).unwrap_or(0));
        out.command(
            owner,
            ChooseOption {
                choice: id,
                option: pick,
            },
        );
    }
    Ok(())
}
