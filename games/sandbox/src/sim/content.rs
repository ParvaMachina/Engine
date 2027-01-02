//! Content of the sandbox: the kinds of definitions, their schemas, and the
//! compiled runtime the systems read.
//!
//! Each kind is a Rust type deriving `Deserialize` and `JsonSchema` (ADR-016);
//! its JSON Schema is generated from the type, so the two cannot drift apart.
//!
//! Nine kinds exist (ADR-016, ADR-017, ADR-032):
//!
//! - `country`: a country and where it starts;
//! - `modifier`: a contribution to a modifier key of every country (its tax
//!   efficiency or its construction speed), in one layer of the stacking order,
//!   with an optional condition;
//! - `price_modifier`: the same for the price of every good of every market;
//! - `event`: something that happens to a country, drawn or started by another
//!   event, with immediate effects and optionally a choice
//!   ([`parva_content::EventContent`]);
//! - `recurring_action`: effects run every so many days
//!   ([`parva_content::RecurringContent`]);
//! - `ai_profile`: what the goals and actions of [`super::ai`] are worth to a
//!   country the computer plays ([`parva_ai`]); a country definition names one;
//! - `good`, `recipe` and `stratum`: what is traded, what turns goods into
//!   goods and the groups people live in ([`super::econ`]).
//!
//! The rule schema has the scopes a profile's expressions name besides `actor`:
//! `rival`, `site` and `sense`. Nothing binds them elsewhere, so a modifier, an
//! event or a recurring action that names one is refused: in an expression, a
//! trigger, an effect or as the scope it fires for.
//!
//! A price modifier reads through the scope `market_good`, and only what
//! its row keeps between two turns of its market (`supply`, `demand`, `traded`,
//! `good`, `market`), so that the price can be explained at any tick with the
//! value it has. Anything else it reads is refused, as is a modifier of a
//! country that reads the markets.
//!
//! Which columns content may write is a declaration of the rule schema
//! ([`Schema::writable`]), so a definition that writes another one is a
//! diagnostic when the content is compiled.
//!
//! Systems are plain function pointers, so they cannot capture the compiled
//! content. The content is compiled into a [`Runtime`] and, for the events, into
//! an [`EventRuntime`]; both are [resources](parva_sim::resource) of the
//! simulation: the systems that need them declare them, and the world and every
//! snapshot carry them. Two simulations in one process each hold their own, and a
//! snapshot keeps the runtime it was taken with. Which content a world was built
//! from is told by the fingerprint in the headers of its saves and replays.

use std::collections::BTreeMap;

use parva_ai::{AiProfileKind, register_profiles};
use parva_content::{
    ConditionExpr, ContentCompiler, ContentDb, Definition, EffectList, EventContent, EventKinds,
    KindName, KindRegistry, NumberExpr, RecurringContent, Ref, TextKey, TriggerDef,
};
use parva_det::Fx;
use parva_rules::event::{EventConfig, EventRuntime, RuntimeError};
use parva_rules::{
    Layer, Modifier, ModifierKey, ModifierKeyDecl, ModifierSet, ModifierSource, ModifierTarget,
    PlannedWrite, Schema, SchemaError as RulesSchemaError, Stacking, Value, WriteOp,
    compile_effects, compile_trigger,
};
use parva_sim::{ApplyCtx, Reflect, Resource, ResourceError, SystemError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ai::{SenseTable, VOCABULARY};
use super::econ::Economy;
use super::econ::markets;
use super::econ::setup::Definitions;
use super::econ::tables::{MarketGoodTable, MarketTable};
use super::events;
use super::map::MapError;
use super::resources::Resources;
use super::setup::pack_tag;
use super::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::{MAX_DEVELOPMENT, MAX_STABILITY, MAX_TAX_RATE};

/// The kind of country definitions.
pub const KIND_COUNTRY: &str = "country";
/// The kind of modifier definitions.
pub const KIND_MODIFIER: &str = "modifier";
/// The kind of price modifier definitions.
pub const KIND_PRICE_MODIFIER: &str = "price_modifier";
/// The kind of event definitions.
pub const KIND_EVENT: &str = "event";
/// The kind of recurring action definitions.
pub const KIND_RECURRING: &str = "recurring_action";
/// The kind of good definitions.
pub const KIND_GOOD: &str = "good";
/// The kind of recipe definitions.
pub const KIND_RECIPE: &str = "recipe";
/// The kind of stratum definitions.
pub const KIND_STRATUM: &str = "stratum";

/// The share added to what a country's tax base yields, `0.1` meaning ten
/// percent more. Its base is `0`.
pub const TAX_EFFICIENCY: ModifierKey = ModifierKey(0);
/// How fast a country builds, `1` being the normal speed. Its base is `1`.
pub const CONSTRUCTION_SPEED: ModifierKey = ModifierKey(1);
/// Where the price of a good in a market is heading, what the content's price
/// modifiers change. Its base is the good's base price.
pub const PRICE: ModifierKey = ModifierKey(2);

/// The scope a price expression names its row of `market_good` by.
const PRICE_SCOPE: &str = "market_good";
/// The columns of `market_good` a price may read: what keeps its value between
/// two turns of the market.
const PRICE_READS: [&str; 5] = ["market", "good", "supply", "demand", "traded"];

/// [`ModifierSource::kind`] of a modifier defined in content; its `id` is the
/// definition's dense index.
pub const SOURCE_CONTENT_MODIFIER: u32 = 1;
/// [`ModifierSource::kind`] of a price modifier; its `id` is the definition's
/// dense index among the price modifiers.
pub const SOURCE_PRICE_MODIFIER: u32 = 2;

/// A country definition (kind `country`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountryDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// Key of the capital province on the map.
    #[schemars(length(min = 1, max = 128))]
    pub capital: String,
    /// Starting treasury.
    #[schemars(range(min = -1_000_000, max = 1_000_000))]
    pub treasury: i64,
    /// Starting tax rate in thousandths (`200` is 0.2).
    #[schemars(range(min = 0, max = 600))]
    pub tax_permille: u32,
    /// Armies the country starts with, all in the capital.
    #[schemars(range(min = 0, max = 8))]
    pub armies: u32,
    /// Strength of each starting army.
    #[schemars(range(min = 1, max = 100))]
    pub army_strength: u32,
    /// Whether the AI plays the country.
    pub ai: bool,
    /// The `ai_profile` that plays it, when the AI does.
    pub profile: Ref<AiProfileKind>,
}

/// The modifier key a modifier contributes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModifierKeyName {
    /// The share added to what a country's tax base yields.
    #[default]
    TaxEfficiency,
    /// How fast a country builds.
    ConstructionSpeed,
}

impl ModifierKeyName {
    /// The key the name stands for.
    pub const fn key(self) -> ModifierKey {
        match self {
            ModifierKeyName::TaxEfficiency => TAX_EFFICIENCY,
            ModifierKeyName::ConstructionSpeed => CONSTRUCTION_SPEED,
        }
    }
}

/// Where a modifier sits in the stacking order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModifierLayer {
    /// Added to the base.
    #[default]
    Flat,
    /// A fraction added to one factor shared by all increases.
    Increase,
    /// A factor applied on its own.
    Multiply,
}

impl ModifierLayer {
    const fn layer(self) -> Layer {
        match self {
            ModifierLayer::Flat => Layer::Flat,
            ModifierLayer::Increase => Layer::Increase,
            ModifierLayer::Multiply => Layer::Multiply,
        }
    }
}

/// A modifier definition (kind `modifier`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModifierDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// The key it contributes to; the tax efficiency, when absent.
    #[serde(default)]
    pub key: ModifierKeyName,
    /// How it stacks; added to the base, when absent.
    #[serde(default)]
    pub layer: ModifierLayer,
    /// What it contributes to the country it applies to.
    pub amount: NumberExpr,
    /// When it applies; always, when absent.
    // `with` keeps `null` out of the type (the field is absent or a condition) and
    // `serde(default)` keeps it optional; the `null` default that implies would
    // contradict the type, so the transform drops it.
    #[serde(default)]
    #[schemars(with = "ConditionExpr", transform = drop_default)]
    pub when: Option<ConditionExpr>,
}

/// A contribution to the price of every good (kind `price_modifier`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PriceModifierDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// How it stacks; added to the base price, when absent.
    #[serde(default)]
    pub layer: ModifierLayer,
    /// What it contributes to the price it applies to.
    pub amount: NumberExpr,
    /// When it applies; always, when absent.
    #[serde(default)]
    #[schemars(with = "ConditionExpr", transform = drop_default)]
    pub when: Option<ConditionExpr>,
}

/// Removes the `default` keyword from a field schema.
fn drop_default(schema: &mut schemars::Schema) {
    schema.remove("default");
}

/// Names the kind `good` for references to it.
#[derive(Debug)]
pub struct GoodKind;

impl KindName for GoodKind {
    const NAME: &'static str = KIND_GOOD;
}

/// A good (kind `good`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoodDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// The price a new market sets, in thousandths of gold per unit.
    #[schemars(range(min = 1, max = 1_000_000))]
    pub base_price_permille: u32,
    /// Units a new market holds.
    #[schemars(range(min = 0, max = 1_000_000))]
    pub opening_stock: u32,
}

/// So much of a good.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoodQuantity {
    /// Which good.
    pub good: Ref<GoodKind>,
    /// How much, in thousandths of a unit.
    #[schemars(range(min = 1, max = 1_000_000_000))]
    pub amount_permille: u32,
}

/// Where the workplaces of a recipe stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// In every land province.
    EveryProvince,
    /// In some of them: the recipes that rotate take turns over the provinces
    /// of a market, one each.
    Rotating,
}

/// What a workplace makes of what (kind `recipe`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecipeDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// What a million workers use in a month.
    #[serde(default)]
    #[schemars(length(max = 8))]
    pub inputs: Vec<GoodQuantity>,
    /// What a million workers make in a month.
    #[schemars(length(min = 1, max = 8))]
    pub outputs: Vec<GoodQuantity>,
    /// Where its workplaces stand.
    pub placement: Placement,
    /// Room for workers a province has per point of development, in
    /// thousandths of a thousand workers.
    #[schemars(range(min = 1, max = 10_000_000))]
    pub posts_permille_per_development: u32,
}

/// A group people live in (kind `stratum`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StratumDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// The share of a province's population that is of this stratum, in
    /// thousandths; the shares of all strata add up to a thousand.
    #[schemars(range(min = 0, max = 1000))]
    pub share_permille: u32,
    /// Gold a million of its people hold at the start, in thousandths.
    #[schemars(range(min = 0, max = 100_000_000))]
    pub opening_wealth_permille: u32,
    /// New gold a million of its people bring into the world when their numbers
    /// grow, in thousandths.
    #[serde(default)]
    #[schemars(range(min = 0, max = 100_000_000))]
    pub minted_wealth_permille: u32,
    /// What a million of its people ask for in a month.
    #[schemars(length(max = 16))]
    pub needs: Vec<GoodQuantity>,
}

/// The kinds of the sandbox, in the order their definitions are numbered.
///
/// # Errors
///
/// Fails if a schema does not compile (a bug in this file).
pub fn kinds() -> Result<KindRegistry, Box<dyn std::error::Error + Send + Sync>> {
    let kinds = KindRegistry::new()
        .register::<CountryDef>(KIND_COUNTRY)?
        .register::<ModifierDef>(KIND_MODIFIER)?
        .register::<PriceModifierDef>(KIND_PRICE_MODIFIER)?
        .register::<EventContent>(KIND_EVENT)?
        .register::<RecurringContent>(KIND_RECURRING)?
        .register::<GoodDef>(KIND_GOOD)?
        .register::<RecipeDef>(KIND_RECIPE)?
        .register::<StratumDef>(KIND_STRATUM)?;
    Ok(register_profiles(kinds, &VOCABULARY)?)
}

/// The refusal of `pointer` of the definition `id` of `kind`.
fn foreign_scope(
    kind: &'static str,
    id: &str,
    pointer: &str,
    reason: Option<&dyn std::fmt::Display>,
) -> ContentSetupError {
    ContentSetupError::ForeignScope {
        kind,
        id: id.to_owned(),
        pointer: pointer.to_owned(),
        reason: reason.map_or_else(String::new, |reason| format!(" ({reason})")),
    }
}

/// Compiles the effect list, trigger and scope of one event or recurring action
/// against `actor_only`, the rule schema without the scopes of the AI.
struct ActorOnly<'a> {
    schema: &'a Schema,
    kind: &'static str,
    id: &'a str,
}

impl ActorOnly<'_> {
    fn scope(&self, scope: &str) -> Result<(), ContentSetupError> {
        match self.schema.scope_index(scope) {
            Some(_) => Ok(()),
            None => Err(foreign_scope(self.kind, self.id, "/scope", None)),
        }
    }

    fn effects(&self, list: &EffectList, pointer: &str) -> Result<(), ContentSetupError> {
        compile_effects(&list.to_specs(), self.schema)
            .map(drop)
            .map_err(|error| foreign_scope(self.kind, self.id, pointer, Some(&error)))
    }

    fn trigger(
        &self,
        trigger: Option<&TriggerDef>,
        pointer: &str,
    ) -> Result<(), ContentSetupError> {
        let Some(trigger) = trigger else {
            return Ok(());
        };
        compile_trigger(&trigger.to_spec(), self.schema)
            .map(drop)
            .map_err(|error| foreign_scope(self.kind, self.id, pointer, Some(&error)))
    }
}

/// Refuses a price modifier that reads anything but the columns of its own row
/// that keep their value between two turns ([`PRICE_READS`]): the explanation
/// of a price works it out again, at any tick.
fn check_price(definition: &Definition, scope: Option<usize>) -> Result<(), ContentSetupError> {
    for pointer in definition.compiled_pointers() {
        let Some(program) = definition.expr(pointer) else {
            continue;
        };
        let refused = |reason: String| ContentSetupError::PriceRead {
            id: definition.id().to_owned(),
            pointer: pointer.to_owned(),
            reason,
        };
        if program
            .scopes_used()
            .into_iter()
            .any(|used| Some(used) != scope)
        {
            return Err(refused(format!(
                "is of a price and may read `{PRICE_SCOPE}` only"
            )));
        }
        if let Some(column) = program
            .read_set()
            .iter()
            .find(|column| column.table != "market_good" || !PRICE_READS.contains(&column.column))
        {
            return Err(refused(format!(
                "reads `{column}`; a price may read {} of its own `{PRICE_SCOPE}` row",
                PRICE_READS.join(", ")
            )));
        }
        if program.uses_clock() || !program.event_ids().is_empty() {
            return Err(refused(
                "is of a price and may read neither the date nor the events".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Refuses whatever of a modifier, event or recurring action names another scope
/// than `actor`: the schema knows the scopes of the AI profiles too, and an
/// unbound one would silently read as zero and drop what is written to it.
fn check_actor_only(db: &ContentDb) -> Result<(), ContentSetupError> {
    let schema = actor_schema()?;
    let actor_scope = schema.scope_index("actor");
    // The number expressions: the compiled programs say what they read.
    for kind in [KIND_MODIFIER, KIND_EVENT, KIND_RECURRING] {
        let Some(definitions) = db.kind(kind) else {
            continue;
        };
        for definition in definitions.iter() {
            for pointer in definition.compiled_pointers() {
                let foreign = definition.expr(pointer).is_some_and(|program| {
                    program
                        .scopes_used()
                        .into_iter()
                        .any(|scope| Some(scope) != actor_scope)
                });
                if foreign {
                    return Err(foreign_scope(kind, definition.id(), pointer, None));
                }
            }
        }
    }
    // Effects and triggers say nothing of their scopes once compiled: they are
    // compiled again without the others.
    let parse_error = |kind, id: &str| {
        let id = id.to_owned();
        move |source| ContentSetupError::Parse { kind, id, source }
    };
    if let Some(events) = db.kind(KIND_EVENT) {
        for definition in events.iter() {
            let id = definition.id();
            let event: EventContent = definition.parse().map_err(parse_error(KIND_EVENT, id))?;
            let check = ActorOnly {
                schema: &schema,
                kind: KIND_EVENT,
                id,
            };
            check.scope(&event.scope)?;
            check.trigger(event.trigger.as_ref(), "/trigger")?;
            check.effects(&event.immediate, "/immediate")?;
            for (index, option) in event.options.iter().enumerate() {
                check.trigger(
                    option.trigger.as_ref(),
                    &format!("/options/{index}/trigger"),
                )?;
                check.effects(&option.effects, &format!("/options/{index}/effects"))?;
            }
        }
    }
    if let Some(actions) = db.kind(KIND_RECURRING) {
        for definition in actions.iter() {
            let id = definition.id();
            let action: RecurringContent = definition
                .parse()
                .map_err(parse_error(KIND_RECURRING, id))?;
            let check = ActorOnly {
                schema: &schema,
                kind: KIND_RECURRING,
                id,
            };
            check.scope(&action.scope)?;
            check.trigger(action.trigger.as_ref(), "/trigger")?;
            check.effects(&action.effects, "/effects")?;
        }
    }
    Ok(())
}

/// The tables and scopes expressions are checked against (`actor` is a
/// country; `rival`, `site` and `sense` are for AI profiles), the columns
/// content may write and the modifier keys.
///
/// # Errors
///
/// Fails if the tables do not form a valid schema (a bug in this file).
pub fn rules_schema() -> Result<Schema, RulesSchemaError> {
    opened(
        Schema::new(&[
            ProvinceTable::table_meta(),
            CountryTable::table_meta(),
            SenseTable::table_meta(),
            MarketTable::table_meta(),
            MarketGoodTable::table_meta(),
        ])?
        .with_scope("actor", "country")?
        .with_scope("rival", "country")?
        .with_scope("site", "province")?
        .with_scope("sense", "sense")?
        .with_scope(PRICE_SCOPE, "market_good")?,
    )?
    .modifier_key(ModifierKeyDecl {
        name: "price",
        target: "market_good",
        stacking: Stacking::capped(Fx::from_ratio(1, 100), Fx::from_int(10_000)),
    })
}

/// The rule schema of everything but the AI profiles: `actor` alone.
fn actor_schema() -> Result<Schema, RulesSchemaError> {
    opened(
        Schema::new(&[ProvinceTable::table_meta(), CountryTable::table_meta()])?
            .with_scope("actor", "country")?,
    )
}

/// `schema` with the columns content may write and the modifier keys.
fn opened(schema: Schema) -> Result<Schema, RulesSchemaError> {
    schema
        .writable::<CountryTable>(&["treasury", "tax_rate", "stability"])?
        .writable::<ProvinceTable>(&["development", "population"])?
        .modifier_key(ModifierKeyDecl {
            name: "tax_efficiency",
            target: "country",
            stacking: Stacking::capped(Fx::from_ratio(-5, 10), Fx::from_ratio(5, 10)),
        })?
        .modifier_key(ModifierKeyDecl {
            name: "construction_speed",
            target: "country",
            stacking: Stacking::capped(Fx::from_ratio(25, 100), Fx::from_int(2)),
        })
}

/// A content compiler for the sandbox.
///
/// # Errors
///
/// Fails if the kinds or the rule schema cannot be built.
pub fn compiler() -> Result<ContentCompiler, Box<dyn std::error::Error + Send + Sync>> {
    Ok(ContentCompiler::new(kinds()?, rules_schema()?)?.with_events(EventKinds::default())?)
}

/// Why content that passed validation cannot drive the simulation.
#[derive(Debug, thiserror::Error)]
pub enum ContentSetupError {
    /// A definition does not parse as its type (the schema and the type disagree).
    #[error("{kind} `{id}` does not parse: {source}")]
    Parse {
        /// Kind of the definition.
        kind: &'static str,
        /// Its id.
        id: String,
        /// The parse error.
        source: serde_json::Error,
    },
    /// A compiled program the definition must have is missing.
    #[error("{kind} `{id}` has no compiled `{pointer}`")]
    MissingProgram {
        /// Kind of the definition.
        kind: &'static str,
        /// Its id.
        id: String,
        /// Where the program should be.
        pointer: &'static str,
    },
    /// A modifier could not be built.
    #[error("modifier `{id}`: {source}")]
    Modifier {
        /// The modifier.
        id: String,
        /// Why.
        source: parva_rules::ModifierError,
    },
    /// Something outside the AI profiles names a scope nothing is bound to where
    /// it is worked out.
    #[error("{kind} `{id}`: `{pointer}` may read `actor` only{reason}")]
    ForeignScope {
        /// The content kind.
        kind: &'static str,
        /// The definition.
        id: String,
        /// Where in the definition it is.
        pointer: String,
        /// What the rules said without the other scopes, after a separator;
        /// empty when the pointer says it all.
        reason: String,
    },
    /// A price reads something that does not keep its value.
    #[error("price_modifier `{id}`: `{pointer}` {reason}")]
    PriceRead {
        /// The price modifier.
        id: String,
        /// Where in the definition it is.
        pointer: String,
        /// What it may not read.
        reason: String,
    },
    /// An amount or a list of goods is not one the primitives take.
    #[error("the economy of the content: {0}")]
    Primitive(#[from] parva_econ::Error),
    /// The baked map does not decode (a bug in the game).
    #[error(transparent)]
    Map(#[from] MapError),
    /// The content has no kind the simulation needs (the content is not the sandbox's).
    #[error("the content has no `{0}` kind")]
    MissingKind(&'static str),
    /// The goods, recipes or strata cannot make an economy.
    #[error("{kind} `{id}`: {reason}")]
    Economy {
        /// The content kind.
        kind: &'static str,
        /// The definition.
        id: String,
        /// What is wrong.
        reason: String,
    },
    /// The events could not be made a runtime (a bug in this module).
    #[error("the events cannot run: {0}")]
    Events(#[from] RuntimeError),
    /// The rule schema could not be built (a bug in this module).
    #[error("the rule schema is invalid: {0}")]
    Schema(#[from] RulesSchemaError),
}

impl ContentSetupError {
    /// The kind and id of the definition the problem is in, when it is in one.
    pub fn definition(&self) -> Option<(&'static str, &str)> {
        match self {
            ContentSetupError::Parse { kind, id, .. }
            | ContentSetupError::MissingProgram { kind, id, .. }
            | ContentSetupError::ForeignScope { kind, id, .. }
            | ContentSetupError::Economy { kind, id, .. } => Some((kind, id)),
            ContentSetupError::PriceRead { id, .. } => Some((KIND_PRICE_MODIFIER, id)),
            ContentSetupError::Modifier { id, .. } => Some((KIND_MODIFIER, id)),
            ContentSetupError::MissingKind(_)
            | ContentSetupError::Events(_)
            | ContentSetupError::Schema(_)
            | ContentSetupError::Primitive(_)
            | ContentSetupError::Map(_) => None,
        }
    }
}

/// What the systems need of the content, ready to use.
#[derive(Debug)]
pub struct Runtime {
    /// Modifiers of every country and of every price.
    pub modifiers: ModifierSet,
    /// The rule schema, which holds the caps of the modifier keys.
    pub schema: Schema,
    /// Index of the `actor` scope in the rule schema.
    pub actor_scope: usize,
    /// Index of the `market_good` scope in the rule schema.
    pub price_scope: usize,
    /// The goods, recipes and strata of the content, compiled.
    pub economy: Economy,
    /// The id of every price modifier, by its dense index: the
    /// [`ModifierSource::id`] of its contributions.
    pub price_modifier_ids: Vec<String>,
    /// The dense index of the AI profile of every country, by its tag.
    profiles: BTreeMap<u32, u32>,
    /// Fingerprint of the content it was compiled from.
    fingerprint: [u8; 32],
}

impl Resource for Runtime {
    const NAME: &'static str = "sandbox.content";

    fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

impl Runtime {
    /// The dense index of the AI profile of the country tagged `tag`.
    pub fn profile_of(&self, tag: u32) -> Option<u32> {
        self.profiles.get(&tag).copied()
    }

    /// Compiles what the systems need out of `db`.
    ///
    /// # Errors
    ///
    /// Fails when a definition does not parse or a program is missing.
    pub fn build(db: &ContentDb) -> Result<Runtime, ContentSetupError> {
        let schema = rules_schema()?;
        let actor_scope = schema
            .scope_index("actor")
            .ok_or(ContentSetupError::MissingKind(KIND_COUNTRY))?;
        let countries = db
            .kind(KIND_COUNTRY)
            .ok_or(ContentSetupError::MissingKind(KIND_COUNTRY))?;
        let country_count = u32::try_from(countries.len()).unwrap_or(u32::MAX);
        check_actor_only(db)?;
        if let Some(kind) = db.kind(KIND_PRICE_MODIFIER) {
            let scope = schema.scope_index(PRICE_SCOPE);
            for definition in kind.iter() {
                check_price(definition, scope)?;
            }
        }
        let price_scope = schema
            .scope_index(PRICE_SCOPE)
            .ok_or(ContentSetupError::MissingKind(KIND_GOOD))?;
        // The economy is made when a world is set up: what keeps it from being
        // made is said here, with everything else.
        let economy = Economy::compile(&Definitions::read(db)?)?;
        // The rows of `market_good`: the goods of every market of the map.
        let good_rows =
            u32::try_from(markets::count()? * economy.base_prices.len()).unwrap_or(u32::MAX);

        let mut modifiers = ModifierSet::new();
        if let Some(kind) = db.kind(KIND_MODIFIER) {
            for (index, definition) in kind.iter().enumerate() {
                let parsed: ModifierDef = parse(definition, KIND_MODIFIER)?;
                let source = ModifierSource {
                    kind: SOURCE_CONTENT_MODIFIER,
                    id: u32::try_from(index).unwrap_or(u32::MAX),
                };
                let modifier = modifier_of(definition, source, parsed.layer, &parsed.when)?;
                for row in 0..country_count {
                    modifiers.add(
                        ModifierTarget {
                            table: "country",
                            row,
                        },
                        parsed.key.key(),
                        modifier.clone(),
                    );
                }
            }
        }
        let mut price_modifier_ids = Vec::new();
        if let Some(kind) = db.kind(KIND_PRICE_MODIFIER) {
            for (index, definition) in kind.iter().enumerate() {
                price_modifier_ids.push(definition.id().to_owned());
                let parsed: PriceModifierDef = parse(definition, KIND_PRICE_MODIFIER)?;
                let source = ModifierSource {
                    kind: SOURCE_PRICE_MODIFIER,
                    id: u32::try_from(index).unwrap_or(u32::MAX),
                };
                let modifier = modifier_of(definition, source, parsed.layer, &parsed.when)?;
                for row in 0..good_rows {
                    modifiers.add(
                        ModifierTarget {
                            table: "market_good",
                            row,
                        },
                        PRICE,
                        modifier.clone(),
                    );
                }
            }
        }

        // The compiler has resolved the reference; a country whose id is no tag
        // is reported when it is set up.
        let profiles = countries
            .iter()
            .filter_map(|definition| {
                let tag = pack_tag(definition.id())?;
                Some((tag, definition.reference("/profile")?.index))
            })
            .collect();

        Ok(Runtime {
            modifiers,
            schema,
            actor_scope,
            price_scope,
            economy,
            price_modifier_ids,
            profiles,
            fingerprint: *db.fingerprint().as_bytes(),
        })
    }
}

/// `definition` of `kind`, parsed.
fn parse<T: serde::de::DeserializeOwned>(
    definition: &Definition,
    kind: &'static str,
) -> Result<T, ContentSetupError> {
    definition
        .parse()
        .map_err(|source| ContentSetupError::Parse {
            kind,
            id: definition.id().to_owned(),
            source,
        })
}

/// The modifier a definition with an `amount` and an optional `when` describes.
fn modifier_of(
    definition: &Definition,
    source: ModifierSource,
    layer: ModifierLayer,
    when: &Option<ConditionExpr>,
) -> Result<Modifier, ContentSetupError> {
    let kind = if source.kind == SOURCE_PRICE_MODIFIER {
        KIND_PRICE_MODIFIER
    } else {
        KIND_MODIFIER
    };
    let program = |pointer: &'static str| {
        definition
            .expr(pointer)
            .cloned()
            .ok_or_else(|| ContentSetupError::MissingProgram {
                kind,
                id: definition.id().to_owned(),
                pointer,
            })
    };
    let failed = |source| ContentSetupError::Modifier {
        id: definition.id().to_owned(),
        source,
    };
    let mut modifier = Modifier::computed(source, program("/amount")?)
        .map_err(failed)?
        .in_layer(layer.layer());
    if when.is_some() {
        modifier = modifier.when(program("/when")?).map_err(failed)?;
    }
    Ok(modifier)
}

/// The events of `db` as the engine's runtime, bound to the sandbox's tables.
///
/// # Errors
///
/// Fails when `db` was not compiled by [`compiler`].
pub fn event_runtime(db: &ContentDb) -> Result<EventRuntime, ContentSetupError> {
    let set = db
        .events()
        .cloned()
        .ok_or(ContentSetupError::MissingKind(KIND_EVENT))?;
    let config = EventConfig {
        content_kind: KIND_EVENT,
        extra_read_tables: vec!["country", "province"],
        ..EventConfig::default()
    };
    Ok(EventRuntime::new(
        set,
        events::binding(),
        config,
        *db.fingerprint().as_bytes(),
    )?)
}

/// Applies the writes an effect list planned, clamping what a rule could push out
/// of its range.
///
/// The treasury and the population are balances: they change only by a posting,
/// which the handlers that run effects have no access to make. So a write of one
/// of them is published as an event ([`events::EVENT_TREASURY_WRITE`],
/// [`events::EVENT_POPULATION_WRITE`]) whose handler posts it under the reason
/// `event`; it takes effect when the event queue is next drained.
///
/// # Errors
///
/// Fails when a write names a column content may not write (the rule schema
/// refuses such content when it is compiled, so this signals a bug).
pub fn apply_writes(ctx: &mut ApplyCtx<'_>, writes: &[PlannedWrite]) -> Result<(), SystemError> {
    for write in writes {
        apply_write(ctx, write)?;
    }
    Ok(())
}

fn combine(op: WriteOp, current: Fx, value: Value) -> Fx {
    let value = value.fx();
    match op {
        WriteOp::Set => value,
        WriteOp::Add => current + value,
    }
}

fn apply_write(ctx: &mut ApplyCtx<'_>, write: &PlannedWrite) -> Result<(), SystemError> {
    match (write.column.table, write.column.column) {
        ("country", "treasury") => events::publish_treasury_write(ctx, write),
        ("province", "population") => events::publish_population_write(ctx, write),
        ("country", column @ ("tax_rate" | "stability")) => {
            let id = CountryId::new(write.row, 0);
            let countries = ctx.table_mut::<CountryTable>()?;
            match column {
                "tax_rate" => {
                    if let Some(current) = countries.get_tax_rate(id) {
                        let next = combine(write.op, current, write.value)
                            .max(Fx::ZERO)
                            .min(MAX_TAX_RATE);
                        countries.set_tax_rate(id, next);
                    }
                }
                _ => {
                    if let Some(current) = countries.get_stability(id) {
                        let next = combine(write.op, current, write.value)
                            .max(Fx::ZERO)
                            .min(MAX_STABILITY);
                        countries.set_stability(id, next);
                    }
                }
            }
            Ok(())
        }
        ("province", "development") => {
            let id = ProvinceId::new(write.row, 0);
            let provinces = ctx.table_mut::<ProvinceTable>()?;
            if let Some(current) = provinces.get_development(id) {
                let next = combine(write.op, current, write.value)
                    .max(Fx::ZERO)
                    .min(MAX_DEVELOPMENT);
                provinces.set_development(id, next);
            }
            Ok(())
        }
        _ => Err(SystemError::Failed(format!(
            "content cannot write `{}`",
            write.column
        ))),
    }
}

/// The compiled content of the world `view` looks at.
///
/// # Errors
///
/// Fails when the caller did not declare the [`Runtime`] resource, or the
/// simulation was built without one.
pub fn runtime_of<V: Resources + ?Sized>(view: &V) -> Result<&Runtime, ResourceError> {
    view.resource::<Runtime>()
}

#[cfg(test)]
mod tests {
    use schemars::JsonSchema;
    use schemars::generate::SchemaSettings;
    use serde_json::Value as Json;

    use super::{CountryDef, GoodDef, ModifierDef, PriceModifierDef, RecipeDef, StratumDef};

    fn schema_of<T: JsonSchema>() -> Json {
        SchemaSettings::draft2020_12()
            .into_generator()
            .into_root_schema_for::<T>()
            .to_value()
    }

    /// Whether `schema` admits `null` as a value.
    fn admits_null(schema: &Json) -> bool {
        match schema.get("type") {
            Some(Json::String(name)) => name == "null",
            Some(Json::Array(names)) => names.iter().any(|name| name == "null"),
            _ => true,
        }
    }

    /// Finds every subschema whose `default` is `null` but whose type excludes it.
    fn contradictory_defaults(schema: &Json, path: &str, found: &mut Vec<String>) {
        match schema {
            Json::Object(map) => {
                if map.get("default") == Some(&Json::Null) && !admits_null(schema) {
                    found.push(path.to_owned());
                }
                for (key, value) in map {
                    contradictory_defaults(value, &format!("{path}/{key}"), found);
                }
            }
            Json::Array(items) => {
                for (index, value) in items.iter().enumerate() {
                    contradictory_defaults(value, &format!("{path}/{index}"), found);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn no_schema_defaults_null_for_a_type_that_excludes_null() {
        let mut found = Vec::new();
        contradictory_defaults(&schema_of::<CountryDef>(), "country", &mut found);
        contradictory_defaults(&schema_of::<ModifierDef>(), "modifier", &mut found);
        contradictory_defaults(
            &schema_of::<PriceModifierDef>(),
            "price_modifier",
            &mut found,
        );
        contradictory_defaults(&schema_of::<GoodDef>(), "good", &mut found);
        contradictory_defaults(&schema_of::<RecipeDef>(), "recipe", &mut found);
        contradictory_defaults(&schema_of::<StratumDef>(), "stratum", &mut found);
        assert!(
            found.is_empty(),
            "null default on a non-null type: {found:?}"
        );
    }

    #[test]
    fn an_optional_modifier_condition_stays_optional_and_never_null() {
        let schema = schema_of::<ModifierDef>();
        let required = schema["required"].as_array().expect("required list");
        assert!(!required.iter().any(|name| name == "when"));
        assert_eq!(schema["properties"]["when"]["type"], "string");
        let parsed: ModifierDef =
            serde_json::from_str(r#"{"name": "modifier.a.name", "amount": "1"}"#)
                .expect("a modifier without `when` parses");
        assert!(parsed.when.is_none());
        assert_eq!(parsed.key, super::ModifierKeyName::TaxEfficiency);
        assert_eq!(parsed.layer, super::ModifierLayer::Flat);
    }
}
