//! Recipes: the scarcest input limits, and nothing is taken that is not there.

#![cfg(feature = "recipe")]

use parva_econ::recipe::Recipe;
use parva_econ::{Error, Fx, GoodAmount};
use proptest::prelude::*;

fn item(good: usize, amount: Fx) -> GoodAmount {
    GoodAmount { good, amount }
}

/// Two of good 0 and one of good 1 give three of good 2.
fn recipe() -> Recipe {
    Recipe::new(
        vec![item(0, Fx::from_int(2)), item(1, Fx::ONE)],
        vec![item(2, Fx::from_int(3))],
    )
    .unwrap()
}

#[test]
fn a_stocked_recipe_runs_as_often_as_wanted() {
    let recipe = recipe();
    let stock = [Fx::from_int(100), Fx::from_int(100), Fx::ZERO];
    let run = recipe.run(Fx::from_int(10), &stock).unwrap();
    assert_eq!(run.times(), Fx::from_int(10));
    assert_eq!(run.scarcest(), None);
    let used: Vec<_> = run.used().collect();
    assert_eq!(used, [item(0, Fx::from_int(20)), item(1, Fx::from_int(10))]);
    let made: Vec<_> = run.made().collect();
    assert_eq!(made, [item(2, Fx::from_int(30))]);
}

#[test]
fn the_scarcest_input_limits_the_runs() {
    let recipe = recipe();
    let stock = [Fx::from_int(30), Fx::from_int(4), Fx::ZERO];
    let run = recipe.run(Fx::from_int(10), &stock).unwrap();
    assert_eq!(run.times(), Fx::from_int(4));
    assert_eq!(run.scarcest(), Some(1));
    assert_eq!(run.made().next(), Some(item(2, Fx::from_int(12))));
}

#[test]
fn an_empty_input_stops_the_recipe() {
    let recipe = recipe();
    let run = recipe.run(Fx::ONE, &[Fx::ZERO, Fx::ONE, Fx::ZERO]).unwrap();
    assert_eq!(run.times(), Fx::ZERO);
    assert_eq!(run.scarcest(), Some(0));
    assert!(run.used().all(|used| used.amount == Fx::ZERO));
}

#[test]
fn without_inputs_the_runs_are_what_is_wanted() {
    let drawn = Recipe::new(Vec::new(), vec![item(0, Fx::from_ratio(1, 2))]).unwrap();
    let run = drawn.run(Fx::from_int(8), &[Fx::ZERO]).unwrap();
    assert_eq!(run.times(), Fx::from_int(8));
    assert_eq!(run.made().next(), Some(item(0, Fx::from_int(4))));
}

#[test]
fn a_tiny_run_still_pays_for_its_inputs() {
    let recipe = Recipe::new(vec![item(0, Fx::from_ratio(1, 2))], vec![item(1, Fx::ONE)]).unwrap();
    let run = recipe.run(Fx::from_raw(1), &[Fx::ONE, Fx::ZERO]).unwrap();
    // Half of the last decimal place is rounded up, not away.
    assert_eq!(run.used().next(), Some(item(0, Fx::from_raw(1))));
}

#[test]
fn bad_recipes_and_stocks_are_refused() {
    assert_eq!(
        Recipe::new(vec![item(0, Fx::ZERO)], Vec::new()),
        Err(Error::EmptyAmount(0))
    );
    assert_eq!(
        Recipe::new(Vec::new(), vec![item(1, Fx::ONE), item(1, Fx::ONE)]),
        Err(Error::RepeatedGood(1))
    );
    let recipe = recipe();
    assert_eq!(
        recipe.run(Fx::ONE, &[Fx::ONE, Fx::ONE]).unwrap_err(),
        Error::UnknownGood(2)
    );
    assert!(matches!(
        recipe.run(Fx::ONE, &[Fx::from_raw(-1), Fx::ONE, Fx::ZERO]),
        Err(Error::Negative { .. })
    ));
    let huge = Recipe::new(Vec::new(), vec![item(0, Fx::from_int(3))]).unwrap();
    assert_eq!(huge.run(Fx::MAX, &[Fx::ZERO]).unwrap_err(), Error::Overflow);
}

proptest! {
    #[test]
    fn a_run_never_takes_more_than_the_stock(
        amounts in prop::collection::vec(1i64..1_000_000, 1..5),
        stocks in prop::collection::vec(0i64..1_000_000_000, 5),
        wanted in 0i64..1_000_000_000,
    ) {
        let inputs = amounts
            .iter()
            .enumerate()
            .map(|(good, raw)| item(good, Fx::from_raw(*raw)))
            .collect();
        let recipe = Recipe::new(inputs, Vec::new()).unwrap();
        let stock: Vec<Fx> = stocks.into_iter().map(Fx::from_raw).collect();
        let run = recipe.run(Fx::from_raw(wanted), &stock).unwrap();
        prop_assert!(run.times() <= Fx::from_raw(wanted));
        for used in run.used() {
            prop_assert!(used.amount <= stock[used.good]);
        }
    }
}
