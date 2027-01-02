//! The economy of the sandbox (ADR-024): the tables of markets, their goods,
//! the cohorts of people and the workplaces, the books of what is held and the
//! cycle every market runs once a quarter.
//!
//! Money, goods and people are **balances** ([`parva_sim::ledger`]): the
//! treasury of a country, the cash of a market, the wealth and the head count of
//! a cohort and the stock of a market change only by a posting. So nothing comes
//! out of nowhere: what enters or leaves the world is posted against the other
//! world under a reason.
//!
//! Money grows with the people: a cohort that has more heads after a turn than
//! before it, by births and deaths alone, brings new gold for the difference
//! ([`MINTED`]). Without it the money of the world stands still while its people
//! multiply, until the markets can no longer pay for what they need.
//!
//! A market is one leaf region of the map. The cohorts and workplaces stand in
//! the rows of their market, one after another, which is a matter of speed only.
//!
//! # The cycle
//!
//! A market takes its turn once in [`CYCLE_MONTHS`] months, and everything
//! happens in it: work, production, consumption, pay, tax, births, deaths and
//! moves, the step of the prices and trade with the neighbours. An amount that
//! flows each month is applied once for each month of the turn, and a share of
//! what is there is taken as if month by month ([`share_over_cycle`]).
//!
//! # Features
//!
//! `population`, `production`, `market` and `trade` are cargo features; `trade`
//! needs `market`, which needs `production`. This file is the only place that
//! knows which are on. A stage that is off does nothing, and a build that leaves
//! one out adds a marker table to its world, so that its saves are refused by a
//! build that has it (and the other way round).
//!
//! | off | what changes |
//! |---|---|
//! | `population` | no births, deaths or moves of the cycle, and no new gold |
//! | `production` | nobody works and nothing is made (`market` and `trade` are off too) |
//! | `market` | nothing is bought or paid, prices stand, the taxes are those of development again |
//! | `trade` | nothing moves between markets |

use parva_cli::BoxError;
use parva_rules::ExplainNode;
use parva_save::TableRegistry;
use parva_sim::ledger::{ApportionError, BalanceCell, Batch, Ledger, Reason, Unit, apportion};
use parva_sim::{
    ApplyCtx, Fx, SimBuilder, Snapshot, SystemError, Table, World, WorldError, ledger,
};

use super::tables::{CountryId, CountryTable, ProvinceId};

// A turn holds what every stage reads and writes: a build that leaves one out
// leaves parts of it unread.
#[cfg_attr(
    not(all(
        feature = "population",
        feature = "production",
        feature = "market",
        feature = "trade"
    )),
    allow(dead_code)
)]
mod cycle;
pub mod markets;
pub mod setup;
pub mod tables;

#[cfg(feature = "population")]
mod demography;
#[cfg(feature = "market")]
mod explain;
#[cfg(feature = "market")]
mod market;
#[cfg(feature = "production")]
mod production;
#[cfg(feature = "trade")]
mod trade;

#[cfg(not(feature = "population"))]
mod demography {
    use parva_sim::SystemError;

    use super::cycle::Cycle;

    pub(super) fn run(_: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }
}

#[cfg(not(feature = "market"))]
mod market {
    use parva_sim::{ApplyCtx, DecideCtx, SystemError};

    use super::cycle::Cycle;
    use crate::sim::tables::{CountryId, ProvinceId};

    pub(super) fn consume(_: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    pub(super) fn pay(_: &DecideCtx<'_>, _: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    pub(super) fn prices(_: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    pub(super) fn spend(
        _: &mut ApplyCtx<'_>,
        _: CountryId,
        _: &[ProvinceId],
    ) -> Result<(), SystemError> {
        Ok(())
    }
}

#[cfg(not(feature = "production"))]
mod production {
    use parva_sim::{DecideCtx, SystemError};

    use super::cycle::Cycle;

    pub(super) fn run(_: &DecideCtx<'_>, _: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    pub(super) fn spoil(_: &mut Cycle<'_>) -> Result<(), SystemError> {
        Ok(())
    }
}

#[cfg(not(feature = "trade"))]
mod trade {
    use parva_sim::{ApplyCtx, DecideCtx, SystemError};

    use super::cycle::Cycle;
    use super::tables::MarketId;

    pub(super) struct Export;

    pub(super) fn export(_: &DecideCtx<'_>, _: &Cycle<'_>) -> Result<Vec<Export>, SystemError> {
        Ok(Vec::new())
    }

    pub(super) fn book(_: &mut ApplyCtx<'_>, _: MarketId, _: &[Export]) -> Result<(), SystemError> {
        Ok(())
    }
}

use tables::{CohortId, CohortTable, MarketGoodTable, MarketTable, WorkplaceTable};

/// Whether this build has the market: goods are bought and paid for, prices
/// move and the taxes are levied on what is earned.
pub const MARKET: bool = cfg!(feature = "market");

/// The months one turn of a market covers: a market takes one turn in that many
/// months (ADR-023).
pub const CYCLE_MONTHS: i64 = 3;
/// The head count, in thousands, the amounts of the content are for: the needs
/// of a stratum, the inputs and outputs of a recipe and the opening wealth are
/// those of a million people.
pub const HEADS_PER_LOT: Fx = Fx::from_int(1_000);

/// The unit of money.
pub const GOLD: Unit = Unit::named("gold");
/// The unit of head counts, which are kept in thousands.
pub const PERSON: Unit = Unit::named("person");

/// The taxes a country collects.
pub const TAX: Reason = Reason::new("tax");
/// What a country pays its armies.
pub const UPKEEP: Reason = Reason::new("upkeep");
/// What a country pays for a construction.
pub const CONSTRUCTION: Reason = Reason::new("construction");
/// What the content's events give and take.
pub const EVENT: Reason = Reason::new("event");
/// New gold that comes into the world with the growth of the people.
pub const MINTED: Reason = Reason::new("minted");
/// What a country spends of its treasury at the markets of its provinces.
pub const SPENDING: Reason = Reason::new("spending");
/// What people pay a market for what they get.
pub const BOUGHT: Reason = Reason::new("bought");
/// What a market pays those at work.
pub const WAGE: Reason = Reason::new("wage");
/// Goods a workplace makes.
pub const MADE: Reason = Reason::new("made");
/// Goods a workplace uses up.
pub const USED: Reason = Reason::new("used");
/// Goods people consume.
pub const EATEN: Reason = Reason::new("eaten");
/// Goods that are lost in store.
pub const SPOILED: Reason = Reason::new("spoiled");
/// People who are born.
pub const BORN: Reason = Reason::new("born");
/// People who die.
pub const DIED: Reason = Reason::new("died");
/// People who move within a market, with what they hold.
pub const MOVED: Reason = Reason::new("moved");
/// Goods sold to a neighbouring market, and what is paid for them.
pub const EXPORTED: Reason = Reason::new("exported");

/// The most markets a save is read with; a market is a region of the map.
pub const MAX_MARKET_ROWS_READ: usize = 1 << 12;
/// The most goods of markets a save is read with.
pub const MAX_MARKET_GOOD_ROWS_READ: usize = 1 << 16;
/// The most cohorts a save is read with.
pub const MAX_COHORT_ROWS_READ: usize = 1 << 19;
/// The most workplaces a save is read with.
pub const MAX_WORKPLACE_ROWS_READ: usize = 1 << 19;
/// The most external accounts a save is read with: one per unit and reason.
pub const MAX_EXTERNAL_ROWS_READ: usize = 1 << 16;
/// The most ledger lines a save is read with: one per account and reason.
pub const MAX_LINE_ROWS_READ: usize = 1 << 18;

/// The balances of the sandbox. Every table with a `#[balance]` is in it.
pub fn books() -> Ledger {
    Ledger::new()
        .table::<CountryTable>()
        .table::<MarketTable>()
        .table::<MarketGoodTable>()
        .table::<CohortTable>()
}

/// What the systems need of the economy of the content, ready to use.
#[derive(Debug)]
pub struct Economy {
    /// The base price of each good, by content index.
    pub base_prices: Vec<Fx>,
    /// How many strata there are.
    pub strata: usize,
    /// New gold a lot of each stratum brings when it grows, by content index.
    #[cfg(feature = "population")]
    pub minted: Vec<Fx>,
    /// How many recipes there are.
    pub recipes_count: usize,
    /// The good each recipe is run for, its first output, by content index.
    pub outputs: Vec<u32>,
    /// The recipes, by content index.
    #[cfg(feature = "production")]
    pub recipes: Vec<parva_econ::recipe::Recipe>,
    /// What a lot of each stratum asks for in a month, by content index.
    #[cfg(feature = "market")]
    pub baskets: Vec<parva_econ::basket::Basket>,
}

impl Economy {
    /// Compiles the definitions for the stages of the cycle.
    ///
    /// # Errors
    ///
    /// [`parva_econ::Error`] for an amount of zero or a good named twice, which
    /// [`setup::Definitions::read`] refuses before.
    pub fn compile(definitions: &setup::Definitions) -> Result<Economy, parva_econ::Error> {
        #[cfg(any(feature = "production", feature = "market"))]
        let amounts = |listed: &[(u32, Fx)]| {
            listed
                .iter()
                .map(|&(good, amount)| parva_econ::GoodAmount {
                    good: good as usize,
                    amount,
                })
                .collect::<Vec<_>>()
        };
        Ok(Economy {
            base_prices: definitions.goods().iter().map(|good| good.price).collect(),
            strata: definitions.strata().len(),
            #[cfg(feature = "population")]
            minted: definitions
                .strata()
                .iter()
                .map(|stratum| stratum.minted)
                .collect(),
            recipes_count: definitions.recipes().len(),
            outputs: definitions
                .recipes()
                .iter()
                // The content schema holds a recipe to one output at least.
                .map(|recipe| recipe.outputs.first().map_or(u32::MAX, |&(good, _)| good))
                .collect(),
            #[cfg(feature = "production")]
            recipes: definitions
                .recipes()
                .iter()
                .map(|recipe| {
                    parva_econ::recipe::Recipe::new(
                        amounts(&recipe.inputs),
                        amounts(&recipe.outputs),
                    )
                })
                .collect::<Result<_, _>>()?,
            #[cfg(feature = "market")]
            baskets: definitions
                .strata()
                .iter()
                .map(|stratum| parva_econ::basket::Basket::new(amounts(&stratum.needs)))
                .collect::<Result<_, _>>()?,
        })
    }
}

/// Marks the saves of a build without the `population` feature.
#[derive(Table)]
#[table(name = "without_population", id = WithoutPopulationId, kind = Static)]
pub struct WithoutPopulation {
    /// Unused: the table is the mark.
    pub mark: bool,
}

/// Marks the saves of a build without the `production` feature.
#[derive(Table)]
#[table(name = "without_production", id = WithoutProductionId, kind = Static)]
pub struct WithoutProduction {
    /// Unused: the table is the mark.
    pub mark: bool,
}

/// Marks the saves of a build without the `market` feature.
#[derive(Table)]
#[table(name = "without_market", id = WithoutMarketId, kind = Static)]
pub struct WithoutMarket {
    /// Unused: the table is the mark.
    pub mark: bool,
}

/// Marks the saves of a build without the `trade` feature.
#[derive(Table)]
#[table(name = "without_trade", id = WithoutTradeId, kind = Static)]
pub struct WithoutTrade {
    /// Unused: the table is the mark.
    pub mark: bool,
}

/// Adds the marks of the features this build leaves out to `world`.
fn add_markers(world: &mut World) -> Result<(), WorldError> {
    #[cfg(not(feature = "population"))]
    world.insert(WithoutPopulationTable::new())?;
    #[cfg(not(feature = "production"))]
    world.insert(WithoutProductionTable::new())?;
    #[cfg(not(feature = "market"))]
    world.insert(WithoutMarketTable::new())?;
    #[cfg(not(feature = "trade"))]
    world.insert(WithoutTradeTable::new())?;
    let _ = world;
    Ok(())
}

/// Declares the marks of the features this build leaves out, so that its saves
/// hold them and no other build takes them.
///
/// # Errors
///
/// [`BoxError`] when one is declared already.
pub fn register_markers(registry: &mut TableRegistry) -> Result<(), BoxError> {
    #[cfg(not(feature = "population"))]
    registry.register::<WithoutPopulationTable>()?;
    #[cfg(not(feature = "production"))]
    registry.register::<WithoutProductionTable>()?;
    #[cfg(not(feature = "market"))]
    registry.register::<WithoutMarketTable>()?;
    #[cfg(not(feature = "trade"))]
    registry.register::<WithoutTradeTable>()?;
    let _ = registry;
    Ok(())
}

/// Registers the map of the markets and the `market` system, which runs the
/// cycle.
///
/// # Errors
///
/// [`BoxError`] when the map does not decode or a registration is refused.
pub fn add_systems(builder: &mut SimBuilder) -> Result<(), BoxError> {
    cycle::add_system(builder)
}

/// What a country spends of its treasury at the markets of the provinces it
/// owns, `owned`, in a month; nothing without the `market` feature.
pub(super) fn spend(
    ctx: &mut ApplyCtx<'_>,
    country: CountryId,
    owned: &[ProvinceId],
) -> Result<(), SystemError> {
    market::spend(ctx, country, owned)
}

/// How the value of a cell of the economy comes about: the price of a good of a
/// market, with the `market` feature.
pub fn derivation(snapshot: &Snapshot, table: &str, column: &str, row: u32) -> Option<ExplainNode> {
    #[cfg(feature = "market")]
    if table == "market_good" && column == "price" {
        return explain::price(snapshot, row);
    }
    let _ = (snapshot, table, column, row);
    None
}

/// What an amount that flows once a month comes to over a turn.
fn over_cycle(monthly: Fx) -> Fx {
    monthly * Fx::from_int(CYCLE_MONTHS)
}

/// The share of what is there that a share taken each month comes to over a
/// turn.
pub fn share_over_cycle(monthly: Fx) -> Fx {
    let left = (0..CYCLE_MONTHS).fold(Fx::ONE, |left, _| left * (Fx::ONE - monthly));
    Fx::ONE - left
}

/// Adds the empty tables of the economy and of the ledger to `world`.
///
/// # Errors
///
/// [`WorldError`] when one is already there.
pub fn add_tables(world: &mut World) -> Result<(), WorldError> {
    world.insert(MarketTable::new())?;
    world.insert(MarketGoodTable::new())?;
    world.insert(CohortTable::new())?;
    world.insert(WorkplaceTable::new())?;
    add_markers(world)?;
    ledger::add_tables(world)
}

/// The cohorts of `provinces` and their head counts.
fn people(cohorts: &CohortTable, provinces: &[ProvinceId]) -> (Vec<CohortId>, Vec<Fx>) {
    provinces
        .iter()
        .flat_map(|province| cohorts.by_home(*province))
        .map(|id| (*id, cohorts.get_size(*id).unwrap_or_default()))
        .unzip()
}

/// Adds to `batch` the legs that hand `amount` from `payer` to the people of
/// `province` as wages, in proportion to their numbers. When nobody lives there
/// the people of `elsewhere`, the provinces of the country that pays, take it;
/// with nobody there either, the money leaves the world.
///
/// # Errors
///
/// [`ApportionError`] when a head count is negative.
pub fn pay_wages(
    batch: &mut Batch,
    cohorts: &CohortTable,
    province: ProvinceId,
    elsewhere: &[ProvinceId],
    payer: BalanceCell,
    amount: Fx,
    reason: Reason,
) -> Result<(), ApportionError> {
    for provinces in [std::slice::from_ref(&province), elsewhere] {
        let (ids, sizes) = people(cohorts, provinces);
        match apportion(amount, &sizes) {
            Ok(parts) => {
                batch.take(payer, amount, reason);
                for (id, part) in ids.iter().zip(parts) {
                    batch.give(CohortTable::wealth_cell(*id), part, reason);
                }
                return Ok(());
            }
            Err(ApportionError::NoWeight) => {}
            Err(error) => return Err(error),
        }
    }
    batch
        .take(payer, amount, reason)
        .give_external(GOLD, amount, reason);
    Ok(())
}
