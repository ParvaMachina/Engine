//! Profiles: the content that gives an actor its character.
//!
//! The game declares in Rust **what** can be pursued and done (a
//! [`Vocabulary`]); a definition of the content kind `ai_profile` says **how
//! much** each of those is worth to an actor, in the rule language:
//!
//! ```jsonc
//! {
//!   "kind": "ai_profile",
//!   "id": "diligent",
//!   "data": {
//!     "goals": {
//!       "keep_green": { "priority": "100 - bed.moisture", "when": "bed.moisture < 60" }
//!     },
//!     "actions": {
//!       "water": { "score": "sense.dryness", "when": "actor.water >= 1", "weight": 150 }
//!     }
//!   }
//! }
//! ```
//!
//! A goal or an action the profile does not list is one this actor never takes
//! up. A name the vocabulary does not have, an expression that does not compile
//! and a value out of range are diagnostics of the content build, at their file,
//! line and column.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use parva_content::{
    ConditionExpr, ContentDb, Definition, KindName, KindRegistry, Location, NumberExpr, SchemaError,
};
use parva_rules::{Program, Schema};
use parva_sim::{Resource, TableMeta, TableTag};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::budget::Limits;
use crate::score::Rule;
use crate::tables::{GOAL_KIND_IDS, MEMORY_KEY_IDS};

/// The content kind of profiles.
pub const PROFILE_KIND: &str = "ai_profile";

/// Names the profile kind in a reference: `Ref<AiProfileKind>`.
#[derive(Debug)]
pub struct AiProfileKind;

impl KindName for AiProfileKind {
    const NAME: &'static str = PROFILE_KIND;
}

/// Something an actor can pursue.
#[derive(Clone, Copy, Debug)]
pub struct GoalKind {
    /// Its name in profiles and saves.
    pub name: &'static str,
    /// The scope of the rule schema the target row is bound to; `None` for a
    /// goal with no target.
    pub target: Option<&'static str>,
}

/// Whether the command of an action says when it went through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// The command calls [`confirm`](crate::confirm) in `apply`. An order that
    /// nothing confirmed was refused, and waits longer before it is given again.
    ByCommand,
    /// Nothing is tracked: the same order may be given turn after turn.
    Never,
}

/// Something an actor can do.
#[derive(Clone, Copy, Debug)]
pub struct ActionKind {
    /// Its name in profiles and saves; also what breaks a tie between equal
    /// scores.
    pub name: &'static str,
    /// The scope of the rule schema the target row is bound to; `None` for an
    /// action with no target.
    pub target: Option<&'static str>,
    /// How a refusal is found out.
    pub confirm: Confirm,
}

/// The numbers the game works out for a candidate and expressions read by name,
/// `sense.dryness`.
///
/// It is a table type that is in the rule schema and never in the world: its
/// columns, all `Fx`, are the features.
#[derive(Clone, Copy, Debug)]
pub struct FeatureTable {
    /// The scope of the rule schema bound to it.
    pub scope: &'static str,
    /// Its metadata (`SenseTable::table_meta`).
    pub table: fn() -> &'static TableMeta,
}

/// What a game's actors can pursue and do, and the names expressions know the
/// rows by. Names are identifiers: `[a-z][a-z0-9_]*`.
#[derive(Clone, Copy, Debug)]
pub struct Vocabulary {
    /// The scope bound to the actor's row.
    pub actor_scope: &'static str,
    /// The features of candidates, if the game has any.
    pub features: Option<FeatureTable>,
    /// The goal kinds; a goal kind is named by its index here.
    pub goals: &'static [GoalKind],
    /// The actions; an action is named by its index here.
    pub actions: &'static [ActionKind],
    /// Memory keys of the game's own ([`Remember`](crate::Remember)).
    pub notes: &'static [&'static str],
}

impl Vocabulary {
    /// The index of the goal kind called `name`.
    pub fn goal(&self, name: &str) -> Option<u32> {
        index_of(self.goals.iter().map(|goal| goal.name), name)
    }

    /// The index of the action called `name`; also the memory key its refused
    /// orders are remembered under.
    pub fn action(&self, name: &str) -> Option<u32> {
        index_of(self.actions.iter().map(|action| action.name), name)
    }

    /// The memory key of the note called `name`.
    pub fn note(&self, name: &str) -> Option<u32> {
        index_of(self.memory_key_names(), name).filter(|key| *key as usize >= self.actions.len())
    }

    fn memory_key_names(&self) -> impl Iterator<Item = &'static str> {
        self.actions
            .iter()
            .map(|action| action.name)
            .chain(self.notes.iter().copied())
    }

    /// The columns of the two tables that hold an index of this vocabulary, as a
    /// save needs them: `(table, column, content kind, ids)`, for
    /// `TableRegistry::declare_content_ref` and `set_content_ids` of
    /// `parva_save`. A save then maps them by name, so goals and actions may be
    /// added and reordered.
    pub fn content_columns(&self) -> [(&'static str, &'static str, &'static str, Vec<String>); 2] {
        let owned = |name: &str| name.to_owned();
        [
            (
                "ai_goal",
                "kind",
                GOAL_KIND_IDS,
                self.goals.iter().map(|goal| owned(goal.name)).collect(),
            ),
            (
                "ai_memory",
                "key",
                MEMORY_KEY_IDS,
                self.memory_key_names().map(owned).collect(),
            ),
        ]
    }

    fn check_names(&self) -> Result<(), ProfileError> {
        let goals: Vec<&str> = self.goals.iter().map(|goal| goal.name).collect();
        let keys: Vec<&str> = self.memory_key_names().collect();
        for names in [goals, keys] {
            for (index, name) in names.iter().enumerate() {
                if !parva_content::schema::is_valid_identifier(name, 64) {
                    return Err(ProfileError::Vocabulary(format!(
                        "`{name}` is not a name of lowercase letters, digits and `_`"
                    )));
                }
                if names[..index].contains(name) {
                    return Err(ProfileError::Vocabulary(format!(
                        "`{name}` is declared twice"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn index_of(mut names: impl Iterator<Item = &'static str>, name: &str) -> Option<u32> {
    names
        .position(|known| known == name)
        .and_then(|index| u32::try_from(index).ok())
}

/// The ceilings a profile sets below the game's ([`Limits`]). What is absent is
/// the game's ceiling; what is above it has no effect.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetDef {
    /// Candidates a turn may look at.
    #[schemars(with = "u32", range(max = 1_000_000), transform = drop_default)]
    pub candidates: Option<u32>,
    /// Nodes a turn may walk.
    #[schemars(with = "u32", range(max = 1_000_000), transform = drop_default)]
    pub nodes: Option<u32>,
    /// Route searches a turn may make.
    #[schemars(with = "u32", range(max = 1_000_000), transform = drop_default)]
    pub routes: Option<u32>,
    /// Orders a turn may give; the engine allows no more than 16 to a row.
    #[schemars(with = "u32", range(max = 16), transform = drop_default)]
    pub orders: Option<u32>,
}

/// How long a refused order waits: `first_days` after one refusal, twice as long
/// after each further one, never more than `max_days`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BackoffDef {
    /// The wait after the first refusal.
    #[schemars(range(min = 1, max = 36_000))]
    pub first_days: u32,
    /// The longest wait.
    #[schemars(range(min = 1, max = 36_000))]
    pub max_days: u32,
}

impl Default for BackoffDef {
    fn default() -> Self {
        BackoffDef {
            first_days: 60,
            max_days: 720,
        }
    }
}

impl BackoffDef {
    /// The wait after `refusals` orders in a row went unconfirmed.
    pub(crate) fn delay(&self, refusals: u32) -> u64 {
        let doubled = u64::from(self.first_days) << refusals.saturating_sub(1).min(20);
        doubled.min(u64::from(self.max_days))
    }
}

fn whole_weight() -> u32 {
    100
}

fn default_lifetime() -> u32 {
    360
}

/// Removes the `default` keyword from a field schema: an optional expression is
/// absent or a string, and a `null` default would contradict that.
fn drop_default(schema: &mut schemars::Schema) {
    schema.remove("default");
}

/// What a profile says about a goal kind.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalDef {
    /// How much the goal matters; adopted only when positive.
    pub priority: NumberExpr,
    /// When it is worth holding; always, when absent.
    #[serde(default)]
    #[schemars(with = "ConditionExpr", transform = drop_default)]
    pub when: Option<ConditionExpr>,
    /// The priority in percent of what the expression gives.
    #[serde(default = "whole_weight")]
    #[schemars(range(max = 1000))]
    pub weight: u32,
    /// Days after which an adopted goal is given up (and may be adopted anew).
    #[serde(default = "default_lifetime")]
    #[schemars(range(min = 1, max = 36_000))]
    pub lifetime_days: u32,
}

/// What a profile says about an action.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionDef {
    /// What doing it is worth; ordered only when positive.
    pub score: NumberExpr,
    /// When it may be done; always, when absent.
    #[serde(default)]
    #[schemars(with = "ConditionExpr", transform = drop_default)]
    pub when: Option<ConditionExpr>,
    /// The score in percent of what the expression gives.
    #[serde(default = "whole_weight")]
    #[schemars(range(max = 1000))]
    pub weight: u32,
}

/// A profile definition as content writes it. Goals and actions are keyed by the
/// names of the vocabulary.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileDef {
    /// Ceilings lower than the game's.
    #[serde(default)]
    pub(crate) budget: BudgetDef,
    /// How long refused orders wait.
    #[serde(default)]
    pub(crate) backoff: BackoffDef,
    /// The goals the actor pursues.
    #[serde(default)]
    pub(crate) goals: BTreeMap<String, GoalDef>,
    /// The actions the actor takes.
    #[serde(default)]
    pub(crate) actions: BTreeMap<String, ActionDef>,
}

/// Why profiles could not be registered or compiled.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    /// The vocabulary contradicts itself or the rule schema.
    #[error("ai vocabulary: {0}")]
    Vocabulary(String),
    /// The kind could not be registered.
    #[error(transparent)]
    Kind(#[from] SchemaError),
    /// The content was built without the profile kind of [`register_profiles`].
    #[error("the content has no `{PROFILE_KIND}` kind of this vocabulary")]
    Unregistered,
    /// Definitions the content build accepted do not fit the vocabulary: every
    /// fault, in definition order.
    #[error("{}", lines(.0))]
    Definitions(Vec<DefinitionError>),
}

fn lines(errors: &[DefinitionError]) -> String {
    let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// One fault of one definition.
#[derive(Debug)]
pub struct DefinitionError {
    /// Where the definition is (content keeps no position per field).
    pub location: Option<Location>,
    /// Its id.
    pub id: String,
    /// What is wrong, with the field.
    pub message: String,
}

impl fmt::Display for DefinitionError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(location) = &self.location {
            write!(out, "{location}: ")?;
        }
        write!(out, "{PROFILE_KIND}/{}: {}", self.id, self.message)
    }
}

/// Registers the content kind `ai_profile` of a vocabulary: the schema of a
/// definition lists the vocabulary's goals and actions, so a misspelt name is a
/// diagnostic.
///
/// # Errors
///
/// A name of the vocabulary is malformed or repeated, or the kind is registered.
pub fn register_profiles(
    kinds: KindRegistry,
    vocabulary: &Vocabulary,
) -> Result<KindRegistry, ProfileError> {
    vocabulary.check_names()?;
    let generator = SchemaSettings::draft2020_12().into_generator();
    let mut schema = generator.into_root_schema_for::<ProfileDef>().to_value();
    let goals: Vec<&str> = vocabulary.goals.iter().map(|goal| goal.name).collect();
    let actions: Vec<&str> = vocabulary
        .actions
        .iter()
        .map(|action| action.name)
        .collect();
    for (field, names) in [("goals", goals), ("actions", actions)] {
        name_the_keys(&mut schema, field, &names)?;
    }
    Ok(kinds.register_schema(PROFILE_KIND, schema)?)
}

/// Turns the map schema of `field` into an object with exactly `names` as its
/// optional keys.
fn name_the_keys(schema: &mut Value, field: &str, names: &[&str]) -> Result<(), ProfileError> {
    let broken = || ProfileError::Vocabulary(format!("no map schema for `{field}`"));
    let map = schema
        .pointer_mut(&format!("/properties/{field}"))
        .and_then(Value::as_object_mut)
        .ok_or_else(broken)?;
    let item = map.remove("additionalProperties").ok_or_else(broken)?;
    let properties: Map<String, Value> = names
        .iter()
        .map(|name| ((*name).to_owned(), item.clone()))
        .collect();
    map.insert("properties".to_owned(), Value::Object(properties));
    map.insert("additionalProperties".to_owned(), Value::Bool(false));
    Ok(())
}

/// A scope a target row is bound to, and the table that row has to be of.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    pub(crate) scope: usize,
    pub(crate) name: &'static str,
    pub(crate) table: TableTag,
}

/// The vocabulary resolved against the rule schema.
#[derive(Debug)]
pub(crate) struct Layout {
    pub(crate) vocabulary: Vocabulary,
    pub(crate) scopes: usize,
    pub(crate) actor_scope: usize,
    pub(crate) feature_scope: Option<usize>,
    pub(crate) feature_table: Option<&'static TableMeta>,
    pub(crate) goal_targets: Vec<Option<Binding>>,
    pub(crate) action_targets: Vec<Option<Binding>>,
}

impl Layout {
    fn new(vocabulary: Vocabulary, schema: &Schema) -> Result<Layout, ProfileError> {
        vocabulary.check_names()?;
        let scope = |name: &str| {
            let index = schema.scope_index(name)?;
            let table = schema.table(schema.scope_table(index)?)?;
            Some((index, table))
        };
        let missing =
            |name: &str| ProfileError::Vocabulary(format!("the rule schema has no scope `{name}`"));
        let (actor_scope, _) =
            scope(vocabulary.actor_scope).ok_or_else(|| missing(vocabulary.actor_scope))?;
        let features = match vocabulary.features {
            None => None,
            Some(features) => {
                let meta = (features.table)();
                let (index, table) =
                    scope(features.scope).ok_or_else(|| missing(features.scope))?;
                if index == actor_scope || table.name != meta.name {
                    return Err(ProfileError::Vocabulary(format!(
                        "scope `{}` has to be a scope of its own, bound to `{}`",
                        features.scope, meta.name
                    )));
                }
                if let Some(column) = meta.columns.iter().find(|column| column.ty != "Fx") {
                    return Err(ProfileError::Vocabulary(format!(
                        "feature `{}` is `{}`, features are `Fx`",
                        column.name, column.ty
                    )));
                }
                Some((index, meta))
            }
        };
        let feature_scope = features.map(|(index, _)| index);
        let bind = |target: Option<&str>| -> Result<Option<Binding>, ProfileError> {
            let Some(name) = target else {
                return Ok(None);
            };
            let (index, table) = scope(name).ok_or_else(|| missing(name))?;
            if index == actor_scope || Some(index) == feature_scope {
                return Err(ProfileError::Vocabulary(format!(
                    "scope `{name}` cannot be a target: it is the actor's or the features'"
                )));
            }
            Ok(Some(Binding {
                scope: index,
                name: table.name,
                table: TableTag::of(table.name),
            }))
        };
        Ok(Layout {
            scopes: schema.scope_count(),
            actor_scope,
            feature_scope,
            feature_table: features.map(|(_, meta)| meta),
            goal_targets: vocabulary
                .goals
                .iter()
                .map(|goal| bind(goal.target))
                .collect::<Result<_, _>>()?,
            action_targets: vocabulary
                .actions
                .iter()
                .map(|action| bind(action.target))
                .collect::<Result<_, _>>()?,
            vocabulary,
        })
    }
}

/// A goal a profile pursues.
#[derive(Clone, Debug)]
pub(crate) struct GoalRule {
    pub(crate) rule: Rule,
    pub(crate) lifetime: u64,
}

/// One compiled profile.
#[derive(Clone, Debug)]
pub struct Profile {
    id: String,
    pub(crate) layout: Arc<Layout>,
    limits: Limits,
    pub(crate) backoff: BackoffDef,
    /// By goal kind.
    pub(crate) goals: Vec<Option<GoalRule>>,
    /// By action.
    pub(crate) actions: Vec<Option<Rule>>,
}

impl Profile {
    /// The id of its definition.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The ceilings it sets; `u32::MAX` where it sets none.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The vocabulary it was compiled against.
    pub fn vocabulary(&self) -> &Vocabulary {
        &self.layout.vocabulary
    }

    /// Whether it pursues the goal kind `kind`.
    pub fn has_goal(&self, kind: u32) -> bool {
        self.goals.get(kind as usize).is_some_and(Option::is_some)
    }

    /// Whether it takes the action `action`.
    pub fn has_action(&self, action: u32) -> bool {
        self.actions
            .get(action as usize)
            .is_some_and(Option::is_some)
    }

    /// The profile of `definition`; every fault goes to `errors`, and the
    /// profile is of use only when there is none.
    fn compile(
        definition: &Definition,
        layout: &Arc<Layout>,
        errors: &mut Vec<DefinitionError>,
    ) -> Result<Profile, ProfileError> {
        let fault = |message: String| DefinitionError {
            location: definition.origin().cloned(),
            id: definition.id().to_owned(),
            message,
        };
        let data: ProfileDef = match definition.parse() {
            Ok(data) => data,
            Err(error) => {
                errors.push(fault(error.to_string()));
                ProfileDef::default()
            }
        };
        let mut program = |path: String, target: Option<Binding>| -> Option<Program> {
            let Some(program) = definition.expr(&path) else {
                errors.push(fault(format!("`{path}` was not compiled")));
                return None;
            };
            let bound = |scope: usize| {
                scope == layout.actor_scope
                    || Some(scope) == layout.feature_scope
                    || target.is_some_and(|target| target.scope == scope)
            };
            if program.scopes_used().into_iter().all(bound) {
                Some(program.clone())
            } else {
                errors.push(fault(format!(
                    "`{path}` reads a scope that nothing is bound to here: it may name the actor, the features and its own target"
                )));
                None
            }
        };
        let vocabulary = layout.vocabulary;
        let mut goals = vec![None; vocabulary.goals.len()];
        for (name, goal) in &data.goals {
            let kind = vocabulary.goal(name).ok_or(ProfileError::Unregistered)?;
            let target = layout.goal_targets[kind as usize];
            let score = program(format!("/goals/{name}/priority"), target);
            let when = goal
                .when
                .as_ref()
                .and_then(|_| program(format!("/goals/{name}/when"), target));
            goals[kind as usize] = score.map(|score| GoalRule {
                rule: Rule {
                    score,
                    when,
                    weight: goal.weight,
                },
                lifetime: u64::from(goal.lifetime_days),
            });
        }
        let mut actions = vec![None; vocabulary.actions.len()];
        for (name, action) in &data.actions {
            let index = vocabulary.action(name).ok_or(ProfileError::Unregistered)?;
            let target = layout.action_targets[index as usize];
            let score = program(format!("/actions/{name}/score"), target);
            let when = action
                .when
                .as_ref()
                .and_then(|_| program(format!("/actions/{name}/when"), target));
            actions[index as usize] = score.map(|score| Rule {
                score,
                when,
                weight: action.weight,
            });
        }
        let budget = data.budget;
        let set = |ceiling: Option<u32>| ceiling.unwrap_or(u32::MAX);
        Ok(Profile {
            id: definition.id().to_owned(),
            layout: Arc::clone(layout),
            limits: Limits {
                candidates: set(budget.candidates),
                nodes: set(budget.nodes),
                routes: set(budget.routes),
                orders: set(budget.orders),
            },
            backoff: data.backoff,
            goals,
            actions,
        })
    }
}

/// Every profile of a built content, by its dense index: what a `Ref` to a
/// profile resolves to.
///
/// It is a [resource](parva_sim::resource): the AI systems declare it.
#[derive(Clone, Debug)]
pub struct Profiles {
    list: Vec<Profile>,
    fingerprint: [u8; 32],
}

impl Profiles {
    /// Compiles the profiles of `content`, built with [`register_profiles`] of
    /// the same vocabulary and with expressions checked against `schema`.
    ///
    /// # Errors
    ///
    /// The vocabulary does not fit the schema, the content has no profile kind,
    /// or expressions of definitions read a scope nothing is bound to where they
    /// stand (all of them are reported).
    pub fn compile(
        content: &ContentDb,
        vocabulary: &Vocabulary,
        schema: &Schema,
    ) -> Result<Profiles, ProfileError> {
        let layout = Arc::new(Layout::new(*vocabulary, schema)?);
        let kind = content
            .kind(PROFILE_KIND)
            .ok_or(ProfileError::Unregistered)?;
        let mut errors = Vec::new();
        let list = kind
            .iter()
            .map(|definition| Profile::compile(definition, &layout, &mut errors))
            .collect::<Result<_, _>>()?;
        if !errors.is_empty() {
            return Err(ProfileError::Definitions(errors));
        }
        Ok(Profiles {
            list,
            fingerprint: *content.fingerprint().as_bytes(),
        })
    }

    /// The profile with dense index `index`.
    pub fn get(&self, index: u32) -> Option<&Profile> {
        self.list.get(index as usize)
    }

    /// The number of profiles.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

impl Resource for Profiles {
    const NAME: &'static str = "ai_profiles";

    fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}
