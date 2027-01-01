//! The content of the stress world: one `tuning` definition that says how hard the loads
//! push, and the `ai_profile` definitions of the `ai` load. How many rows there are is not
//! content; it is the profile.
//!
//! The price rule of the `economy` load is not content: it is compiled from the expressions
//! here, so that the content and its fingerprint are those of a world without the load.

use parva_ai::{Profiles, register_profiles};
use parva_cli::BoxError;
use parva_content::{ContentCompiler, ContentDb, KindRegistry};
use parva_det::Fx;
use parva_rules::{
    Layer, Modifier, ModifierKey, ModifierKeyDecl, ModifierSet, ModifierSource, ModifierTarget,
    Schema, Stacking, compile, compile_condition,
};
use parva_sim::{Reflect, Resource};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::ai::{SenseTable, VOCABULARY};
use crate::tables::{
    ActorTable, ArmyTable, CohortTable, MarketGoodTable, MarketTable, ProvinceTable,
};

/// The kind of tuning definitions.
pub const KIND_TUNING: &str = "tuning";
/// The id of the one tuning definition a world reads.
pub const TUNING_ID: &str = "default";

/// A tuning definition (kind `tuning`).
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TuningDef {
    /// Provinces the `scatter` load writes each day, in thousandths of all provinces.
    #[schemars(range(min = 0, max = 1000))]
    pub scatter_permille: u32,
    /// Days between two steps of an army.
    #[schemars(range(min = 1, max = 365))]
    pub march_period_days: u32,
    /// Longest delay of a queued event, in days.
    #[schemars(range(min = 1, max = 3650))]
    pub pulse_horizon_days: u32,
    /// Route queries of the `paths` load each day.
    #[schemars(range(min = 0, max = 1000))]
    pub route_queries_per_day: u32,
    /// Memory the cached route trees may take, in MiB.
    #[schemars(range(min = 0, max = 4096))]
    pub route_cache_mib: u32,
}

/// The tuning as a resource of the simulation.
#[derive(Debug)]
pub struct Tuning {
    /// The values of the definition.
    pub values: TuningDef,
    /// Fingerprint of the content it was read from.
    fingerprint: [u8; 32],
}

impl Resource for Tuning {
    const NAME: &'static str = "stress.tuning";

    fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

impl Tuning {
    /// Reads the tuning of `db`.
    ///
    /// # Errors
    ///
    /// The content has no `default` tuning, or it does not parse.
    pub fn read(db: &ContentDb) -> Result<Tuning, BoxError> {
        let definition = db
            .kind(KIND_TUNING)
            .and_then(|kind| kind.by_id(TUNING_ID))
            .ok_or_else(|| format!("the content has no `{KIND_TUNING}` named `{TUNING_ID}`"))?;
        Ok(Tuning {
            values: definition.parse()?,
            fingerprint: *db.fingerprint().as_bytes(),
        })
    }
}

/// The compiler of the stress world's content.
///
/// # Errors
///
/// Fails if the schema does not compile (a bug in this crate).
pub fn compiler() -> Result<ContentCompiler, BoxError> {
    let kinds = KindRegistry::new().register::<TuningDef>(KIND_TUNING)?;
    let kinds = register_profiles(kinds, &VOCABULARY)?;
    Ok(ContentCompiler::new(kinds, rules_schema()?)?)
}

/// The tables and scopes the expressions of the content are checked against.
fn rules_schema() -> Result<Schema, BoxError> {
    let schema = Schema::new(&[
        ProvinceTable::table_meta(),
        ActorTable::table_meta(),
        ArmyTable::table_meta(),
        CohortTable::table_meta(),
        SenseTable::table_meta(),
    ])?;
    Ok(schema
        .with_scope("actor", "actor")?
        .with_scope("rival", "actor")?
        .with_scope("site", "province")?
        .with_scope("sense", "sense")?)
}

/// The AI profiles of `content`.
///
/// # Errors
///
/// An expression of a profile reads a scope nothing is bound to where it stands.
pub fn profiles(content: &ContentDb) -> Result<Profiles, BoxError> {
    Ok(Profiles::compile(content, &VOCABULARY, &rules_schema()?)?)
}

/// The modifier key of a price.
pub const PRICE_KEY: ModifierKey = ModifierKey(0);
/// The name of the scope the price expressions read their own row by.
const PRICE_SCOPE: &str = "market_good";

/// The price rule of the `economy` load: the schema its expressions are checked against and
/// the modifiers of the price of every row of `market_good`.
///
/// A price reads only what its own row was offered and asked for.
#[derive(Debug)]
pub struct Prices {
    /// The schema of the price expressions.
    pub schema: Schema,
    /// The contributions of the price of every row.
    pub modifiers: ModifierSet,
    /// The index of the scope bound to the row.
    pub scope: usize,
}

impl Prices {
    /// The rule of `rows` rows of `market_good`: a shortage raises the price by the share of
    /// the demand that is not on offer, and more than twice the demand lowers it.
    ///
    /// # Errors
    ///
    /// An expression does not compile (a bug in this crate).
    pub fn build(rows: u32) -> Result<Prices, BoxError> {
        // The market table is what `market_good.market` points at.
        let schema = Schema::new(&[MarketTable::table_meta(), MarketGoodTable::table_meta()])?
            .with_scope(PRICE_SCOPE, "market_good")?
            .modifier_key(ModifierKeyDecl {
                name: "price",
                target: "market_good",
                stacking: Stacking::capped(Fx::from_ratio(1, 10), Fx::from_int(100)),
            })?;
        let scope = schema
            .scope_index(PRICE_SCOPE)
            .ok_or("the price schema has no scope")?;
        let shortage = compile(
            "market_good.demand / max(market_good.supply, 1) - 1",
            &schema,
        )?;
        let short = compile_condition("market_good.demand > market_good.supply", &schema)?;
        let glutted = compile_condition("market_good.supply > market_good.demand * 2", &schema)?;
        let shortage = Modifier::computed(ModifierSource { kind: 1, id: 0 }, shortage)?
            .in_layer(Layer::Increase)
            .when(short)?;
        let glut = Modifier::fixed(ModifierSource { kind: 1, id: 1 }, Fx::from_ratio(-3, 10))
            .in_layer(Layer::Increase)
            .when(glutted)?;
        let mut modifiers = ModifierSet::new();
        for row in 0..rows {
            let target = ModifierTarget {
                table: "market_good",
                row,
            };
            modifiers.add(target, PRICE_KEY, shortage.clone());
            modifiers.add(target, PRICE_KEY, glut.clone());
        }
        Ok(Prices {
            schema,
            modifiers,
            scope,
        })
    }
}
