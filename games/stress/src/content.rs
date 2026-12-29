//! The content of the stress world: one `tuning` definition that says how hard the loads
//! push, and the `ai_profile` definitions of the `ai` load. How many rows there are is not
//! content; it is the profile.

use parva_ai::{Profiles, register_profiles};
use parva_cli::BoxError;
use parva_content::{ContentCompiler, ContentDb, KindRegistry};
use parva_rules::Schema;
use parva_sim::{Reflect, Resource};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::ai::{SenseTable, VOCABULARY};
use crate::tables::{ActorTable, ArmyTable, CohortTable, ProvinceTable};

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
