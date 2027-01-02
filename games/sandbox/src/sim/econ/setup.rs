//! What the economy starts with: the content's goods, recipes and strata, and
//! the markets, cohorts and workplaces made of them and of the provinces, for a
//! new game and for a save of before the economy.

use std::collections::{BTreeMap, BTreeSet};

use parva_content::{ContentDb, Definition};
use parva_det::Fx;
use parva_sim::ledger::apportion;
use parva_sim::{Table, World};

use super::tables::{
    Cohort, CohortTable, Market, MarketGood, MarketGoodTable, MarketId, MarketTable, Workplace,
    WorkplaceTable,
};
use super::{HEADS_PER_LOT, books, markets, tables::MarketGoodFrameTable};
use crate::sim::content::{
    ContentSetupError, GoodDef, GoodQuantity, KIND_GOOD, KIND_RECIPE, KIND_STRATUM, Placement,
    RecipeDef, StratumDef,
};
use crate::sim::map::baked_map;
use crate::sim::setup::SetupError;
use crate::sim::tables::{ProvinceId, ProvinceTable};

/// The most goods the content may define.
pub const MAX_GOODS: usize = 64;
/// The most recipes the content may define.
pub const MAX_RECIPES: usize = 32;
/// The most strata the content may define.
pub const MAX_STRATA: usize = 8;
/// What the shares of the strata add up to, in thousandths.
const WHOLE_PERMILLE: u32 = 1000;

/// A good as a new market starts with it.
#[derive(Clone, Copy, Debug)]
pub struct GoodStart {
    /// The base price: what a new market sets and what the price rule starts
    /// from.
    pub price: Fx,
    /// Units a new market holds.
    pub stock: Fx,
}

/// A recipe: what a lot of workers uses and makes in a month, and where its
/// workplaces stand.
#[derive(Clone, Debug)]
pub struct RecipeStart {
    /// Where its workplaces stand.
    pub placement: Placement,
    /// Room for workers per point of development, in thousands.
    pub posts_per_development: Fx,
    /// Used, as `(good index, units)`.
    pub inputs: Vec<(u32, Fx)>,
    /// Made, as `(good index, units)`.
    pub outputs: Vec<(u32, Fx)>,
}

/// A stratum: what its people are and ask for.
#[derive(Clone, Debug)]
pub struct StratumStart {
    /// Its share of a province's population.
    pub share: Fx,
    /// Gold a lot of its people hold at the start.
    pub wealth: Fx,
    /// New gold a lot of its people bring into the world when a cohort grows.
    pub minted: Fx,
    /// What a lot of its people ask for in a month, as `(good index, units)`.
    pub needs: Vec<(u32, Fx)>,
}

/// The goods, recipes and strata of the content, each by its content index.
#[derive(Debug)]
pub struct Definitions {
    goods: Vec<GoodStart>,
    recipes: Vec<RecipeStart>,
    strata: Vec<StratumStart>,
}

fn permille(value: u32) -> Fx {
    Fx::from_ratio(i64::from(value), i64::from(WHOLE_PERMILLE))
}

/// The definitions of `kind`, parsed, in content order.
fn parsed<'a, T: serde::de::DeserializeOwned>(
    db: &'a ContentDb,
    kind: &'static str,
    most: usize,
) -> Result<Vec<(&'a Definition, T)>, ContentSetupError> {
    let table = db.kind(kind).ok_or(ContentSetupError::MissingKind(kind))?;
    let mut found = Vec::with_capacity(table.len());
    for definition in table.iter() {
        let id = definition.id().to_owned();
        if found.len() == most {
            return Err(ContentSetupError::Economy {
                kind,
                id,
                reason: format!("the content may define {most} of this kind at most"),
            });
        }
        let value = definition
            .parse()
            .map_err(|source| ContentSetupError::Parse { kind, id, source })?;
        found.push((definition, value));
    }
    Ok(found)
}

/// The goods a definition lists under `field`, by their content index; each
/// good may be named once.
fn quantities(
    definition: &Definition,
    kind: &'static str,
    field: &str,
    listed: &[GoodQuantity],
) -> Result<Vec<(u32, Fx)>, ContentSetupError> {
    let refused = |reason: String| ContentSetupError::Economy {
        kind,
        id: definition.id().to_owned(),
        reason,
    };
    let mut found: Vec<(u32, Fx)> = Vec::with_capacity(listed.len());
    for (at, quantity) in listed.iter().enumerate() {
        let good = definition
            .reference(&format!("/{field}/{at}/good"))
            .ok_or_else(|| refused(format!("`{field}` {at} names no good")))?
            .index;
        if found.iter().any(|(other, _)| *other == good) {
            return Err(refused(format!("`{field}` names a good twice")));
        }
        found.push((good, permille(quantity.amount_permille)));
    }
    Ok(found)
}

impl Definitions {
    /// Reads the economy of `db`.
    ///
    /// # Errors
    ///
    /// A definition that does not parse, more definitions than the sandbox
    /// takes, a list that names a good twice or strata whose shares do not add
    /// up to the whole.
    pub fn read(db: &ContentDb) -> Result<Definitions, ContentSetupError> {
        let goods = parsed::<GoodDef>(db, KIND_GOOD, MAX_GOODS)?;
        let recipes = parsed::<RecipeDef>(db, KIND_RECIPE, MAX_RECIPES)?;
        let strata = parsed::<StratumDef>(db, KIND_STRATUM, MAX_STRATA)?;
        let Some((last, _)) = strata.last() else {
            return Err(ContentSetupError::MissingKind(KIND_STRATUM));
        };
        let total: u64 = strata
            .iter()
            .map(|(_, stratum)| u64::from(stratum.share_permille))
            .sum();
        if total != u64::from(WHOLE_PERMILLE) {
            return Err(ContentSetupError::Economy {
                kind: KIND_STRATUM,
                id: last.id().to_owned(),
                reason: format!(
                    "the `share_permille` of the strata add up to {total}, not {WHOLE_PERMILLE}"
                ),
            });
        }
        let recipes = recipes
            .iter()
            .map(|(definition, recipe)| {
                Ok(RecipeStart {
                    placement: recipe.placement,
                    posts_per_development: permille(recipe.posts_permille_per_development),
                    inputs: quantities(definition, KIND_RECIPE, "inputs", &recipe.inputs)?,
                    outputs: quantities(definition, KIND_RECIPE, "outputs", &recipe.outputs)?,
                })
            })
            .collect::<Result<_, ContentSetupError>>()?;
        let strata = strata
            .iter()
            .map(|(definition, stratum)| {
                Ok(StratumStart {
                    share: permille(stratum.share_permille),
                    wealth: permille(stratum.opening_wealth_permille),
                    minted: permille(stratum.minted_wealth_permille),
                    needs: quantities(definition, KIND_STRATUM, "needs", &stratum.needs)?,
                })
            })
            .collect::<Result<_, ContentSetupError>>()?;
        Ok(Definitions {
            goods: goods
                .iter()
                .map(|(_, good)| GoodStart {
                    price: permille(good.base_price_permille),
                    stock: Fx::from_int(i64::from(good.opening_stock)),
                })
                .collect(),
            recipes,
            strata,
        })
    }

    /// The goods, by content index.
    pub fn goods(&self) -> &[GoodStart] {
        &self.goods
    }

    /// The recipes, by content index.
    pub fn recipes(&self) -> &[RecipeStart] {
        &self.recipes
    }

    /// The strata, by content index.
    pub fn strata(&self) -> &[StratumStart] {
        &self.strata
    }
}

/// A province as the setup reads it.
struct Home {
    row: u32,
    population: Fx,
    development: Fx,
}

/// The provinces people live in.
struct Homes {
    /// The land provinces by their leaf region, in region and row order.
    markets: BTreeMap<u16, Vec<Home>>,
    /// The provinces of no market that hold people all the same.
    outside: Vec<Home>,
}

fn homes(world: &World) -> Result<Homes, SetupError> {
    let provinces = world
        .table::<ProvinceTable>()
        .ok_or(SetupError::MissingTable("province"))?;
    let home = |row: u32| {
        let id = ProvinceId::new(row, 0);
        Home {
            row,
            population: provinces.get_population(id).unwrap_or_default(),
            development: provinces.get_development(id).unwrap_or_default(),
        }
    };
    let mut in_a_market = BTreeSet::new();
    let markets = markets::regions()?
        .into_iter()
        .map(|(region, rows)| {
            in_a_market.extend(rows.iter().copied());
            (region, rows.into_iter().map(home).collect())
        })
        .collect();
    let outside = (0u32..)
        .zip(baked_map()?.graph().provinces())
        .filter(|(row, _)| !in_a_market.contains(row))
        .map(|(row, _)| home(row))
        .filter(|home| home.population > Fx::ZERO)
        .collect();
    Ok(Homes { markets, outside })
}

/// Whether `world` has the tables of the economy and nothing in them: a save of
/// before the economy, or a new world being made.
pub fn is_unpopulated(world: &World) -> bool {
    fn empty<T: Table>(world: &World) -> bool {
        world
            .table::<T>()
            .is_some_and(|table| table.row_count() == 0)
    }
    empty::<MarketTable>(world)
        && empty::<MarketGoodTable>(world)
        && empty::<CohortTable>(world)
        && empty::<WorkplaceTable>(world)
}

/// Splits the people of `home` over the strata. The cohorts add up to the
/// province's population exactly.
fn add_cohorts(
    cohorts: &mut CohortTable,
    definitions: &Definitions,
    home: &Home,
) -> Result<(), SetupError> {
    let shares: Vec<Fx> = definitions
        .strata
        .iter()
        .map(|stratum| stratum.share)
        .collect();
    let sizes = apportion(home.population, &shares)?;
    for ((index, stratum), size) in (0u32..).zip(&definitions.strata).zip(sizes) {
        cohorts
            .insert(Cohort {
                home: ProvinceId::new(home.row, 0),
                stratum: index,
                size,
                wealth: size * stratum.wealth / HEADS_PER_LOT,
                needs_met: Fx::ONE,
                employed: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("cohort"))?;
    }
    Ok(())
}

/// Gives a province its workplaces: one for every recipe that stands everywhere,
/// and one of the recipes that take turns, which one by its place (`nth`) in
/// its market.
fn add_workplaces(
    workplaces: &mut WorkplaceTable,
    definitions: &Definitions,
    home: &Home,
    nth: usize,
) -> Result<(), SetupError> {
    let recipes = (0u32..).zip(&definitions.recipes);
    let turns = recipes
        .clone()
        .filter(|(_, recipe)| recipe.placement == Placement::Rotating);
    let count = turns.clone().count();
    let turn = (count > 0)
        .then(|| turns.clone().nth(nth % count))
        .flatten();
    let everywhere = recipes.filter(|(_, recipe)| recipe.placement == Placement::EveryProvince);
    for (index, recipe) in everywhere.chain(turn) {
        workplaces
            .insert(Workplace {
                province: ProvinceId::new(home.row, 0),
                recipe: index,
                capacity: home.development * recipe.posts_per_development,
                workers: Fx::ZERO,
                output: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("workplace"))?;
    }
    Ok(())
}

/// The rows of one market's good with what it starts with.
fn new_market_good(market: MarketId, index: u32, good: GoodStart, stock: Fx) -> MarketGood {
    MarketGood {
        market,
        good: index,
        stock,
        price: good.price,
        price_before: good.price,
        supply: Fx::ZERO,
        demand: Fx::ZERO,
        traded: Fx::ZERO,
    }
}

/// Fills the empty tables of the economy from the provinces of `world` and
/// `definitions`: a market per leaf region with land, what it holds, the cohorts
/// and workplaces of its provinces. Then books every balance the world holds as
/// its opening, so the world needs to have its countries already.
///
/// The people of every province add up to its population, and the development of
/// a province sets how many workers its workplaces have room for.
///
/// # Errors
///
/// A table of the economy is missing or full, or the books already have entries.
pub fn populate(world: &mut World, definitions: &Definitions) -> Result<(), SetupError> {
    let Homes {
        markets: regions,
        outside,
    } = homes(world)?;

    let mut markets = MarketTable::new();
    let mut goods = MarketGoodTable::new();
    let mut cohorts = CohortTable::new();
    let mut workplaces = WorkplaceTable::new();
    for (region, homes) in &regions {
        let market = markets
            .insert(Market {
                region: u32::from(*region),
                cash: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("market"))?;
        for (index, good) in (0u32..).zip(&definitions.goods) {
            goods
                .insert(new_market_good(market, index, *good, good.stock))
                .ok_or(SetupError::TableFull("market_good"))?;
        }
        for (nth, home) in homes.iter().enumerate() {
            add_cohorts(&mut cohorts, definitions, home)?;
            add_workplaces(&mut workplaces, definitions, home, nth)?;
        }
    }
    for home in &outside {
        add_cohorts(&mut cohorts, definitions, home)?;
    }

    *world
        .table_mut::<MarketTable>()
        .ok_or(SetupError::MissingTable("market"))? = markets;
    *world
        .table_mut::<MarketGoodTable>()
        .ok_or(SetupError::MissingTable("market_good"))? = goods;
    *world
        .table_mut::<CohortTable>()
        .ok_or(SetupError::MissingTable("cohort"))? = cohorts;
    *world
        .table_mut::<WorkplaceTable>()
        .ok_or(SetupError::MissingTable("workplace"))? = workplaces;
    books().open(world)?;
    Ok(())
}

/// Puts the goods of the markets in the order the content has them now, when a
/// save was made with another one: the rows are market by market, good by good,
/// and a good the save does not hold starts with nothing in stock. A good the
/// content lost is refused by the load before this.
///
/// The frames of the table hold rows by their slot, so when rows move they are
/// dropped, to be filled with the state the world goes on from.
///
/// # Errors
///
/// A table of the economy is missing, or a row is of no market or of a good its
/// market holds already.
pub fn align_goods(world: &mut World, definitions: &Definitions) -> Result<(), SetupError> {
    let markets: Vec<MarketId> = world
        .table::<MarketTable>()
        .ok_or(SetupError::MissingTable("market"))?
        .ids()
        .collect();
    let goods = world
        .table::<MarketGoodTable>()
        .ok_or(SetupError::MissingTable("market_good"))?;
    let mut expected = markets.iter().flat_map(|market| {
        (0u32..)
            .zip(&definitions.goods)
            .map(move |(good, _)| (*market, good))
    });
    let aligned = goods
        .ids()
        .all(|id| expected.next() == goods.get_market(id).zip(goods.get_good(id)))
        && expected.next().is_none();
    if aligned {
        return Ok(());
    }

    let mut held: BTreeMap<(u32, u32), MarketGood> = BTreeMap::new();
    for id in goods.ids() {
        let Some(row) = goods.get(id) else { continue };
        let key = (row.market.index(), row.good);
        if held.insert(key, row).is_some() {
            return Err(SetupError::StrayMarketGood);
        }
    }
    let mut rows = MarketGoodTable::new();
    for market in markets {
        for (index, good) in (0u32..).zip(&definitions.goods) {
            let row = held
                .remove(&(market.index(), index))
                .unwrap_or_else(|| new_market_good(market, index, *good, Fx::ZERO));
            rows.insert(row)
                .ok_or(SetupError::TableFull("market_good"))?;
        }
    }
    if !held.is_empty() {
        return Err(SetupError::StrayMarketGood);
    }
    *world
        .table_mut::<MarketGoodTable>()
        .ok_or(SetupError::MissingTable("market_good"))? = rows;
    if let Some(frames) = world.table_mut::<MarketGoodFrameTable>() {
        *frames = MarketGoodFrameTable::new();
    }
    Ok(())
}
