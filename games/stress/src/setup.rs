//! A new stress world: the map's provinces shared out among the actors, their armies, the
//! cohorts and the events that wait in the queue. With the `economy` load also the markets,
//! their goods, the pops and workplaces (those of a market in rows that stand together), the
//! census, the treasuries and the books of the ledger.

use parva_det::Fx;
use parva_det::rng::RngStream;
use parva_map::ProvinceKind;
use parva_sim::ledger::{self, LedgerError};
use parva_sim::{World, WorldError};

use crate::economy::{self, GOODS, STRATA, base_price, market_provinces};
use crate::map::StressMap;
use crate::options::Shape;
use crate::systems::{EVENT_PULSE, VALUE_LIMIT, encode_pulse};
use crate::tables::{
    Actor, ActorId, ActorTable, Army, ArmyTable, Census, CensusTable, Cohort, CohortTable, Market,
    MarketGood, MarketGoodTable, MarketId, MarketTable, Pop, PopTable, Province, ProvinceId,
    ProvinceTable, Treasury, TreasuryTable, Workplace, WorkplaceTable,
};
use crate::{KIND_IMPASSABLE, KIND_LAND, KIND_WATER};

/// Why a world could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// The map has another number of provinces than the profile.
    #[error("the profile has {profile} provinces, the map has {map}")]
    ProvinceCount {
        /// Provinces of the profile.
        profile: u32,
        /// Provinces of the map.
        map: usize,
    },
    /// Every actor needs a land province of its own.
    #[error("{actors} actors do not fit on {land} land provinces")]
    TooManyActors {
        /// Actors asked for.
        actors: u32,
        /// Land provinces of the map.
        land: usize,
    },
    /// The `economy` load makes a market of every region with land.
    #[error("the map has no region, which the `economy` load needs")]
    NoMarkets,
    /// The opening balances could not be booked.
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    /// A table has no room for another row.
    #[error("the {0} table is full")]
    TableFull(&'static str),
    /// The world refused a table.
    #[error(transparent)]
    World(#[from] WorldError),
}

/// The random stream of the setup; no system or event uses this id.
const SETUP_STREAM: u32 = u32::MAX;
/// Purpose of the draws that spread the first events.
const PURPOSE_QUEUE: u32 = 1;
/// Purpose of the draws that fill the cohorts.
const PURPOSE_COHORT: u32 = 2;
/// Purpose of the draws that fill the pops and workplaces.
const PURPOSE_ECONOMY: u32 = 3;
/// Units of every good a market starts with.
const OPENING_STOCK: Fx = Fx::from_int(50);

/// Builds the world of `shape` on `map`. `horizon` is the longest delay of an event, in days.
///
/// # Errors
///
/// The map does not fit the shape.
pub fn build_world(
    map: &StressMap,
    shape: Shape,
    horizon: u32,
    seed: u64,
) -> Result<World, SetupError> {
    let infos = map.graph().provinces();
    if u32::try_from(infos.len()) != Ok(shape.provinces) {
        return Err(SetupError::ProvinceCount {
            profile: shape.provinces,
            map: infos.len(),
        });
    }
    let land = map.land();
    let actors = usize::try_from(shape.actors).unwrap_or(usize::MAX);
    if actors > land.len() {
        return Err(SetupError::TooManyActors {
            actors: shape.actors,
            land: land.len(),
        });
    }

    let mut provinces = ProvinceTable::new();
    for info in infos {
        provinces
            .insert(Province {
                owner: ActorId::NONE,
                kind: match info.kind {
                    ProvinceKind::Land => KIND_LAND,
                    ProvinceKind::Water => KIND_WATER,
                    ProvinceKind::Impassable => KIND_IMPASSABLE,
                },
                development: Fx::from_int(i64::from(info.pixel_count % 10)),
                pulses: 0,
            })
            .ok_or(SetupError::TableFull("province"))?;
    }

    // Each actor holds a run of land rows in id order, so its land is roughly in one place.
    let mut table = ActorTable::new();
    let mut capitals = Vec::with_capacity(actors);
    for index in 0..actors {
        let block = &land[index * land.len() / actors..(index + 1) * land.len() / actors];
        let capital = ProvinceId::new(block[0], 0);
        let actor = table
            .insert(Actor {
                capital,
                focus: capital,
                orders: 0,
                route_cost: 0,
                routes_missing: 0,
            })
            .ok_or(SetupError::TableFull("actor"))?;
        for row in block {
            provinces.set_owner(ProvinceId::new(*row, 0), actor);
        }
        capitals.push((actor, capital));
    }

    let mut armies = ArmyTable::new();
    for (owner, location) in capitals
        .iter()
        .cycle()
        .take(usize::try_from(shape.armies()).unwrap_or(usize::MAX))
    {
        armies
            .insert(Army {
                owner: *owner,
                location: *location,
            })
            .ok_or(SetupError::TableFull("army"))?;
    }

    let mut cohorts = CohortTable::new();
    let mut rng = RngStream::new(seed, 0, SETUP_STREAM, 0, PURPOSE_COHORT);
    for (_, row) in (0..shape.cohorts).zip(land.iter().cycle()) {
        cohorts
            .insert(cohort(ProvinceId::new(*row, 0), &mut rng))
            .ok_or(SetupError::TableFull("cohort"))?;
    }

    let mut world = World::new();
    world.insert(provinces)?;
    world.insert(table)?;
    world.insert(armies)?;
    world.insert(cohorts)?;
    if shape.pops > 0 {
        add_economy(&mut world, map, shape, seed)?;
    }

    let mut rng = RngStream::new(seed, 0, SETUP_STREAM, 0, PURPOSE_QUEUE);
    for (_, row) in (0..shape.queue).zip(land.iter().cycle()) {
        let tick = first_wait(&mut rng, horizon);
        world.schedule_event(tick, u64::from(*row), EVENT_PULSE, encode_pulse(*row));
    }
    Ok(world)
}

/// The tables of the `economy` load: the markets of `map`, what they hold, their pops and
/// workplaces spread evenly over their provinces, and the books.
fn add_economy(
    world: &mut World,
    map: &StressMap,
    shape: Shape,
    seed: u64,
) -> Result<(), SetupError> {
    let regions = market_provinces(map);
    if regions.is_empty() {
        return Err(SetupError::NoMarkets);
    }
    let lands: usize = regions.iter().map(Vec::len).sum();
    // Rows of one market stand together: the walk goes market by market.
    let walk = || {
        regions
            .iter()
            .enumerate()
            .flat_map(|(market, rows)| rows.iter().map(move |&row| (market, row)))
    };
    // How many of `total` rows the province at `at` of the walk gets.
    let share = |total: u32, at: usize| {
        let total = u64::from(total);
        let (at, lands) = (at as u64, lands as u64);
        (total * (at + 1) / lands) - (total * at / lands)
    };

    let mut markets = MarketTable::new();
    let mut goods = MarketGoodTable::new();
    for market in 0..regions.len() {
        let id = markets
            .insert(Market { cash: Fx::ZERO })
            .ok_or(SetupError::TableFull("market"))?;
        debug_assert_eq!(id, MarketId::new(u32::try_from(market).unwrap_or(0), 0));
        for good in 0..GOODS {
            goods
                .insert(MarketGood {
                    market: id,
                    good: u32::try_from(good).unwrap_or(0),
                    stock: OPENING_STOCK,
                    price: base_price(good),
                    price_before: base_price(good),
                    supply: Fx::ZERO,
                    demand: Fx::ZERO,
                    traded: Fx::ZERO,
                })
                .ok_or(SetupError::TableFull("market_good"))?;
        }
    }

    let mut rng = RngStream::new(seed, 0, SETUP_STREAM, 0, PURPOSE_ECONOMY);
    let mut pops = PopTable::new();
    let mut census = vec![Fx::ZERO; map.graph().province_count()];
    let mut born = 0u64;
    for (at, (_, row)) in walk().enumerate() {
        for _ in 0..share(shape.pops, at) {
            let size = Fx::from_int(500 + i64::try_from(rng.next_below(1_001)).unwrap_or(0));
            let wealth = Fx::from_int(5 + i64::try_from(rng.next_below(11)).unwrap_or(0));
            census[row as usize] += size;
            pops.insert(Pop {
                home: ProvinceId::new(row, 0),
                stratum: u32::try_from(born % STRATA as u64).unwrap_or(0),
                size,
                wealth,
                needs_met: Fx::ONE,
                employed: Fx::ZERO,
            })
            .ok_or(SetupError::TableFull("pop"))?;
            born += 1;
        }
    }

    let mut workplaces = WorkplaceTable::new();
    let (mut current, mut in_market) = (usize::MAX, 0);
    for (at, (market, row)) in walk().enumerate() {
        if market != current {
            (current, in_market) = (market, 0);
        }
        for _ in 0..share(shape.workplaces(), at) {
            // Each market has more room for some goods than for others, so prices differ.
            let good = (market + in_market) % GOODS;
            let base = 750 + i64::try_from(rng.next_below(1_001)).unwrap_or(0);
            let capacity = base * (2 + i64::try_from((market + good) % 3).unwrap_or(0)) / 2;
            workplaces
                .insert(Workplace {
                    province: ProvinceId::new(row, 0),
                    recipe: u32::try_from(good).unwrap_or(0),
                    capacity: Fx::from_int(capacity),
                    workers: Fx::ZERO,
                    output: Fx::ZERO,
                })
                .ok_or(SetupError::TableFull("workplace"))?;
            in_market += 1;
        }
    }

    let mut populations = CensusTable::new();
    for population in census {
        populations
            .insert(Census { population })
            .ok_or(SetupError::TableFull("census"))?;
    }
    let mut treasuries = TreasuryTable::new();
    for _ in 0..shape.actors {
        treasuries
            .insert(Treasury { held: Fx::ZERO })
            .ok_or(SetupError::TableFull("treasury"))?;
    }

    world.insert(markets)?;
    world.insert(goods)?;
    world.insert(pops)?;
    world.insert(workplaces)?;
    world.insert(populations)?;
    world.insert(treasuries)?;
    ledger::add_tables(world)?;
    economy::books().open(world)?;
    Ok(())
}

/// Ticks until one of the first events fires, drawn as in a queue that has run for long: an
/// event that waits `1..=horizon` ticks each time is found `wait` ticks before it fires with
/// a weight of `horizon - wait`. So the queue fires at the same rate from the first day on.
fn first_wait(rng: &mut RngStream, horizon: u32) -> u64 {
    let horizon = u64::from(horizon.max(1));
    loop {
        let wait = rng.next_below(horizon);
        if rng.next_below(horizon) < horizon - wait {
            return wait;
        }
    }
}

/// A cohort with every value drawn on its own, down to the last decimal place: values that
/// repeat from row to row would make a save far smaller than that of a real population.
fn cohort(home: ProvinceId, rng: &mut RngStream) -> Cohort {
    let limit = u64::try_from(VALUE_LIMIT.raw()).unwrap_or(0);
    let mut value = || Fx::from_raw(i64::try_from(rng.next_below(limit)).unwrap_or(0));
    Cohort {
        home,
        size: value(),
        births: value(),
        deaths: value(),
        wealth: value(),
        income: value(),
        spending: value(),
        savings: value(),
        literacy: value(),
        militancy: value(),
        consciousness: value(),
        employment: value(),
        life_needs: value(),
        everyday_needs: value(),
        luxury_needs: value(),
        loyalty: value(),
        health: value(),
        migration: value(),
        conversion: value(),
        assimilation: value(),
        promotion: value(),
        demotion: value(),
        growth: value(),
        taxes: value(),
    }
}
