//! Levies add up, and nobody owes more than is taxable.

#![cfg(feature = "tax")]

use parva_econ::tax::{effective_rate, levy};
use parva_econ::{Error, Fx};

#[test]
fn what_is_above_the_exemption_is_taxed() {
    let bases = [Fx::from_int(5), Fx::from_int(30), Fx::from_int(10)];
    let due = levy(&bases, Fx::from_int(10), Fx::from_ratio(1, 4)).unwrap();
    assert_eq!(due.due, [Fx::ZERO, Fx::from_int(5), Fx::ZERO]);
    assert_eq!(due.total, Fx::from_int(5));
}

#[test]
fn small_bases_still_add_up() {
    let due = levy(&[Fx::from_raw(5); 4], Fx::ZERO, Fx::from_ratio(1, 10)).unwrap();
    assert_eq!(due.total, Fx::from_raw(2));
    assert_eq!(due.due.iter().sum::<Fx>(), due.total);
}

#[test]
fn efficiency_moves_the_rate_within_its_bounds() {
    let tenth = Fx::from_ratio(1, 10);
    let rate = |efficiency| effective_rate(tenth, efficiency).unwrap();
    assert_eq!(rate(Fx::from_ratio(1, 2)), Fx::from_ratio(3, 20));
    assert_eq!(rate(Fx::from_int(-3)), Fx::ZERO);
    assert_eq!(rate(Fx::from_int(30)), Fx::ONE);
}

#[test]
fn a_rate_outside_its_bounds_is_not_clamped_into_them() {
    assert!(matches!(
        effective_rate(Fx::from_int(5), Fx::ZERO),
        Err(Error::AboveOne { .. })
    ));
    // Two negatives would otherwise make a tax.
    assert!(matches!(
        effective_rate(Fx::from_ratio(-1, 10), Fx::from_int(-3)),
        Err(Error::Negative { .. })
    ));
}

#[test]
fn bad_inputs_are_refused() {
    assert!(matches!(
        levy(&[Fx::from_raw(-1)], Fx::ZERO, Fx::ONE),
        Err(Error::Negative { .. })
    ));
    assert!(matches!(
        levy(&[Fx::ONE], Fx::ZERO, Fx::from_int(2)),
        Err(Error::AboveOne { .. })
    ));
}
