//! A new world: the map's provinces, the content's countries and their armies.

use parva_cli::DEFAULT_SCENARIO;
use parva_content::ContentDb;
use parva_det::Fx;
use parva_map::ProvinceKind;
use parva_sim::{World, WorldError};

use super::content::{CountryDef, KIND_COUNTRY};
use super::map::{MapError, graph};
use super::tables::{
    Army, ArmyTable, Country, CountryId, CountryTable, Province, ProvinceId, ProvinceTable, Setup,
    SetupTable,
};
use super::{KIND_IMPASSABLE, KIND_LAND, KIND_WATER, START_STABILITY};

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
    /// A table has no room for another row.
    #[error("the {0} table is full")]
    TableFull(&'static str),
    /// The world refused a table.
    #[error(transparent)]
    World(#[from] WorldError),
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

/// Builds the world of a new game of `scenario` from `content`, tied to the
/// runtime registered under `content_key`.
///
/// # Errors
///
/// Fails when the scenario is unknown or the content does not fit the map.
pub fn build_world(
    content: &ContentDb,
    content_key: u64,
    scenario: &str,
) -> Result<World, SetupError> {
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
            })
            .ok_or(SetupError::TableFull("province"))?;
    }

    let definitions = content.kind(KIND_COUNTRY).ok_or(SetupError::NoCountries)?;
    let mut countries = CountryTable::new();
    let mut armies = ArmyTable::new();
    for definition in definitions.iter() {
        let id = definition.id();
        let def: CountryDef = definition.parse().map_err(|source| SetupError::Parse {
            id: id.to_owned(),
            source,
        })?;
        let tag = pack_tag(id).ok_or_else(|| SetupError::BadTag(id.to_owned()))?;
        let capital = graph
            .provinces()
            .iter()
            .position(|info| info.key == def.capital && info.kind == ProvinceKind::Land)
            .and_then(|row| u32::try_from(row).ok())
            .map(|row| ProvinceId::new(row, 0))
            .ok_or_else(|| SetupError::UnknownCapital {
                country: id.to_owned(),
                key: def.capital.clone(),
            })?;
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

    let mut setup = SetupTable::new();
    setup
        .insert(Setup { content_key })
        .ok_or(SetupError::TableFull("setup"))?;

    let mut world = World::new();
    world.insert(setup)?;
    world.insert(provinces)?;
    world.insert(countries)?;
    world.insert(armies)?;
    Ok(world)
}
