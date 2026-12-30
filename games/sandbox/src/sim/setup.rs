//! A new world: the map's provinces, the content's countries and their armies,
//! the economy made of them, the summaries and first frames of what can be known
//! of them, and the empty tables the engine's events and processes and the AI
//! need.

use parva_ai::ProfileError;
use parva_cli::DEFAULT_SCENARIO;
use parva_cli::game::SetupFinding;
use parva_content::{ContentDb, Definition, KindTable};
use parva_det::Fx;
use parva_map::{MapGraph, ProvinceKind};
use parva_sim::ledger::{ApportionError, LedgerError};
use parva_sim::{
    EventHistoryTable, KnowledgeError, PendingChoiceTable, World, WorldError, add_framework_tables,
    ensure_frames,
};

use super::content::{
    ContentSetupError, CountryDef, KIND_COUNTRY, Runtime, event_runtime, rules_schema,
};
use super::econ::tables::MarketGoodTable;
use super::map::{MapError, graph};
use super::systems::summarise_world;
use super::tables::{
    Army, ArmyTable, Country, CountryId, CountryTable, OpinionTable, Province, ProvinceId,
    ProvinceTable,
};
use super::{KIND_IMPASSABLE, KIND_LAND, KIND_WATER, START_STABILITY, ai, econ};

/// Why a world could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// The map is unreadable.
    #[error(transparent)]
    Map(#[from] MapError),
    /// Only the default scenario exists.
    #[error("unknown scenario `{0}` (the sandbox has `{DEFAULT_SCENARIO}`)")]
    UnknownScenario(String),
    /// The content has no countries.
    #[error("the content defines no `{KIND_COUNTRY}` kind")]
    NoCountries,
    /// A country definition does not parse.
    #[error("country `{id}` does not parse: {source}")]
    Parse {
        /// The country.
        id: String,
        /// Why.
        source: serde_json::Error,
    },
    /// A country id cannot be packed into a tag.
    #[error("country id `{0}` is not one to four ASCII letters")]
    BadTag(String),
    /// A capital is not a land province of the map.
    #[error("country `{country}`: `{key}` is not a land province of the map")]
    UnknownCapital {
        /// The country.
        country: String,
        /// The key it names.
        key: String,
    },
    /// A capital is a province another country of the content owns.
    #[error("country `{country}`: `{key}` is a province of country `{owner}`")]
    ForeignCapital {
        /// The country.
        country: String,
        /// The key it names.
        key: String,
        /// The country the key belongs to.
        owner: String,
    },
    /// A table has no room for another row.
    #[error("the {0} table is full")]
    TableFull(&'static str),
    /// The world refused a table.
    #[error(transparent)]
    World(#[from] WorldError),
    /// The frames of an observed table could not be made.
    #[error(transparent)]
    Knowledge(#[from] KnowledgeError),
    /// The content cannot make an economy.
    #[error(transparent)]
    Content(#[from] ContentSetupError),
    /// A world lacks a table the setup fills.
    #[error("the world has no `{0}` table")]
    MissingTable(&'static str),
    /// Something to share out had no share to go by.
    #[error(transparent)]
    Apportion(#[from] ApportionError),
    /// The opening balances could not be booked.
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    /// A row of the markets' goods has no place of its own.
    #[error("a row of `market_good` names no market, or a good its market holds already")]
    StrayMarketGood,
}

/// The tag of a country id: up to four ASCII letters packed big-endian.
pub fn pack_tag(id: &str) -> Option<u32> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 || !bytes.iter().all(u8::is_ascii_lowercase) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0u32, |tag, byte| (tag << 8) | u32::from(*byte)),
    )
}

/// The id a tag stands for.
pub fn unpack_tag(tag: u32) -> String {
    tag.to_be_bytes()
        .iter()
        .skip_while(|byte| **byte == 0)
        .map(|byte| char::from(*byte))
        .collect()
}

/// A country definition that fits the map.
struct ResolvedCountry {
    def: CountryDef,
    tag: u32,
    capital: ProvinceId,
}

/// Parses a country definition and ties it to the map: its tag, and its capital,
/// which must be a land province of the map that no other country of the content
/// owns (a province belongs to the country whose id its key starts with).
fn resolve_country(
    graph: &MapGraph,
    countries: &KindTable,
    definition: &Definition,
) -> Result<ResolvedCountry, SetupError> {
    let id = definition.id();
    let def: CountryDef = definition.parse().map_err(|source| SetupError::Parse {
        id: id.to_owned(),
        source,
    })?;
    let tag = pack_tag(id).ok_or_else(|| SetupError::BadTag(id.to_owned()))?;
    let (row, info) = graph
        .provinces()
        .iter()
        .enumerate()
        .find(|(_, info)| info.key == def.capital && info.kind == ProvinceKind::Land)
        .ok_or_else(|| SetupError::UnknownCapital {
            country: id.to_owned(),
            key: def.capital.clone(),
        })?;
    let prefix = info.key.split('_').next().unwrap_or("");
    if prefix != id && countries.by_id(prefix).is_some() {
        return Err(SetupError::ForeignCapital {
            country: id.to_owned(),
            key: def.capital.clone(),
            owner: prefix.to_owned(),
        });
    }
    let capital = u32::try_from(row)
        .map(|row| ProvinceId::new(row, 0))
        .map_err(|_| SetupError::UnknownCapital {
            country: id.to_owned(),
            key: def.capital.clone(),
        })?;
    Ok(ResolvedCountry { def, tag, capital })
}

/// Everything about `content` that keeps it from starting a game, found without
/// building the world: the content the systems cannot run on (a definition that
/// does not parse) and every country that does not fit the map. `validate`
/// reports these; `run` would stop at the first of them.
pub fn check_content(content: &ContentDb) -> Vec<SetupFinding> {
    let mut findings = Vec::new();
    if let Err(error) = Runtime::build(content).and_then(|_| event_runtime(content).map(drop)) {
        let at = error
            .definition()
            .and_then(|(kind, id)| content.kind(kind)?.by_id(id)?.origin().cloned());
        findings.push(SetupFinding::new(error.to_string()).at(at));
    }
    findings.extend(check_profiles(content));
    let Some(countries) = content.kind(KIND_COUNTRY) else {
        findings.push(SetupFinding::new(SetupError::NoCountries.to_string()));
        return findings;
    };
    let graph = match graph() {
        Ok(graph) => graph,
        Err(error) => {
            findings.push(SetupFinding::new(error.to_string()));
            return findings;
        }
    };
    for definition in countries.iter() {
        if let Err(error) = resolve_country(graph, countries, definition) {
            let finding = SetupFinding::new(error.to_string()).at(definition.origin().cloned());
            findings.push(match error {
                SetupError::UnknownCapital { .. } | SetupError::ForeignCapital { .. } => finding
                    .with_help(
                        "name a land province of the map whose key starts with the country's id",
                    ),
                SetupError::BadTag(_) => {
                    finding.with_help("a country id is one to four lowercase ASCII letters")
                }
                _ => finding,
            });
        }
    }
    findings
}

/// What keeps the AI profiles of `content` from being used: an expression that
/// reads a scope nothing is bound to where it stands, each at its definition.
fn check_profiles(content: &ContentDb) -> Vec<SetupFinding> {
    let schema = match rules_schema() {
        Ok(schema) => schema,
        Err(error) => return vec![SetupFinding::new(error.to_string())],
    };
    match parva_ai::Profiles::compile(content, &ai::VOCABULARY, &schema) {
        Ok(_) => Vec::new(),
        Err(ProfileError::Definitions(errors)) => errors
            .into_iter()
            .map(|error| {
                let message = format!("ai_profile `{}`: {}", error.id, error.message);
                SetupFinding::new(message).at(error.location)
            })
            .collect(),
        Err(error) => vec![SetupFinding::new(error.to_string())],
    }
}

/// Builds the world of a new game of `scenario` from `content`.
///
/// # Errors
///
/// Fails when the scenario is unknown or the content does not fit the map.
pub fn build_world(content: &ContentDb, scenario: &str) -> Result<World, SetupError> {
    if scenario != DEFAULT_SCENARIO {
        return Err(SetupError::UnknownScenario(scenario.to_owned()));
    }
    let graph = graph()?;

    // One province row per map province, in the graph's order.
    let mut provinces = ProvinceTable::new();
    for info in graph.provinces() {
        let land = info.kind == ProvinceKind::Land;
        let kind = match info.kind {
            ProvinceKind::Land => KIND_LAND,
            ProvinceKind::Water => KIND_WATER,
            ProvinceKind::Impassable => KIND_IMPASSABLE,
        };
        let size = i64::from(info.pixel_count);
        provinces
            .insert(Province {
                owner: CountryId::NONE,
                kind,
                development: if land {
                    Fx::from_int(2 + (size / 300).min(8))
                } else {
                    Fx::ZERO
                },
                population: if land {
                    Fx::from_int(size.saturating_mul(2))
                } else {
                    Fx::ZERO
                },
                besieger: CountryId::NONE,
                siege_days: 0,
                garrison_strength: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("province"))?;
    }

    let definitions = content.kind(KIND_COUNTRY).ok_or(SetupError::NoCountries)?;
    let mut countries = CountryTable::new();
    let mut armies = ArmyTable::new();
    for definition in definitions.iter() {
        let id = definition.id();
        let ResolvedCountry { def, tag, capital } =
            resolve_country(graph, definitions, definition)?;
        let country = countries
            .insert(Country {
                tag,
                capital,
                treasury: Fx::from_int(def.treasury),
                tax_rate: Fx::from_ratio(i64::from(def.tax_permille), 1000),
                stability: START_STABILITY,
                ai: def.ai,
                at_war: false,
                enemy: CountryId::NONE,
                truce_until: 0,
                army_strength: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("country"))?;

        // A country owns the land provinces whose key starts with its tag, and its capital.
        for (row, info) in graph.provinces().iter().enumerate() {
            let prefix = info.key.split('_').next().unwrap_or("");
            if info.kind == ProvinceKind::Land
                && prefix == id
                && let Ok(row) = u32::try_from(row)
            {
                provinces.set_owner(ProvinceId::new(row, 0), country);
            }
        }
        provinces.set_owner(capital, country);

        for _ in 0..def.armies {
            armies
                .insert(Army {
                    owner: country,
                    location: capital,
                    next_stop: ProvinceId::NONE,
                    destination: ProvinceId::NONE,
                    leg_days: 0,
                    strength: Fx::from_int(i64::from(def.army_strength)),
                })
                .ok_or(SetupError::TableFull("army"))?;
        }
    }

    let mut world = World::new();
    world.insert(provinces)?;
    world.insert(countries)?;
    world.insert(armies)?;
    world.insert(OpinionTable::new())?;
    world.insert(EventHistoryTable::new())?;
    world.insert(PendingChoiceTable::new())?;
    add_framework_tables(&mut world)?;
    econ::add_tables(&mut world)?;
    econ::setup::populate(&mut world, &econ::setup::Definitions::read(content)?)?;
    summarise_world(&mut world);
    ensure_frames::<ProvinceTable>(&mut world)?;
    ensure_frames::<CountryTable>(&mut world)?;
    ensure_frames::<MarketGoodTable>(&mut world)?;
    parva_ai::add_tables(&mut world)?;
    Ok(world)
}
