//! Consumption: a fixed mix of goods, what it costs, how much of it a budget
//! buys and how much of it arrived.
//!
//! A [`Basket`] is what one unit of a buyer (a head, a household) asks of every
//! good. Its cost is worked out **once** for all buyers who share it, as is what
//! of it can be delivered, so that a buyer's own row needs one [`afford`] and no
//! loop over goods:
//!
//! 1. per market and basket: [`Basket::cost`];
//! 2. per buyer: [`afford`], and the units are added up;
//! 3. per basket: [`Basket::add_demand`] with the sum of the units; the goods are
//!    then cleared, which gives the share of each demand that is met;
//! 4. per basket: [`Basket::delivered`] with those shares;
//! 5. per buyer: it pays [`delivery.payment(order.units)`](Delivery::payment)
//!    and its need is met by `order.share * delivery.met`.
//!
//! A payment made this way never exceeds the budget. A game without money rations
//! the same way: the units are what each buyer is entitled to, and prices of one
//! weigh the goods by their amounts.
//!
//! # The size of a unit
//!
//! [`Basket::cost`] is one unit's cost in the four decimals of [`Fx`], rounded up,
//! and it is what [`afford`] divides the budget by: a unit that costs `0.00011`
//! is ordered as if it cost `0.0002`. Choose a unit large enough (a thousand
//! heads rather than one) for its cost to be far above `0.0001`. The payment does
//! not have this problem: it multiplies by the units before it rounds.

use parva_det::{Fx, fx::SCALE};

use crate::error::{fit, non_negative, unit_interval};
use crate::{Error, GoodAmount};

/// What one unit of a buyer asks of every good.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Basket {
    items: Vec<GoodAmount>,
}

/// What a budget buys ([`afford`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    /// Units of the basket ordered.
    pub units: Fx,
    /// The share of the wanted units, `1` when nothing was wanted.
    pub share: Fx,
}

/// What of one unit of a basket arrives ([`Basket::delivered`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// What the delivered part of a unit costs, rounded down: at most
    /// [`Basket::cost`]. To charge for many units use [`Delivery::payment`],
    /// which does not multiply this rounding by their number.
    pub cost: Fx,
    /// The share of the unit's value that is delivered.
    pub met: Fx,
    /// The exact cost of the delivered part of a unit, at scale 10^12.
    exact: i128,
}

impl Delivery {
    /// What `units` units pay for what arrives, rounded down once, after the
    /// multiplication. For the units of an [`Order`] at the cost of the same
    /// basket and prices it does not exceed the budget.
    ///
    /// # Errors
    ///
    /// [`Error::Negative`] and [`Error::Overflow`].
    pub fn payment(&self, units: Fx) -> Result<Fx, Error> {
        non_negative("units", 0, units)?;
        let scale = i128::from(SCALE);
        let product = self
            .exact
            .checked_mul(i128::from(units.raw()))
            .ok_or(Error::Overflow)?;
        fit(product / (scale * scale * scale))
    }
}

/// How many of `wanted` units a `budget` buys at `unit_cost` each. Everything is
/// affordable at a cost of zero.
///
/// # Errors
///
/// [`Error::Negative`].
pub fn afford(wanted: Fx, budget: Fx, unit_cost: Fx) -> Result<Order, Error> {
    non_negative("wanted", 0, wanted)?;
    non_negative("budget", 0, budget)?;
    non_negative("unit cost", 0, unit_cost)?;
    let units = if unit_cost == Fx::ZERO {
        wanted
    } else {
        // Rounded down, so `units * unit_cost` is at most the budget.
        wanted.min(budget / unit_cost)
    };
    let share = if wanted == Fx::ZERO {
        Fx::ONE
    } else {
        units / wanted
    };
    Ok(Order { units, share })
}

impl Basket {
    /// A basket of `items`, per unit.
    ///
    /// # Errors
    ///
    /// [`Error::EmptyAmount`] and [`Error::RepeatedGood`].
    pub fn new(items: Vec<GoodAmount>) -> Result<Basket, Error> {
        for (at, item) in items.iter().enumerate() {
            if item.amount <= Fx::ZERO {
                return Err(Error::EmptyAmount(item.good));
            }
            if items[..at].iter().any(|other| other.good == item.good) {
                return Err(Error::RepeatedGood(item.good));
            }
        }
        Ok(Basket { items })
    }

    /// What one unit asks for.
    pub fn items(&self) -> &[GoodAmount] {
        &self.items
    }

    /// What one unit costs at `prices` (by good index), rounded up.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownGood`], [`Error::Negative`] and [`Error::Overflow`].
    pub fn cost(&self, prices: &[Fx]) -> Result<Fx, Error> {
        let mut sum = 0i128;
        for item in &self.items {
            let price = *prices.get(item.good).ok_or(Error::UnknownGood(item.good))?;
            non_negative("price", item.good, price)?;
            let value = i128::from(item.amount.raw()) * i128::from(price.raw());
            sum = sum.checked_add(value).ok_or(Error::Overflow)?;
        }
        let scale = i128::from(SCALE);
        fit(sum / scale + i128::from(sum % scale != 0))
    }

    /// Adds what `units` units ask of every good to `demand` (by good index),
    /// rounded down. `demand` is left as it was on an error.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownGood`], [`Error::Negative`] and [`Error::Overflow`].
    pub fn add_demand(&self, units: Fx, demand: &mut [Fx]) -> Result<(), Error> {
        non_negative("units", 0, units)?;
        let asked = |item: &GoodAmount, demand: &[Fx]| -> Result<Fx, Error> {
            let held = *demand.get(item.good).ok_or(Error::UnknownGood(item.good))?;
            non_negative("demand", item.good, held)?;
            let value = i128::from(item.amount.raw()) * i128::from(units.raw());
            fit(i128::from(held.raw()) + value / i128::from(SCALE))
        };
        for item in &self.items {
            asked(item, demand)?;
        }
        for item in &self.items {
            demand[item.good] = asked(item, demand)?;
        }
        Ok(())
    }

    /// What of one unit arrives when the demand for each good is met by the share
    /// `fills[good]`, weighed by what each good costs at `prices`. When all of
    /// the basket's prices are zero the goods are weighed by their amounts.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownGood`], [`Error::Negative`], [`Error::AboveOne`] for a
    /// fill and [`Error::Overflow`].
    pub fn delivered(&self, prices: &[Fx], fills: &[Fx]) -> Result<Delivery, Error> {
        // Sums at scale 10^8 (asked) and 10^12 (arrived).
        let (mut asked, mut arrived) = (0i128, 0i128);
        let (mut amounts, mut amounts_arrived) = (0i128, 0i128);
        for item in &self.items {
            let price = *prices.get(item.good).ok_or(Error::UnknownGood(item.good))?;
            non_negative("price", item.good, price)?;
            let fill = *fills.get(item.good).ok_or(Error::UnknownGood(item.good))?;
            unit_interval("fill", item.good, fill)?;
            let amount = i128::from(item.amount.raw());
            let value = amount * i128::from(price.raw());
            let fill = i128::from(fill.raw());
            asked = asked.checked_add(value).ok_or(Error::Overflow)?;
            arrived = value
                .checked_mul(fill)
                .and_then(|part| arrived.checked_add(part))
                .ok_or(Error::Overflow)?;
            amounts += amount;
            amounts_arrived += amount * fill;
        }
        let scale = i128::from(SCALE);
        let met = if asked > 0 {
            arrived / asked
        } else if amounts > 0 {
            amounts_arrived / amounts
        } else {
            scale
        };
        Ok(Delivery {
            cost: fit(arrived / (scale * scale))?,
            met: fit(met)?,
            exact: arrived,
        })
    }
}
