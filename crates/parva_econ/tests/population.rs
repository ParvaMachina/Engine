//! Population: the dead and the leavers come out of their own groups, arrivals
//! equal departures, and work is shared out without exceeding either side.

#![cfg(feature = "population")]

use parva_econ::population::{change, employ, migrate, split_holding};
use parva_econ::{Error, Fx};
use proptest::prelude::*;

fn ints(values: &[i64]) -> Vec<Fx> {
    values.iter().copied().map(Fx::from_int).collect()
}

fn sum(values: &[Fx]) -> Fx {
    values.iter().sum()
}

#[test]
fn births_and_deaths_follow_the_rates_of_each_group() {
    let step = change(
        &ints(&[100, 200]),
        &[Fx::from_ratio(1, 10), Fx::ZERO],
        &[Fx::from_ratio(1, 4), Fx::ONE],
    )
    .unwrap();
    assert_eq!(step.born, ints(&[10, 0]));
    assert_eq!(step.died, ints(&[25, 200]));
    assert!(matches!(
        change(&ints(&[1]), &[Fx::ZERO], &[Fx::from_int(2)]),
        Err(Error::AboveOne { .. })
    ));
}

#[test]
fn those_who_leave_arrive_by_the_pull_of_each_destination() {
    let half = Fx::from_ratio(1, 2);
    let moved = migrate(&ints(&[100, 20]), &[half, half], &ints(&[1, 2, 0])).unwrap();
    assert_eq!(moved.left, ints(&[50, 10]));
    assert_eq!(moved.arrived, ints(&[20, 40, 0]));
}

#[test]
fn nobody_leaves_when_nothing_pulls() {
    let moved = migrate(&ints(&[100]), &[Fx::ONE], &ints(&[0, 0])).unwrap();
    assert_eq!(moved.left, ints(&[0]));
    assert_eq!(moved.arrived, ints(&[0, 0]));
    let nowhere = migrate(&ints(&[100]), &[Fx::ONE], &[]).unwrap();
    assert_eq!(nowhere.left, ints(&[0]));
}

#[test]
fn leavers_take_their_share_of_what_the_group_holds() {
    let held = Fx::from_int(10);
    let size = Fx::from_int(3);
    assert_eq!(split_holding(held, Fx::ZERO, size), Ok(Fx::ZERO));
    assert_eq!(split_holding(held, Fx::ONE, size), Ok(Fx::from_raw(33_333)));
    assert_eq!(split_holding(held, size, size), Ok(held));
    assert_eq!(split_holding(held, Fx::ZERO, Fx::ZERO), Ok(Fx::ZERO));
    assert!(matches!(
        split_holding(held, Fx::from_int(4), size),
        Err(Error::TooManyMoved { .. })
    ));
}

#[test]
fn work_is_shared_out_by_workers_and_by_posts() {
    // More workers than posts: every post is full.
    let work = employ(&ints(&[30, 90]), &ints(&[20, 20])).unwrap();
    assert_eq!(work.employed, ints(&[10, 30]));
    assert_eq!(work.filled, ints(&[20, 20]));
    assert_eq!(work.total, Fx::from_int(40));
    // More posts than workers: everyone is at work.
    let work = employ(&ints(&[10]), &ints(&[30, 10])).unwrap();
    assert_eq!(work.employed, ints(&[10]));
    assert_eq!(sum(&work.filled), Fx::from_int(10));
}

proptest! {
    #[test]
    fn migration_moves_people_and_makes_none(
        rows in prop::collection::vec((0i64..1_000_000_000, 0i64..=10_000), 0..30),
        pulls in prop::collection::vec(0i64..100_000, 0..10),
    ) {
        let sizes: Vec<Fx> = rows.iter().map(|row| Fx::from_raw(row.0)).collect();
        let rates: Vec<Fx> = rows.iter().map(|row| Fx::from_raw(row.1)).collect();
        let pulls: Vec<Fx> = pulls.into_iter().map(Fx::from_raw).collect();
        let moved = migrate(&sizes, &rates, &pulls).unwrap();
        prop_assert_eq!(sum(&moved.left), sum(&moved.arrived));
        prop_assert!(moved.left.iter().zip(&sizes).all(|(left, size)| left <= size));
    }
}
