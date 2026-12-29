//! How supply meets demand.
//!
//! A game adds up what is offered and what is asked of each good in one market
//! and [`clear`]s it: the smaller of the two changes hands, and each buyer gets
//! the same share of what it asked for. Who is paid follows from
//! [`apportion`](crate::share::apportion) over what each seller supplied, or from
//! [`match_orders`], which also says what each side sold and bought.

use parva_det::Fx;

use crate::Error;
use crate::error::non_negative;
use crate::share::meet;

/// One good in one market.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clearing {
    /// What was offered.
    pub supply: Fx,
    /// What was asked for.
    pub demand: Fx,
    /// What changes hands: the smaller of the two.
    pub traded: Fx,
}

/// Every order of one good, matched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Matching {
    /// What each seller sells, at most its offer.
    pub sold: Vec<Fx>,
    /// What each buyer gets, at most its bid.
    pub bought: Vec<Fx>,
    /// All sold; also all bought.
    pub traded: Fx,
}

impl Clearing {
    /// The share of the demand that is met, rounded down; `1` without demand.
    pub fn fill(&self) -> Fx {
        if self.demand == Fx::ZERO {
            Fx::ONE
        } else {
            self.traded / self.demand
        }
    }

    /// The share of the supply that is sold, rounded down; `0` without supply.
    pub fn sold(&self) -> Fx {
        if self.supply == Fx::ZERO {
            Fx::ZERO
        } else {
            self.traded / self.supply
        }
    }
}

/// Clears one good.
///
/// # Errors
///
/// [`Error::Negative`].
pub fn clear(supply: Fx, demand: Fx) -> Result<Clearing, Error> {
    non_negative("supply", 0, supply)?;
    non_negative("demand", 0, demand)?;
    Ok(Clearing {
        supply,
        demand,
        traded: supply.min(demand),
    })
}

/// Matches the offers of the sellers with the bids of the buyers: the side with
/// less in all is served in full, the other in proportion to its orders.
///
/// # Errors
///
/// [`Error::Negative`] and [`Error::Overflow`].
pub fn match_orders(offers: &[Fx], bids: &[Fx]) -> Result<Matching, Error> {
    let met = meet(offers, bids)?;
    Ok(Matching {
        sold: met.first,
        bought: met.second,
        traded: met.total,
    })
}
