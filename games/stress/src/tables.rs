//! The tables of the stress world: provinces, actors, armies and the wide cohort table that
//! stands in for a population.
//!
//! The `#[observed]` columns, three of the provinces, three of the actors and, with the
//! `economy` load, the population of a province and the price of a good, are those whose past
//! the `knowledge` load keeps; without it no frames table is in the world.
//!
//! The tables from [`Market`] on are those of the `economy` load, in the world only with it,
//! so that a profile without it keeps its saved format and its hash. Their `#[balance]`
//! columns change only through the ledger (`parva_sim::ledger`).
//!
//! Province rows follow the map graph's order, so the row index of a province is its position
//! in [`MapGraph::provinces`](parva_map::MapGraph::provinces).

use parva_sim::{Fx, Table};

/// A province of the map: land, water or impassable.
#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    /// The actor that holds the province, or none.
    #[relation]
    #[observed]
    pub owner: ActorId,
    /// `0` land, `1` water, `2` impassable (see [`super::KIND_LAND`]).
    pub kind: u8,
    /// Written by the `scatter` load.
    #[observed]
    pub development: Fx,
    /// Events that fired here.
    #[observed]
    pub pulses: u32,
}

/// An actor: what issues commands and asks for routes.
#[derive(Table)]
#[table(name = "actor", id = ActorId, kind = Static)]
pub struct Actor {
    /// The province its routes start in.
    #[relation]
    pub capital: ProvinceId,
    /// The province its last command named.
    #[relation]
    #[observed]
    pub focus: ProvinceId,
    /// Commands it has had applied.
    #[observed]
    pub orders: u32,
    /// Cost of the last route found for it.
    #[observed]
    pub route_cost: u64,
    /// Route queries of it that had no route.
    pub routes_missing: u32,
}

/// An army.
#[derive(Table)]
#[table(name = "army", id = ArmyId, kind = Dynamic)]
pub struct Army {
    /// The actor that raised it.
    #[relation]
    pub owner: ActorId,
    /// The province it stands in.
    #[relation]
    pub location: ProvinceId,
}

/// A group of people: 24 columns, all but `home` written once a month.
#[derive(Table)]
#[table(name = "cohort", id = CohortId, kind = Dynamic)]
pub struct Cohort {
    /// The province it lives in.
    #[relation]
    pub home: ProvinceId,
    /// Head count.
    pub size: Fx,
    /// Births of the month.
    pub births: Fx,
    /// Deaths of the month.
    pub deaths: Fx,
    /// Wealth.
    pub wealth: Fx,
    /// Income of the month.
    pub income: Fx,
    /// Spending of the month.
    pub spending: Fx,
    /// Savings.
    pub savings: Fx,
    /// Literacy.
    pub literacy: Fx,
    /// Militancy.
    pub militancy: Fx,
    /// Consciousness.
    pub consciousness: Fx,
    /// Employment.
    pub employment: Fx,
    /// Life needs met.
    pub life_needs: Fx,
    /// Everyday needs met.
    pub everyday_needs: Fx,
    /// Luxury needs met.
    pub luxury_needs: Fx,
    /// Loyalty.
    pub loyalty: Fx,
    /// Health.
    pub health: Fx,
    /// Share that wants to move.
    pub migration: Fx,
    /// Share that converts.
    pub conversion: Fx,
    /// Share that assimilates.
    pub assimilation: Fx,
    /// Share that rises.
    pub promotion: Fx,
    /// Share that falls.
    pub demotion: Fx,
    /// Growth.
    pub growth: Fx,
    /// Taxes paid.
    pub taxes: Fx,
}

/// A market of the `economy` load: the passable land provinces of one leaf region. The row
/// order is that of the region ids.
#[derive(Table)]
#[table(name = "market", id = MarketId, kind = Static)]
pub struct Market {
    /// Money it has taken in and not yet paid out.
    #[balance(unit = "coin")]
    pub cash: Fx,
}

/// One good in one market; the row is `market * GOODS + good` (see [`super::economy`]).
#[derive(Table)]
#[table(name = "market_good", id = MarketGoodId, kind = Static)]
pub struct MarketGood {
    /// The market.
    #[relation]
    pub market: MarketId,
    /// The index of the good.
    pub good: u32,
    /// What the market holds of it.
    #[balance(unit_by = "good")]
    pub stock: Fx,
    /// Price of one unit.
    #[observed]
    pub price: Fx,
    /// The price before the last step.
    pub price_before: Fx,
    /// What was on offer in the last turn of its market.
    pub supply: Fx,
    /// What was asked for in the last turn of its market.
    pub demand: Fx,
    /// What changed hands in the last turn of its market.
    pub traded: Fx,
}

/// A group of people of the `economy` load. The rows of a market stand together.
#[derive(Table)]
#[table(name = "pop", id = PopId, kind = Dynamic)]
pub struct Pop {
    /// The province it lives in.
    #[relation]
    pub home: ProvinceId,
    /// The index of its stratum, which sets what it consumes.
    pub stratum: u32,
    /// Head count.
    #[balance(unit = "person")]
    pub size: Fx,
    /// Money.
    #[balance(unit = "coin")]
    pub wealth: Fx,
    /// The share of its needs met in the last turn of its market.
    pub needs_met: Fx,
    /// Its members at work in the last turn of its market.
    pub employed: Fx,
}

/// A workplace of the `economy` load. The rows of a market stand together.
#[derive(Table)]
#[table(name = "workplace", id = WorkplaceId, kind = Dynamic)]
pub struct Workplace {
    /// The province it stands in.
    #[relation]
    pub province: ProvinceId,
    /// The index of the recipe it runs.
    pub recipe: u32,
    /// Workers it has room for.
    pub capacity: Fx,
    /// Workers it had in the last turn of its market.
    pub workers: Fx,
    /// Units it made in the last turn of its market.
    pub output: Fx,
}

/// The population of a province as its pops add up, one row for each province.
#[derive(Table)]
#[table(name = "census", id = CensusId, kind = Static)]
pub struct Census {
    /// Head count.
    #[observed]
    pub population: Fx,
}

/// The money of an actor, one row for each actor. It is apart from [`Actor`] so that the
/// tables of a profile without the `economy` load do not change.
#[derive(Table)]
#[table(name = "treasury", id = TreasuryId, kind = Static)]
pub struct Treasury {
    /// What the actor holds; it may go below zero.
    #[balance(unit = "coin", overdraft, lines)]
    pub held: Fx,
}
