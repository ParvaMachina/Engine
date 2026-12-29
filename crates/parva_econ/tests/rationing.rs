//! A second rule set on the same primitives (ADR-024): no money, no prices,
//! fixed ration cards and a central plan that ships over several stops. Ten
//! years, with the books checked after every tick.

#![cfg(all(
    feature = "basket",
    feature = "population",
    feature = "recipe",
    feature = "share"
))]

mod rationing {
    pub mod game;
}

use parva_econ::Fx;
use parva_sim::ledger::{self, Reason, Unit};
use parva_sim::{Sim, World};
use rationing::game::{
    BORN, BREAD, CLASSES, COAL, DAYS_PER_MONTH, DIED, DISTRICTS, DispatchTable, GOODS, GRAIN,
    HouseholdTable, MADE, MONTHS_PER_YEAR, MOVED, RATIONED, SHIPPED, SPOILED, StoreTable, USED,
    books, card, dispatch_id, good_unit, household_id, sim, store_id,
};

const YEARS: u64 = 10;
const TICKS: u64 = YEARS * MONTHS_PER_YEAR * DAYS_PER_MONTH;

fn heads(world: &World, district: usize, class: usize) -> Fx {
    let table = world.table::<HouseholdTable>().unwrap();
    table.get_heads(household_id(district, class)).unwrap()
}

fn met(world: &World, district: usize, class: usize) -> Fx {
    let table = world.table::<HouseholdTable>().unwrap();
    table.get_met(household_id(district, class)).unwrap()
}

/// Runs ten years; `each_month` sees the world before and after the tick of
/// every month.
fn run(mut each_month: impl FnMut(&[[Fx; CLASSES]; DISTRICTS], &Sim)) -> Sim {
    let mut sim = sim();
    for tick in 0..TICKS {
        let before: [[Fx; CLASSES]; DISTRICTS] = std::array::from_fn(|district| {
            std::array::from_fn(|class| heads(sim.world(), district, class))
        });
        sim.step().unwrap();
        books()
            .check(sim.world())
            .unwrap_or_else(|error| panic!("tick {tick}: {error}"));
        if tick % DAYS_PER_MONTH == 0 {
            each_month(&before, &sim);
        }
    }
    sim
}

#[test]
fn ten_years_without_money_keep_the_books_after_every_tick() {
    let mut months = 0;
    let sim = run(|_, _| months += 1);
    assert_eq!(months, YEARS * MONTHS_PER_YEAR);

    // The books did not balance by standing still.
    let world = sim.world();
    for good in 0..GOODS {
        let out = |reason| ledger::external(world, good_unit(good), reason);
        assert!(out(MADE) < Fx::ZERO, "good {good} was never made");
        assert!(out(RATIONED) + out(USED) > Fx::ZERO, "good {good}");
        assert!(out(Reason::OPENING) <= Fx::ZERO);
        // Shipping is between stores: nothing of it leaves the world.
        assert_eq!(out(SHIPPED), Fx::ZERO);
    }
    let spoiled = |good| ledger::external(world, good_unit(good), SPOILED);
    assert!(spoiled(BREAD) > Fx::ZERO && spoiled(GRAIN) > Fx::ZERO);
    // Coal does not spoil.
    assert_eq!(spoiled(COAL), Fx::ZERO);
    let person = Unit::named("person");
    assert!(ledger::external(world, person, BORN) < Fx::ZERO);
    assert!(ledger::external(world, person, DIED) > Fx::ZERO);
}

#[test]
fn nobody_gets_more_than_the_card_and_a_shortage_is_shared() {
    let (mut short, mut full) = (0u32, 0u32);
    let mut handed_out = Fx::ZERO;
    let sim = run(|before, sim| {
        let world = sim.world();
        for (district, heads) in before.iter().enumerate() {
            let mut cards = [Fx::ZERO; GOODS];
            for (class, heads) in heads.iter().enumerate() {
                card(class).add_demand(*heads, &mut cards).unwrap();
                let met = met(world, district, class);
                assert!(met >= Fx::ZERO && met <= Fx::ONE);
                if met < Fx::ONE {
                    short += 1;
                } else {
                    full += 1;
                }
            }
            for (good, cards) in cards.into_iter().enumerate() {
                let cell = StoreTable::held_cell(store_id(district, good));
                let rationed =
                    ledger::line(world, cell, RATIONED).map_or(Fx::ZERO, |line| -line.current);
                handed_out += rationed;
                assert!(
                    rationed <= cards,
                    "district {district}, good {good}: {rationed} of {cards}"
                );
            }
            // Cards of both classes hold the goods in the same proportion, so
            // an equal share of each card is an equal share of the whole.
            let apart = met(world, district, 0) - met(world, district, 1);
            assert!(apart.raw().abs() <= 10, "district {district}: {apart}");
        }
    });
    // The rule was exercised both ways.
    assert!(short > 0 && full > 0, "short {short}, full {full}");
    assert!(handed_out > Fx::ZERO);
    let people: Fx = (0..DISTRICTS)
        .flat_map(|district| (0..CLASSES).map(move |class| (district, class)))
        .map(|(district, class)| heads(sim.world(), district, class))
        .sum();
    assert!(people > Fx::from_int(1000), "{people} people are left");
}

#[test]
fn hunger_raises_deaths_and_sends_people_away() {
    let usual_rate = Fx::from_ratio(2, 1000);
    // What one part of a whole may get over its exact share.
    let rounding = Fx::from_raw(1);
    let (mut hungry, mut left, mut arrived) = (0u32, 0u32, 0u32);
    run(|before, sim| {
        let world = sim.world();
        for (district, heads) in before.iter().enumerate() {
            for (class, heads) in heads.iter().enumerate() {
                let cell = HouseholdTable::heads_cell(household_id(district, class));
                let this_month = |reason| {
                    ledger::line(world, cell, reason).map_or(Fx::ZERO, |line| line.current)
                };
                let (died, moved) = (-this_month(DIED), this_month(MOVED));
                let usual = *heads * usual_rate;
                let met = met(world, district, class);
                if met == Fx::ONE {
                    assert!(died <= usual + rounding, "{died} of {heads} died, fed");
                    assert!(moved >= Fx::ZERO, "{moved} left a fed household");
                } else if met < Fx::from_ratio(99, 100) {
                    assert!(died > usual + rounding, "{died} of {heads} died, at {met}");
                    hungry += 1;
                }
                left += u32::from(moved < Fx::ZERO);
                arrived += u32::from(moved > Fx::ZERO);
            }
        }
    });
    assert!(
        hungry > 0 && left > 0 && arrived > 0,
        "hungry {hungry}, left {left}, arrived {arrived}"
    );
}

#[test]
fn supplies_travel_over_several_stops() {
    let mut months_over_capacity = 0u32;
    let sim = run(|_, sim| {
        let world = sim.world();
        let record = world.table::<DispatchTable>().unwrap();
        let (mut sent, mut received) = (Fx::ZERO, Fx::ZERO);
        for district in 0..DISTRICTS {
            for good in 0..GOODS {
                let cell = StoreTable::held_cell(store_id(district, good));
                let shipped =
                    ledger::line(world, cell, SHIPPED).map_or(Fx::ZERO, |line| line.current);
                sent += (-shipped).max(Fx::ZERO);
                received += shipped.max(Fx::ZERO);
            }
        }
        // The stores change by what the routes carry, not by what was wanted.
        let carried = record.get_carried(dispatch_id()).unwrap();
        assert_eq!((sent, received), (carried, carried));
        months_over_capacity += u32::from(record.get_unmet(dispatch_id()).unwrap() > Fx::ZERO);
    });
    // The capacity of the lines did limit what was shipped.
    assert!(months_over_capacity > 0);
    let record = sim.world().table::<DispatchTable>().unwrap();
    let id = dispatch_id();
    assert!(record.get_multi_stop(id).unwrap() > Fx::ZERO);
    // From the colliery to the capital: junction, depot and mill on the way.
    assert!(record.get_longest(id).unwrap() >= 4);
    // The narrow rail sent the rest by the canal.
    assert!(record.get_split(id).unwrap() > 0);
}
