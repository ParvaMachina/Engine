//! The tables of the stress world: provinces, actors, armies and the wide cohort table that
//! stands in for a population.
//!
//! The `#[observed]` columns, three of the provinces and three of the actors, are those
//! whose past the `knowledge` load keeps; without it no frames table is in the world.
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
