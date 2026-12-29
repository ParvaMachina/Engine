//! Supply meets demand.

#![cfg(feature = "market")]

use parva_econ::market::{clear, match_orders};
use parva_econ::{Error, Fx};

#[test]
fn the_smaller_side_changes_hands() {
    let short = clear(Fx::from_int(30), Fx::from_int(40)).unwrap();
    assert_eq!(short.traded, Fx::from_int(30));
    assert_eq!(short.fill(), Fx::from_ratio(3, 4));
    assert_eq!(short.sold(), Fx::ONE);
    let glut = clear(Fx::from_int(40), Fx::from_int(30)).unwrap();
    assert_eq!(glut.fill(), Fx::ONE);
    assert_eq!(glut.sold(), Fx::from_ratio(3, 4));
}

#[test]
fn an_empty_side_trades_nothing() {
    let unasked = clear(Fx::ONE, Fx::ZERO).unwrap();
    assert_eq!((unasked.traded, unasked.fill()), (Fx::ZERO, Fx::ONE));
    let empty = clear(Fx::ZERO, Fx::ONE).unwrap();
    assert_eq!((empty.fill(), empty.sold()), (Fx::ZERO, Fx::ZERO));
    assert!(matches!(
        clear(Fx::from_raw(-1), Fx::ONE),
        Err(Error::Negative { .. })
    ));
}

#[test]
fn sellers_and_buyers_are_rationed_by_their_orders() {
    let offers = [Fx::from_int(10), Fx::from_int(30)];
    let bids = [Fx::from_int(15), Fx::from_int(5)];
    let matched = match_orders(&offers, &bids).unwrap();
    assert_eq!(matched.traded, Fx::from_int(20));
    assert_eq!(matched.sold, [Fx::from_int(5), Fx::from_int(15)]);
    assert_eq!(matched.bought, bids);
}
