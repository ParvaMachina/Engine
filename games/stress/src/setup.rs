//! A new stress world: the map's provinces shared out among the actors, their armies, the
//! cohorts and the events that wait in the queue.

use parva_det::Fx;
use parva_det::rng::RngStream;
use parva_map::ProvinceKind;
use parva_sim::{World, WorldError};

use crate::map::StressMap;
use crate::options::Shape;
use crate::systems::{EVENT_PULSE, VALUE_LIMIT, encode_pulse};
use crate::tables::{
    Actor, ActorId, ActorTable, Army, ArmyTable, Cohort, CohortTable, Province, ProvinceId,
    ProvinceTable,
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

    let mut rng = RngStream::new(seed, 0, SETUP_STREAM, 0, PURPOSE_QUEUE);
    for (_, row) in (0..shape.queue).zip(land.iter().cycle()) {
        let tick = first_wait(&mut rng, horizon);
        world.schedule_event(tick, u64::from(*row), EVENT_PULSE, encode_pulse(*row));
    }
    Ok(world)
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
