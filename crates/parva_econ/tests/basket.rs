//! Baskets: a payment never exceeds the budget, and what arrives is weighed by
//! value.

#![cfg(feature = "basket")]

use parva_econ::basket::{Basket, Order, afford};
use parva_econ::{Error, Fx, GoodAmount};
use proptest::prelude::*;

fn item(good: usize, amount: Fx) -> GoodAmount {
    GoodAmount { good, amount }
}

/// Two of good 0 and one of good 1.
fn basket() -> Basket {
    Basket::new(vec![item(0, Fx::from_int(2)), item(1, Fx::ONE)]).unwrap()
}

#[test]
fn a_budget_buys_a_share_of_the_wanted_units() {
    let prices = [Fx::from_int(3), Fx::from_int(4)];
    let cost = basket().cost(&prices).unwrap();
    assert_eq!(cost, Fx::from_int(10));
    let order = afford(Fx::from_int(8), Fx::from_int(20), cost).unwrap();
    assert_eq!(
        order,
        Order {
            units: Fx::from_int(2),
            share: Fx::from_ratio(1, 4),
        }
    );
    let mut demand = [Fx::ONE, Fx::ZERO];
    basket().add_demand(order.units, &mut demand).unwrap();
    assert_eq!(demand, [Fx::from_int(5), Fx::from_int(2)]);
}

#[test]
fn free_goods_and_empty_orders_are_fully_met() {
    let free = afford(Fx::from_int(3), Fx::ZERO, Fx::ZERO).unwrap();
    assert_eq!(free.units, Fx::from_int(3));
    assert_eq!(free.share, Fx::ONE);
    let none = afford(Fx::ZERO, Fx::ZERO, Fx::ONE).unwrap();
    assert_eq!((none.units, none.share), (Fx::ZERO, Fx::ONE));
}

#[test]
fn delivery_is_weighed_by_value() {
    let prices = [Fx::from_int(3), Fx::from_int(4)];
    // Good 0 (value 6 of 10) arrives in full, good 1 (value 4) half.
    let delivery = basket()
        .delivered(&prices, &[Fx::ONE, Fx::from_ratio(1, 2)])
        .unwrap();
    assert_eq!(delivery.cost, Fx::from_int(8));
    assert_eq!(delivery.met, Fx::from_ratio(8, 10));
}

#[test]
fn without_prices_the_amounts_weigh() {
    let delivery = basket()
        .delivered(&[Fx::ZERO, Fx::ZERO], &[Fx::ZERO, Fx::ONE])
        .unwrap();
    assert_eq!(delivery.cost, Fx::ZERO);
    assert_eq!(delivery.met, Fx::from_raw(3_333));
    let empty = Basket::new(Vec::new()).unwrap();
    assert_eq!(empty.delivered(&[], &[]).unwrap().met, Fx::ONE);
}

#[test]
fn a_payment_rounds_after_the_multiplication() {
    // A unit costs 0.00009: below the last decimal place.
    let basket = Basket::new(vec![item(0, Fx::from_ratio(1, 1_000))]).unwrap();
    let prices = [Fx::from_ratio(9, 100)];
    let delivery = basket.delivered(&prices, &[Fx::ONE]).unwrap();
    assert_eq!(delivery.cost, Fx::ZERO);
    assert_eq!(
        delivery.payment(Fx::from_int(1_000_000)),
        Ok(Fx::from_int(90))
    );
    assert!(matches!(
        delivery.payment(Fx::from_raw(-1)),
        Err(Error::Negative { .. })
    ));
}

#[test]
fn what_does_not_fit_is_an_error() {
    let huge = Basket::new(vec![item(0, Fx::MAX)]).unwrap();
    assert_eq!(huge.cost(&[Fx::MAX]), Err(Error::Overflow));
    assert_eq!(huge.delivered(&[Fx::MAX], &[Fx::ONE]), Err(Error::Overflow));
    let delivery = basket()
        .delivered(&[Fx::ONE, Fx::ONE], &[Fx::ONE, Fx::ONE])
        .unwrap();
    assert_eq!(delivery.payment(Fx::MAX), Err(Error::Overflow));
    // The second good overflows: the first one is not added either.
    let mut demand = [Fx::ZERO, Fx::MAX];
    assert_eq!(
        basket().add_demand(Fx::ONE, &mut demand),
        Err(Error::Overflow)
    );
    assert_eq!(demand, [Fx::ZERO, Fx::MAX]);
}

#[test]
fn a_negative_demand_is_refused() {
    let mut demand = [Fx::ZERO, Fx::from_int(-5)];
    assert!(matches!(
        basket().add_demand(Fx::from_int(10), &mut demand),
        Err(Error::Negative { at: 1, .. })
    ));
    assert_eq!(demand, [Fx::ZERO, Fx::from_int(-5)]);
}

#[test]
fn bad_inputs_are_refused_and_leave_the_demand_alone() {
    assert_eq!(
        Basket::new(vec![item(0, Fx::ONE), item(0, Fx::ONE)]),
        Err(Error::RepeatedGood(0))
    );
    assert_eq!(basket().cost(&[Fx::ONE]), Err(Error::UnknownGood(1)));
    assert!(matches!(
        basket().delivered(&[Fx::ONE, Fx::ONE], &[Fx::ONE, Fx::from_int(2)]),
        Err(Error::AboveOne { at: 1, .. })
    ));
    let mut demand = [Fx::ONE];
    assert_eq!(
        basket().add_demand(Fx::ONE, &mut demand),
        Err(Error::UnknownGood(1))
    );
    assert_eq!(demand, [Fx::ONE]);
}

proptest! {
    #[test]
    fn what_is_paid_never_exceeds_the_budget(
        goods in prop::collection::vec((1i64..100_000, 0i64..10_000_000, 0i64..=10_000), 1..6),
        wanted in 0i64..1_000_000_000,
        budget in 0i64..1_000_000_000_000,
    ) {
        let items = goods
            .iter()
            .enumerate()
            .map(|(good, row)| item(good, Fx::from_raw(row.0)))
            .collect();
        let basket = Basket::new(items).unwrap();
        let prices: Vec<Fx> = goods.iter().map(|row| Fx::from_raw(row.1)).collect();
        let fills: Vec<Fx> = goods.iter().map(|row| Fx::from_raw(row.2)).collect();
        let cost = basket.cost(&prices).unwrap();
        let order = afford(Fx::from_raw(wanted), Fx::from_raw(budget), cost).unwrap();
        let delivery = basket.delivered(&prices, &fills).unwrap();
        prop_assert!(order.units <= Fx::from_raw(wanted));
        prop_assert!(order.share <= Fx::ONE && delivery.met <= Fx::ONE);
        prop_assert!(delivery.cost <= cost);
        let payment = delivery.payment(order.units).unwrap();
        prop_assert!(order.units * delivery.cost <= payment);
        prop_assert!(payment <= Fx::from_raw(budget));
    }
}
