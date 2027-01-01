//! The tables of the economy. They are part of the save format: what a later
//! phase needs of them is here from the start.

use parva_sim::{Fx, Table};

use crate::sim::tables::ProvinceId;

/// A market: the land provinces of one leaf region of the map. The rows are in
/// the order of the region ids.
#[derive(Table)]
#[table(name = "market", id = MarketId, kind = Static)]
pub struct Market {
    /// The id of the region on the map.
    pub region: u32,
    /// Money the market has taken in and not yet paid out.
    #[balance(unit = "gold")]
    pub cash: Fx,
}

/// One good in one market. The rows of a market stand together, in the order of
/// the goods of the content.
#[derive(Table)]
#[table(name = "market_good", id = MarketGoodId, kind = Static)]
pub struct MarketGood {
    /// The market.
    #[relation]
    pub market: MarketId,
    /// The good, as its content index.
    pub good: u32,
    /// What the market holds of it.
    #[balance(unit_by = "good")]
    pub stock: Fx,
    /// The price of one unit.
    #[observed]
    pub price: Fx,
    /// The price before the last step.
    pub price_before: Fx,
    /// What was on offer in the last turn of the market.
    pub supply: Fx,
    /// What was asked for in the last turn of the market.
    pub demand: Fx,
    /// What changed hands in the last turn of the market.
    pub traded: Fx,
}

/// The people of one stratum who live in one province.
#[derive(Table)]
#[table(name = "cohort", id = CohortId, kind = Dynamic)]
pub struct Cohort {
    /// Where they live.
    #[relation]
    pub home: ProvinceId,
    /// Their stratum, as its content index.
    pub stratum: u32,
    /// Head count, in thousands.
    #[balance(unit = "person")]
    pub size: Fx,
    /// Money they hold.
    #[balance(unit = "gold")]
    pub wealth: Fx,
    /// The share of their needs met in the last turn of their market.
    pub needs_met: Fx,
    /// Those at work in the last turn of their market, in thousands.
    pub employed: Fx,
}

/// A place in a province where a recipe is run.
#[derive(Table)]
#[table(name = "workplace", id = WorkplaceId, kind = Dynamic)]
pub struct Workplace {
    /// The province it stands in.
    #[relation]
    pub province: ProvinceId,
    /// The recipe it runs, as its content index.
    pub recipe: u32,
    /// Workers it has room for, in thousands.
    pub capacity: Fx,
    /// Workers it had in the last turn of its market, in thousands.
    pub workers: Fx,
    /// Units it made in the last turn of its market.
    pub output: Fx,
}
