//! Economic primitives (layer 2, ADR-024): pure functions from numbers to a plan.
//!
//! The crate holds no table, no system and no name of any thing that is traded or
//! of anyone who trades it. A game keeps its state in its own tables, calls these
//! functions while it decides, and writes the outcome to the ledger
//! ([`parva_sim::ledger`]) when it applies. Moving goods between places is
//! `parva_map::flow`, which this crate does not see: the game joins the two.
//!
//! One module and one cargo feature per primitive:
//!
//! | Module and feature | What it computes |
//! |---|---|
//! | `share` | an amount split over claims or rates, exactly |
//! | `recipe` | how often inputs can be turned into outputs; the scarcest input limits |
//! | `basket` | what a fixed mix of goods costs, how much of it a budget buys and how much of it was delivered |
//! | `population` | births and deaths, moves between groups, the split of what a group holds, the allocation of work |
//! | `market` | how supply meets demand |
//! | `price` | one step of a price towards its target, and why it is what it is |
//! | `tax` | what is due from a list of bases |
//!
//! # Rounding
//!
//! Amounts are [`Fx`] and never negative. Nothing here creates value by
//! rounding: parts of a whole add up to it exactly, a part of a claim never
//! exceeds the claim, inputs used are rounded up and never exceed the stock,
//! outputs, payments and dues are rounded down.
//!
//! # Errors
//!
//! Every function checks its inputs and returns an [`Error`] instead of
//! saturating, so a broken row costs its own plan and nothing is written.
//!
//! The crate root enforces the determinism rules of ADR-010.

#![deny(clippy::float_arithmetic)]

mod error;

#[cfg(feature = "basket")]
pub mod basket;
#[cfg(feature = "market")]
pub mod market;
#[cfg(feature = "population")]
pub mod population;
#[cfg(feature = "price")]
pub mod price;
#[cfg(feature = "recipe")]
pub mod recipe;
#[cfg(feature = "share")]
pub mod share;
#[cfg(feature = "tax")]
pub mod tax;

pub use error::Error;
pub use parva_det::Fx;

/// An amount of one good, named by its index in the game's lists of stocks,
/// prices and demands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoodAmount {
    /// The index of the good.
    pub good: usize,
    /// How much of it.
    pub amount: Fx,
}
