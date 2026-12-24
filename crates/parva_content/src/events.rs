//! Events and recurring actions as content (ADR-009, ADR-016).
//!
//! The engine's event machinery lives in `parva_rules::event`: an event is a
//! trigger, a chance, effects and optionally options a player chooses from. This
//! module is its content form. [`EventContent`] and [`RecurringContent`] are
//! kind types a game registers with the [`KindRegistry`] (their JSON Schema is
//! generated from the types, like every kind), and
//! [`ContentCompiler::with_events`](crate::ContentCompiler::with_events) makes
//! the build compile all definitions of those kinds into an [`EventSet`]
//! ([`ContentDb::events`](crate::ContentDb::events)).
//!
//! ```text
//! { "kind": "event", "id": "famine",
//!   "data": {
//!     "title": "event.famine.title",
//!     "scope": "actor",
//!     "trigger": { "all": ["actor.treasury < 0", { "not": "actor.is_player" }] },
//!     "mtth": "360",
//!     "delay_days": 3,
//!     "immediate": [
//!       { "op": "add", "target": "actor.stability", "value": "-5" },
//!       { "op": "trigger_event", "id": "riots", "delay_days": 30 }
//!     ],
//!     "options": [
//!       { "id": "ration", "label": "event.famine.ration",
//!         "effects": [{ "op": "add", "target": "actor.treasury", "value": "-50" }],
//!         "ai_weight": "2" },
//!       { "id": "ignore", "label": "event.famine.ignore" }
//!     ],
//!     "default_option": "ignore", "once": true
//!   } }
//! ```
//!
//! # Identity
//!
//! The definitions of the event kind are compiled in the order of their dense
//! indices, so the index of an event in the [`EventSet`]
//! ([`EventDef::index`](parva_rules::event::EventDef::index)) is its index in the
//! content id table of the kind. That is the identity the event queue, the history and
//! pending choices store, and it is what a save remaps when content is
//! reordered.
//!
//! # References
//!
//! The `id` of a `trigger_event` effect is resolved like a reference (ADR-017):
//! a bare id is looked up in the namespace of the definition that holds the
//! effect first, then among the bare ids; an alias works. A name that does not
//! resolve is a `content.unresolved_ref` at the `id` field. The resolved
//! canonical id is what the compiled chain carries, and
//! [`Definition::reference`](crate::Definition::reference) reports the target at
//! the pointer of the field (`/immediate/1/id`).
//!
//! `had_event("id", days)` inside an expression is a string literal the loader
//! does not rewrite: it must name the *canonical* id (`m:famine` for the
//! namespaced event of a mod), and an unknown id is `content.unknown_event`.
//!
//! # Limits
//!
//! Every field is bounded: ids and scope names by
//! [`MAX_ID_LEN`], day counts by
//! [`MAX_EVENT_DAYS`], options by
//! [`MAX_EVENT_OPTIONS`], lists of
//! triggers by `MAX_TRIGGER_NODES`; nesting, expression size and effect counts
//! by the ceilings of `parva_rules` (`rules.limit`).

use std::collections::BTreeMap;

use parva_rules::event::{
    EventCompileError, EventErrorKind, EventOptionSpec, EventSet, EventSpec, MAX_EVENT_OPTIONS,
    OccurrenceSpec, RecurringSpec, compile_events,
};
use parva_rules::{
    MAX_TRIGGER_NODES, Quantifier, Schema, ScopeScanSpec, ScopeSwitchSpec, TriggerSpec,
};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::compile::{effect_location_to_pointer, expression_diagnostic};
use crate::diag::{Code, Diagnostic, Diagnostics, SourceMap};
use crate::fork::{ForkNode, find_forks};
use crate::limits::{MAX_EVENT_DAYS, MAX_ID_LEN};
use crate::resolve::{DefRef, KindIds, PostDef};
use crate::schema::{KindRegistry, SchemaError};
use crate::types::{AnyExpr, ConditionExpr, EffectList, NumberExpr, TextKey, visit_chains};

/// The default name of the kind of event definitions.
pub const EVENT_KIND: &str = "event";

/// The default name of the kind of recurring action definitions.
pub const RECURRING_KIND: &str = "recurring_action";

/// Which kinds hold events and recurring actions; see
/// [`ContentCompiler::with_events`](crate::ContentCompiler::with_events).
///
/// The name of the event kind must be the one the event runtime is configured
/// with (`parva_rules::event::EventConfig::content_kind`), because a save
/// declares its content references by it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventKinds {
    /// The kind registered with [`EventContent`].
    pub event: String,
    /// The kind registered with [`RecurringContent`]; `None` for a game without
    /// recurring actions.
    pub recurring: Option<String>,
}

impl Default for EventKinds {
    fn default() -> Self {
        EventKinds {
            event: EVENT_KIND.to_owned(),
            recurring: Some(RECURRING_KIND.to_owned()),
        }
    }
}

impl EventKinds {
    /// Checks that the kinds exist and were registered with the right types.
    pub(crate) fn check(&self, kinds: &KindRegistry) -> Result<(), SchemaError> {
        check_kind::<EventContent>(kinds, &self.event)?;
        if let Some(recurring) = &self.recurring {
            check_kind::<RecurringContent>(kinds, recurring)?;
        }
        Ok(())
    }
}

fn check_kind<T: JsonSchema>(kinds: &KindRegistry, name: &str) -> Result<(), SchemaError> {
    let wrong = |reason: &'static str| SchemaError::EventKind {
        kind: name.to_owned(),
        reason,
    };
    let registered = kinds
        .schema_of(name)
        .ok_or_else(|| wrong("it is not registered"))?;
    let expected = SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    if *registered != expected {
        return Err(wrong(
            "it was not registered with the content type of the engine (`EventContent` or `RecurringContent`)",
        ));
    }
    Ok(())
}

/// A trigger: a yes-or-no question about the world, in content form.
///
/// A plain string is a `Bool` expression. The blocks `all`, `any` and `not`
/// combine triggers; `switch` rebinds a scope to a row, `scan` to each row of a
/// table in turn, and both carry the nested trigger (`then`) they ask there.
///
/// Each block has a key of its own and the nested trigger sits *inside* the
/// `switch` or `scan` object, never next to it: two variants that shared a key
/// would make the schema check (and the field walk) visit the nested trigger once
/// per variant, which doubles the work at every level of nesting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[schemars(extend("x-parva-trigger" = true))]
pub enum TriggerDef {
    /// A `Bool` expression of the rule language.
    Condition(ConditionExpr),
    /// Every nested trigger holds; an empty list holds.
    All {
        /// The nested triggers.
        #[schemars(length(max = MAX_TRIGGER_NODES))]
        all: Vec<TriggerDef>,
    },
    /// At least one nested trigger holds; an empty list does not.
    Any {
        /// The nested triggers.
        #[schemars(length(max = MAX_TRIGGER_NODES))]
        any: Vec<TriggerDef>,
    },
    /// The nested trigger does not hold.
    Not {
        /// The negated trigger.
        not: Box<TriggerDef>,
    },
    /// Rebinds a scope to a row, then evaluates the nested trigger there.
    Switch {
        /// Which scope to rebind, to which row, and what to ask there.
        switch: ScopeSwitchDef,
    },
    /// Rebinds a scope to each row of its table in turn and asks how many satisfy
    /// the nested trigger.
    Scan {
        /// Which scope to scan, with its row filter and quantifier, and what to ask.
        scan: ScopeScanDef,
    },
}

/// Which scope a `switch` rebinds, and to which row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeSwitchDef {
    /// Name of the scope to rebind.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub scope: String,
    /// Row expression that picks the new row; its table must be the scope's.
    pub from: AnyExpr,
    /// Evaluated with the scope rebound.
    pub then: Box<TriggerDef>,
}

/// Which scope a `scan` visits, and what it asks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeScanDef {
    /// Name of the scope bound to each row in turn.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub scope: String,
    /// `Bool` expression, evaluated with the scope bound to the candidate row, that
    /// selects the rows to consider; absent, every row.
    pub filter: Option<ConditionExpr>,
    /// How many accepted rows must satisfy the nested trigger; absent, `any`.
    #[serde(default)]
    pub quantifier: QuantifierDef,
    /// Evaluated once per accepted row.
    pub then: Box<TriggerDef>,
}

/// How many of the scanned rows must satisfy the nested trigger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuantifierDef {
    /// At least one row does.
    #[default]
    Any,
    /// Every row the filter accepts does; true when there are none.
    All,
    /// At least this many rows do; `{"at_least": 0}` is always true.
    AtLeast(u32),
}

impl QuantifierDef {
    fn to_quantifier(self) -> Quantifier {
        match self {
            QuantifierDef::Any => Quantifier::Any,
            QuantifierDef::All => Quantifier::All,
            QuantifierDef::AtLeast(wanted) => Quantifier::AtLeast(wanted),
        }
    }
}

impl TriggerDef {
    /// The rule-language form.
    pub fn to_spec(&self) -> TriggerSpec {
        match self {
            TriggerDef::Condition(source) => TriggerSpec::Condition(source.0.clone()),
            TriggerDef::All { all } => {
                TriggerSpec::All(all.iter().map(TriggerDef::to_spec).collect())
            }
            TriggerDef::Any { any } => {
                TriggerSpec::Any(any.iter().map(TriggerDef::to_spec).collect())
            }
            TriggerDef::Not { not } => TriggerSpec::Not(Box::new(not.to_spec())),
            TriggerDef::Switch { switch } => TriggerSpec::Switch {
                switch: ScopeSwitchSpec {
                    scope: switch.scope.clone(),
                    from: switch.from.0.clone(),
                },
                then: Box::new(switch.then.to_spec()),
            },
            TriggerDef::Scan { scan } => TriggerSpec::Scan {
                scan: ScopeScanSpec {
                    scope: scan.scope.clone(),
                    filter: scan.filter.as_ref().map(|filter| filter.0.clone()),
                    quantifier: scan.quantifier.to_quantifier(),
                },
                then: Box::new(scan.then.to_spec()),
            },
        }
    }
}

/// An event definition (kind [`EVENT_KIND`]): something that can happen to a
/// row of a table, when and how often, what it does, and the choices it offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventContent {
    /// Localisation key of the title shown when the event fires.
    pub title: Option<TextKey>,
    /// Localisation key of the description shown when the event fires.
    pub description: Option<TextKey>,
    /// Name of the scope of the rule schema the event fires for (`country`,
    /// `province`): the table whose rows it happens to.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub scope: String,
    /// When the event may be drawn for a row; absent, always.
    pub trigger: Option<TriggerDef>,
    /// Probability per pulse (`0.1`) while the trigger holds; a number
    /// expression. Not together with `mtth`; with neither, every pulse.
    pub chance: Option<NumberExpr>,
    /// Mean time to happen, in days; the probability per pulse follows from the
    /// pulse length. A number expression. Not together with `chance`.
    pub mtth: Option<NumberExpr>,
    /// Days between the draw (or the chain that started the event) and the firing.
    #[serde(default)]
    #[schemars(range(max = MAX_EVENT_DAYS))]
    pub delay_days: u32,
    /// Effects applied when the event fires.
    #[serde(default)]
    pub immediate: EffectList,
    /// The choices of an event with a choice; absent or empty, no choice.
    #[serde(default)]
    #[schemars(length(max = MAX_EVENT_OPTIONS))]
    pub options: Vec<EventOptionContent>,
    /// Never drawn: only a `trigger_event` effect starts it.
    #[serde(default)]
    pub triggered_only: bool,
    /// Fires at most once per row.
    #[serde(default)]
    pub once: bool,
    /// Days after a firing during which it cannot fire again for the same row.
    #[serde(default)]
    #[schemars(range(max = MAX_EVENT_DAYS))]
    pub cooldown_days: u32,
    /// Days an owner has to choose; absent, the engine's default.
    #[schemars(range(max = MAX_EVENT_DAYS))]
    pub choice_timeout_days: Option<u32>,
    /// Id of the option taken at the deadline; absent, the first one available.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub default_option: Option<String>,
}

/// One choice of an event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventOptionContent {
    /// Id of the option, unique inside the event.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub id: String,
    /// Localisation key of the label shown on the choice.
    pub label: Option<TextKey>,
    /// When the option can be chosen; absent, always.
    pub trigger: Option<TriggerDef>,
    /// Effects applied when the option is chosen.
    #[serde(default)]
    pub effects: EffectList,
    /// Number expression for the weight an AI owner picks the option with;
    /// absent, `1`.
    pub ai_weight: Option<NumberExpr>,
}

/// A recurring action definition (kind [`RECURRING_KIND`]): every so many days,
/// for every row of its scope whose trigger holds, run effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecurringContent {
    /// Name of the scope of the rule schema it runs for.
    #[schemars(length(min = 1, max = MAX_ID_LEN))]
    pub scope: String,
    /// Runs on every tick `t` with `t % every_days == offset_days`.
    #[schemars(range(min = 1, max = MAX_EVENT_DAYS))]
    pub every_days: u32,
    /// Phase of the period; below `every_days`.
    #[serde(default)]
    #[schemars(range(max = MAX_EVENT_DAYS))]
    pub offset_days: u32,
    /// Runs for a row only when it holds; absent, always.
    pub trigger: Option<TriggerDef>,
    /// What it does.
    #[serde(default)]
    pub effects: EffectList,
}

// --- linking --------------------------------------------------------------------------

/// What [`build`] reads of the build in progress.
pub(crate) struct EventLink<'a> {
    pub(crate) kinds: &'a KindRegistry,
    pub(crate) rules: &'a Schema,
    pub(crate) names: &'a EventKinds,
    pub(crate) defs: &'a [PostDef],
    /// Positions in `defs`, by kind and dense index.
    pub(crate) positions: &'a [Vec<usize>],
    pub(crate) ids: &'a [KindIds],
    /// Resolved references, by position in `defs` and pointer.
    pub(crate) refs: &'a [BTreeMap<String, DefRef>],
    pub(crate) sources: &'a SourceMap,
}

/// Compiles the events and recurring actions of a build whose other stages
/// passed. Errors become diagnostics; the result is `None` when there are any.
pub(crate) fn build(link: &EventLink<'_>, diagnostics: &mut Diagnostics) -> Option<EventSet> {
    let event_kind = link.kinds.index_of(&link.names.event)?;
    let mut events = Vec::new();
    let mut event_positions = Vec::new();
    let mut fork_nodes = Vec::new();
    let mut chain_targets: Vec<BTreeMap<String, String>> = Vec::new();
    let mut ok = true;
    for &position in link.positions.get(event_kind)? {
        let def = &link.defs[position];
        match parse::<EventContent>(def, link, diagnostics) {
            Some(content) => {
                let canonical = canonical_ids(link, position);
                fork_nodes.push(ForkNode {
                    guarded: content.once || content.cooldown_days > 0,
                    immediate: content.immediate.0.clone(),
                    options: content
                        .options
                        .iter()
                        .map(|option| option.effects.0.clone())
                        .collect(),
                    targets: BTreeMap::new(),
                });
                chain_targets.push(canonical.clone());
                match event_spec(&def.id, content, &canonical, def, link, diagnostics) {
                    Some(spec) => {
                        events.push(spec);
                        event_positions.push(position);
                    }
                    None => ok = false,
                }
            }
            None => ok = false,
        }
    }
    let mut recurring = Vec::new();
    let mut recurring_positions = Vec::new();
    if let Some(kind) = link
        .names
        .recurring
        .as_deref()
        .and_then(|name| link.kinds.index_of(name))
    {
        for &position in link.positions.get(kind)? {
            let def = &link.defs[position];
            match parse::<RecurringContent>(def, link, diagnostics) {
                Some(content) => {
                    let canonical = canonical_ids(link, position);
                    recurring.push(recurring_spec(def.id.clone(), content, &canonical));
                    recurring_positions.push(position);
                }
                None => ok = false,
            }
        }
    }
    if !ok {
        return None;
    }
    match compile_events(&events, &recurring, link.rules) {
        Ok(set) => {
            if report_forks(
                link,
                &event_positions,
                fork_nodes,
                &chain_targets,
                diagnostics,
            ) {
                None
            } else {
                Some(set)
            }
        }
        Err(error) => {
            let position = owner_of(
                &error,
                link,
                &events,
                &event_positions,
                &recurring_positions,
            );
            match position {
                Some(position) => report(&error, position, link, diagnostics),
                None => diagnostics.push(Diagnostic::error(
                    Code::INTERNAL,
                    format!("an event definition does not compile: {error}"),
                )),
            }
            None
        }
    }
}

/// Refuses the loops of chains that fork (see [`crate::fork`]); `true` when it
/// found one. `canonical[i]` maps the pointer of each `trigger_event` of event
/// `i` to the canonical id it starts.
fn report_forks(
    link: &EventLink<'_>,
    event_positions: &[usize],
    mut nodes: Vec<ForkNode>,
    canonical: &[BTreeMap<String, String>],
    diagnostics: &mut Diagnostics,
) -> bool {
    let index_of: BTreeMap<&str, usize> = event_positions
        .iter()
        .enumerate()
        .map(|(index, &position)| (link.defs[position].id.as_str(), index))
        .collect();
    for (node, targets) in nodes.iter_mut().zip(canonical) {
        node.targets = targets
            .iter()
            .filter_map(|(pointer, id)| Some((pointer.clone(), *index_of.get(id.as_str())?)))
            .collect();
    }
    let forks = find_forks(&nodes);
    for fork in &forks {
        let def = &link.defs[event_positions[fork.node]];
        let names: Vec<&str> = fork
            .members
            .iter()
            .take(8)
            .map(|&member| link.defs[event_positions[member]].id.as_str())
            .collect();
        let more = if fork.members.len() > names.len() {
            ", ..."
        } else {
            ""
        };
        // The second start is the one that makes the loop fork.
        let at = fork.pointers.get(1).or_else(|| fork.pointers.first());
        let mut diagnostic = Diagnostic::error(
            Code::EVENT_FORK,
            format!(
                "{}: this event starts {} events of a loop ({}{more}) every time it fires, so the number of firings grows without bound",
                def.label(link.kinds),
                fork.starts,
                names.join(" -> "),
            ),
        )
        .at(at.and_then(|pointer| def.locate(link.sources, pointer)))
        .with_help(
            "give an event of the loop `once` or a `cooldown_days`, or start only one event of the loop per firing",
        );
        if let Some(first) = fork.pointers.first() {
            diagnostic =
                diagnostic.with_related("the first start is here", def.locate(link.sources, first));
        }
        diagnostics.push(diagnostic);
    }
    !forks.is_empty()
}

/// Whether the field an error names exists only in events (`Some(true)`), only
/// in recurring actions (`Some(false)`), or in both (`None`).
fn field_owner(error: &EventCompileError) -> Option<bool> {
    if matches!(
        &*error.kind,
        EventErrorKind::BadPeriod | EventErrorKind::ZeroDelayLoop(_)
    ) {
        return Some(matches!(&*error.kind, EventErrorKind::ZeroDelayLoop(_)));
    }
    let head = error.location.split(['.', '[']).next().unwrap_or("");
    match head {
        "immediate" | "options" | "chance" | "mtth" | "occurrence" | "default_option" => Some(true),
        "every_days" | "effects" => Some(false),
        _ => None,
    }
}

/// The definition a compile error is about, by the id it names and the field it
/// names. An event and a recurring action may share an id and a field (`trigger`,
/// `scope`); only then are the events compiled alone once more: if they fail the
/// error is theirs.
fn owner_of(
    error: &EventCompileError,
    link: &EventLink<'_>,
    events: &[EventSpec],
    event_positions: &[usize],
    recurring_positions: &[usize],
) -> Option<usize> {
    let subject = error.subject.as_str();
    let find = |positions: &[usize]| {
        positions
            .iter()
            .copied()
            .find(|&position| link.defs[position].id == subject)
    };
    match (find(event_positions), find(recurring_positions)) {
        (Some(event), Some(recurring)) => {
            let is_event = field_owner(error)
                .unwrap_or_else(|| compile_events(events, &[], link.rules).is_err());
            Some(if is_event { event } else { recurring })
        }
        (found, other) => found.or(other),
    }
}

fn parse<T: serde::de::DeserializeOwned>(
    def: &PostDef,
    link: &EventLink<'_>,
    diagnostics: &mut Diagnostics,
) -> Option<T> {
    match serde_json::from_value::<T>(def.data.clone()) {
        Ok(content) => Some(content),
        Err(error) => {
            diagnostics.push(
                Diagnostic::error(
                    Code::INTERNAL,
                    format!(
                        "{}: the data passed the schema but is not an event definition: {error}",
                        def.label(link.kinds)
                    ),
                )
                .at(def.locate(link.sources, "")),
            );
            None
        }
    }
}

/// The canonical id of each resolved `trigger_event` of the definition at
/// `position`, by pointer of the `id` field.
fn canonical_ids(link: &EventLink<'_>, position: usize) -> BTreeMap<String, String> {
    link.refs[position]
        .iter()
        .filter_map(|(pointer, target)| {
            let id = link.ids.get(target.kind)?.ids.get(target.index as usize)?;
            Some((pointer.clone(), id.clone()))
        })
        .collect()
}

/// Rewrites the ids of the chains of `list` to the canonical ids; `base` is the
/// pointer of the list.
fn canonicalise(list: &mut EffectList, base: &str, canonical: &BTreeMap<String, String>) {
    visit_chains(&mut list.0, base, &mut |pointer, id| {
        if let Some(found) = canonical.get(pointer) {
            id.clone_from(found);
        }
    });
}

fn effect_specs(
    mut list: EffectList,
    base: &str,
    canonical: &BTreeMap<String, String>,
) -> Vec<parva_rules::EffectSpec> {
    canonicalise(&mut list, base, canonical);
    list.to_specs()
}

fn event_spec(
    id: &str,
    content: EventContent,
    canonical: &BTreeMap<String, String>,
    def: &PostDef,
    link: &EventLink<'_>,
    diagnostics: &mut Diagnostics,
) -> Option<EventSpec> {
    let occurrence = match (&content.chance, &content.mtth) {
        (Some(_), Some(mtth)) => {
            diagnostics.push(
                Diagnostic::error(
                    Code::EVENT_TIMING,
                    format!(
                        "{}: an event has a `chance` or an `mtth`, not both",
                        def.label(link.kinds)
                    ),
                )
                .at(def.locate(link.sources, "/mtth"))
                .with_help(format!("remove one of them (`mtth` is `{}`)", mtth.0)),
            );
            return None;
        }
        (Some(chance), None) => OccurrenceSpec::Chance(chance.0.clone()),
        (None, Some(mtth)) => OccurrenceSpec::MeanDays(mtth.0.clone()),
        (None, None) => OccurrenceSpec::Always,
    };
    let options = content
        .options
        .into_iter()
        .enumerate()
        .map(|(index, option)| EventOptionSpec {
            id: option.id,
            trigger: option.trigger.as_ref().map(TriggerDef::to_spec),
            effects: effect_specs(
                option.effects,
                &format!("/options/{index}/effects"),
                canonical,
            ),
            ai_weight: option.ai_weight.map_or_else(|| "1".to_owned(), |w| w.0),
        })
        .collect();
    Some(EventSpec {
        id: id.to_owned(),
        scope: content.scope,
        trigger: content.trigger.as_ref().map(TriggerDef::to_spec),
        occurrence,
        delay_days: content.delay_days,
        immediate: effect_specs(content.immediate, "/immediate", canonical),
        options,
        triggered_only: content.triggered_only,
        once: content.once,
        cooldown_days: content.cooldown_days,
        choice_timeout_days: content.choice_timeout_days,
        default_option: content.default_option,
    })
}

fn recurring_spec(
    id: String,
    content: RecurringContent,
    canonical: &BTreeMap<String, String>,
) -> RecurringSpec {
    RecurringSpec {
        id,
        scope: content.scope,
        every_days: content.every_days,
        offset_days: content.offset_days,
        trigger: content.trigger.as_ref().map(TriggerDef::to_spec),
        effects: effect_specs(content.effects, "/effects", canonical),
    }
}

// --- diagnostics ----------------------------------------------------------------------

/// `options[1].effects` to `/options/1/effects`.
pub(crate) fn location_to_pointer(location: &str) -> String {
    let mut pointer = String::new();
    for segment in location.split('.').filter(|segment| !segment.is_empty()) {
        let (name, mut rest) = segment
            .split_once('[')
            .map_or((segment, ""), |(name, rest)| (name, rest));
        pointer.push('/');
        pointer.push_str(name);
        while !rest.is_empty() {
            let (index, tail) = rest.split_once(']').unwrap_or((rest, ""));
            pointer.push('/');
            pointer.push_str(index);
            rest = tail.strip_prefix('[').unwrap_or("");
        }
    }
    pointer
}

/// A trigger error location (`all[1].scan.filter`) as a pointer into the trigger
/// as written in content. A leaf `condition` is the string itself.
pub(crate) fn trigger_location_to_pointer(location: &str) -> String {
    let mut pointer = String::new();
    for segment in location.split('.').filter(|segment| !segment.is_empty()) {
        let (name, rest) = segment
            .split_once('[')
            .map_or((segment, ""), |(name, rest)| (name, rest));
        if name != "condition" {
            pointer.push('/');
            pointer.push_str(name);
        }
        let mut rest = rest;
        while !rest.is_empty() {
            let (index, tail) = rest.split_once(']').unwrap_or((rest, ""));
            pointer.push('/');
            pointer.push_str(index);
            rest = tail.strip_prefix('[').unwrap_or("");
        }
    }
    pointer
}

/// The pointer of the `trigger_event` effect that starts `event` inside the
/// list a rules error names (`immediate`, `options.effects`, `effects`).
fn chain_pointer(
    refs: &BTreeMap<String, DefRef>,
    ids: &[KindIds],
    location: &str,
    event: &str,
) -> Option<String> {
    let (prefix, must_contain) = match location {
        "immediate" => ("/immediate/", ""),
        "options.effects" => ("/options/", "/effects/"),
        "effects" => ("/effects/", ""),
        _ => return None,
    };
    refs.iter()
        .find(|(pointer, target)| {
            pointer.starts_with(prefix)
                && pointer.contains(must_contain)
                && pointer.ends_with("/id")
                && ids
                    .get(target.kind)
                    .and_then(|table| table.ids.get(target.index as usize))
                    .is_some_and(|id| id == event)
        })
        .map(|(pointer, _)| pointer.clone())
}

/// Turns the error of `compile_events` into a diagnostic at the field that
/// caused it.
fn report(
    error: &EventCompileError,
    position: usize,
    link: &EventLink<'_>,
    diagnostics: &mut Diagnostics,
) {
    let def = &link.defs[position];
    let label = def.label(link.kinds);
    let base = if error.location == "occurrence" {
        if def.data.get("chance").is_some() {
            "/chance".to_owned()
        } else {
            "/mtth".to_owned()
        }
    } else {
        location_to_pointer(&error.location)
    };
    let source_at = |pointer: &str| -> String {
        def.data
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let plain = |code: Code, message: String, pointer: &str, help: Option<String>| {
        let mut diagnostic = Diagnostic::error(code, format!("{label}: {message}"))
            .at(def.locate(link.sources, pointer));
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        diagnostic
    };
    let diagnostic = match &*error.kind {
        // The id of the definition sits in the operation, not in its data.
        EventErrorKind::DuplicateId | EventErrorKind::BadId if error.location == "id" => {
            let code = if matches!(&*error.kind, EventErrorKind::BadId) {
                Code::BAD_ID
            } else {
                Code::DUPLICATE_ID
            };
            Diagnostic::error(code, format!("{label}: {}", error.kind)).at(def.id_location.clone())
        }
        EventErrorKind::Trigger(located) => {
            let pointer = format!("{base}{}", trigger_location_to_pointer(&located.location));
            expression_diagnostic(
                link.kinds,
                def,
                link.sources,
                &pointer,
                &source_at(&pointer),
                &located.error,
            )
        }
        EventErrorKind::Expression(inner) => expression_diagnostic(
            link.kinds,
            def,
            link.sources,
            &base,
            &source_at(&base),
            inner,
        ),
        EventErrorKind::Effects(failure) => {
            let pointer = format!("{base}{}", effect_location_to_pointer(&failure.location));
            expression_diagnostic(
                link.kinds,
                def,
                link.sources,
                &pointer,
                &source_at(&pointer),
                &failure.error,
            )
        }
        EventErrorKind::DuplicateId => {
            plain(Code::DUPLICATE_ID, error.kind.to_string(), &base, None)
        }
        EventErrorKind::BadId => plain(Code::BAD_ID, error.kind.to_string(), &base, None),
        EventErrorKind::UnknownScope(name) => plain(
            Code::EVENT_SCOPE,
            error.kind.to_string(),
            &base,
            Some(format!(
                "use a scope the game declares for the rule schema (`{name}` is not one)"
            )),
        ),
        EventErrorKind::Occurrence(_) | EventErrorKind::BadPeriod => {
            plain(Code::EVENT_TIMING, error.kind.to_string(), &base, None)
        }
        EventErrorKind::TooManyOptions
        | EventErrorKind::DuplicateOption(_)
        | EventErrorKind::UnknownDefaultOption(_) => {
            plain(Code::EVENT_OPTION, error.kind.to_string(), &base, None)
        }
        EventErrorKind::UnknownEvent(name) => {
            let pointer = chain_pointer(&link.refs[position], link.ids, &error.location, name)
                .unwrap_or_else(|| base.clone());
            let near = link
                .kinds
                .index_of(&link.names.event)
                .and_then(|kind| link.ids.get(kind))
                .and_then(|table| {
                    diagnostics.suggest(name, table.lookup.keys().map(String::as_str))
                })
                .map(|near| format!("did you mean `{near}`?"))
                .unwrap_or_else(|| {
                    "`had_event` takes the canonical id of an event definition".to_owned()
                });
            plain(
                Code::UNKNOWN_EVENT,
                error.kind.to_string(),
                &pointer,
                Some(near),
            )
        }
        EventErrorKind::WrongScopeTable { event, .. } => {
            let pointer = chain_pointer(&link.refs[position], link.ids, &error.location, event)
                .unwrap_or_else(|| base.clone());
            plain(
                Code::EVENT_SCOPE,
                error.kind.to_string(),
                &pointer,
                Some(
                    "give the chain a `scope` expression that evaluates to a row of the table the event is scoped to"
                        .to_owned(),
                ),
            )
        }
        EventErrorKind::ZeroDelayLoop(_) => plain(
            Code::EVENT_LOOP,
            error.kind.to_string(),
            "",
            Some("give one link of the loop a `delay_days` of at least 1".to_owned()),
        ),
    };
    diagnostics.push(diagnostic);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EffectDef;

    #[test]
    fn rules_locations_become_pointers() {
        assert_eq!(
            location_to_pointer("options[1].effects"),
            "/options/1/effects"
        );
        assert_eq!(location_to_pointer("trigger"), "/trigger");
        assert_eq!(location_to_pointer("options.trigger"), "/options/trigger");
        assert_eq!(location_to_pointer(""), "");
    }

    #[test]
    fn trigger_locations_become_pointers() {
        assert_eq!(trigger_location_to_pointer("condition"), "");
        assert_eq!(trigger_location_to_pointer("all[1].condition"), "/all/1");
        assert_eq!(
            trigger_location_to_pointer("all[1].scan.filter"),
            "/all/1/scan/filter"
        );
        // The nested trigger of a block sits inside the block object, as the
        // rules name it.
        assert_eq!(
            trigger_location_to_pointer("switch.then.not.condition"),
            "/switch/then/not"
        );
        assert_eq!(
            trigger_location_to_pointer("all[1].scan.then.all[0].switch.from"),
            "/all/1/scan/then/all/0/switch/from"
        );
        assert_eq!(
            trigger_location_to_pointer("switch.then.scan.then.condition"),
            "/switch/then/scan/then"
        );
    }

    #[test]
    fn effect_chains_are_visited_with_their_pointers() {
        let mut list: Vec<EffectDef> = serde_json::from_value(serde_json::json!([
            { "op": "trigger_event", "id": "a" },
            { "op": "if", "condition": "true",
              "then": [{ "op": "trigger_event", "id": "b" }],
              "otherwise": [{ "op": "add", "target": "x", "value": "1" },
                            { "op": "trigger_event", "id": "c" }] },
        ]))
        .unwrap();
        let mut seen = Vec::new();
        visit_chains(&mut list, "/effects", &mut |pointer, id| {
            seen.push((pointer.to_owned(), id.clone()));
            id.push('!');
        });
        assert_eq!(
            seen,
            vec![
                ("/effects/0/id".to_owned(), "a".to_owned()),
                ("/effects/1/then/0/id".to_owned(), "b".to_owned()),
                ("/effects/1/otherwise/1/id".to_owned(), "c".to_owned()),
            ]
        );
    }
}
