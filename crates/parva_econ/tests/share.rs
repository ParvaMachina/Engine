//! Sharing out: nothing is created or lost, and no claim is overfilled.

#![cfg(feature = "share")]

use parva_econ::share::{fill, meet, portions, portions_at};
use parva_econ::{Error, Fx};
use proptest::prelude::*;

fn raws(values: &[i64]) -> Vec<Fx> {
    values.iter().copied().map(Fx::from_raw).collect()
}

fn sum(values: &[Fx]) -> i128 {
    values.iter().map(|value| i128::from(value.raw())).sum()
}

#[test]
fn claims_are_served_in_full_while_there_is_enough() {
    let claims = raws(&[10, 20, 30]);
    let served = fill(Fx::from_raw(100), &claims).unwrap();
    assert_eq!(served.parts, claims);
    assert_eq!(served.total, Fx::from_raw(60));
}

#[test]
fn a_shortage_is_split_by_the_claims_to_the_last_unit() {
    let served = fill(Fx::from_raw(10), &raws(&[10, 10, 10])).unwrap();
    assert_eq!(served.parts, raws(&[4, 3, 3]));
    assert_eq!(served.total, Fx::from_raw(10));
}

#[test]
fn nothing_to_claim_takes_nothing() {
    assert_eq!(fill(Fx::ONE, &[]).unwrap().total, Fx::ZERO);
    let served = fill(Fx::ONE, &raws(&[0, 0])).unwrap();
    assert_eq!(served.parts, raws(&[0, 0]));
}

#[test]
fn negative_inputs_are_refused() {
    assert!(matches!(
        fill(Fx::from_raw(-1), &[]),
        Err(Error::Negative { .. })
    ));
    assert!(matches!(
        fill(Fx::ONE, &raws(&[1, -1])),
        Err(Error::Negative { at: 1, .. })
    ));
    assert!(matches!(
        portions_at(&raws(&[1]), Fx::from_raw(-1)),
        Err(Error::Negative { .. })
    ));
    assert!(matches!(
        portions(&raws(&[1]), &[]),
        Err(Error::Length { .. })
    ));
}

#[test]
fn small_values_are_not_held_at_zero_by_rounding() {
    // Each exact part is 0.4 of the last decimal place: alone every one rounds to
    // nothing, together they are four of it.
    let taken = portions_at(&[Fx::from_raw(4); 10], Fx::from_ratio(1, 10)).unwrap();
    assert_eq!(taken.total, Fx::from_raw(4));
    assert_eq!(taken.parts, raws(&[1, 1, 1, 1, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn a_part_that_does_not_fit_is_an_error() {
    assert_eq!(
        portions_at(&[Fx::MAX], Fx::from_int(2)),
        Err(Error::Overflow)
    );
    assert_eq!(meet(&[Fx::MAX; 2], &[Fx::MAX; 2]), Err(Error::Overflow));
}

proptest! {
    #[test]
    fn fill_gives_each_at_most_its_claim_and_all_that_can_be_given(
        available in 0i64..1_000_000,
        claims in prop::collection::vec(0i64..100_000, 0..40),
    ) {
        let claims = raws(&claims);
        let served = fill(Fx::from_raw(available), &claims).unwrap();
        prop_assert!(served.parts.iter().zip(&claims).all(|(part, claim)| part <= claim && *part >= Fx::ZERO));
        prop_assert_eq!(sum(&served.parts), sum(&claims).min(i128::from(available)));
        prop_assert_eq!(sum(&served.parts), i128::from(served.total.raw()));
    }

    #[test]
    fn both_sides_of_a_match_move_the_same(
        first in prop::collection::vec(0i64..100_000, 0..20),
        second in prop::collection::vec(0i64..100_000, 0..20),
    ) {
        let (first, second) = (raws(&first), raws(&second));
        let met = meet(&first, &second).unwrap();
        prop_assert_eq!(sum(&met.first), sum(&met.second));
        prop_assert_eq!(sum(&met.first), sum(&first).min(sum(&second)));
        prop_assert!(met.first.iter().zip(&first).all(|(part, claim)| part <= claim));
        prop_assert!(met.second.iter().zip(&second).all(|(part, claim)| part <= claim));
    }

    #[test]
    fn portions_add_up_to_the_exact_total_rounded_down(
        rows in prop::collection::vec((0i64..1_000_000_000, 0i64..=10_000), 0..50),
    ) {
        let values: Vec<Fx> = rows.iter().map(|row| Fx::from_raw(row.0)).collect();
        let rates: Vec<Fx> = rows.iter().map(|row| Fx::from_raw(row.1)).collect();
        let taken = portions(&values, &rates).unwrap();
        let exact: i128 = rows.iter().map(|row| i128::from(row.0) * i128::from(row.1)).sum();
        prop_assert_eq!(i128::from(taken.total.raw()), exact / 10_000);
        prop_assert_eq!(sum(&taken.parts), exact / 10_000);
        prop_assert!(taken.parts.iter().zip(&values).all(|(part, value)| part <= value));
    }
}
