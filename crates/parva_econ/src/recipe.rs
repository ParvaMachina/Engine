//! Production and transformation: a recipe run as often as is wanted and as the
//! scarcest of its inputs allows.
//!
//! A [`Recipe`] says what one run takes and what it gives. [`Recipe::run`] works
//! out how many runs (a fraction of one is a run too) the stock allows, and what
//! to take from it and add to it. A recipe without inputs draws from outside, one
//! without outputs only consumes. Producers that share a stock run one after
//! another, each against what the ones before have left.

use parva_det::{Fx, fx::SCALE};

use crate::error::{fit, non_negative};
use crate::{Error, GoodAmount};

/// What one run takes and gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recipe {
    inputs: Vec<GoodAmount>,
    outputs: Vec<GoodAmount>,
}

/// How often a recipe runs against a stock ([`Recipe::run`]).
#[derive(Clone, Copy, Debug)]
pub struct Run<'a> {
    recipe: &'a Recipe,
    times: Fx,
    scarcest: Option<usize>,
}

/// Amounts above zero, each good once.
fn check_side(side: &[GoodAmount]) -> Result<(), Error> {
    for (at, item) in side.iter().enumerate() {
        if item.amount <= Fx::ZERO {
            return Err(Error::EmptyAmount(item.good));
        }
        if side[..at].iter().any(|other| other.good == item.good) {
            return Err(Error::RepeatedGood(item.good));
        }
    }
    Ok(())
}

fn stock_of(stock: &[Fx], good: usize) -> Result<Fx, Error> {
    let held = *stock.get(good).ok_or(Error::UnknownGood(good))?;
    non_negative("stock", good, held)?;
    Ok(held)
}

impl Recipe {
    /// A recipe taking `inputs` and giving `outputs`, per run. A good may be both.
    ///
    /// # Errors
    ///
    /// [`Error::EmptyAmount`] and [`Error::RepeatedGood`].
    pub fn new(inputs: Vec<GoodAmount>, outputs: Vec<GoodAmount>) -> Result<Recipe, Error> {
        check_side(&inputs)?;
        check_side(&outputs)?;
        Ok(Recipe { inputs, outputs })
    }

    /// What one run takes.
    pub fn inputs(&self) -> &[GoodAmount] {
        &self.inputs
    }

    /// What one run gives.
    pub fn outputs(&self) -> &[GoodAmount] {
        &self.outputs
    }

    /// Runs the recipe `wanted` times, or as often as `stock` (by good index)
    /// holds every input for.
    ///
    /// # Errors
    ///
    /// [`Error::Negative`] for `wanted` or the stock of an input,
    /// [`Error::UnknownGood`] for a good `stock` has no entry for, and
    /// [`Error::Overflow`] when an output does not fit.
    pub fn run(&self, wanted: Fx, stock: &[Fx]) -> Result<Run<'_>, Error> {
        non_negative("wanted", 0, wanted)?;
        let scale = i128::from(SCALE);
        let mut times = wanted;
        let mut scarcest = None;
        for input in &self.inputs {
            let held = stock_of(stock, input.good)?;
            // Runs the stock is enough for, rounded down. Saturates far above `wanted`.
            let enough = held / input.amount;
            if enough < times {
                times = enough;
                scarcest = Some(input.good);
            }
        }
        for output in &self.outputs {
            if output.good >= stock.len() {
                return Err(Error::UnknownGood(output.good));
            }
            fit(i128::from(output.amount.raw()) * i128::from(times.raw()) / scale)?;
        }
        Ok(Run {
            recipe: self,
            times,
            scarcest,
        })
    }
}

impl<'a> Run<'a> {
    /// How many runs: at most what was wanted.
    pub fn times(&self) -> Fx {
        self.times
    }

    /// The input that held the runs below what was wanted; the earlier one among
    /// equally scarce ones.
    pub fn scarcest(&self) -> Option<usize> {
        self.scarcest
    }

    /// What to take from the stock: rounded up, and never more than it holds.
    pub fn used(&self) -> impl Iterator<Item = GoodAmount> + 'a {
        let times = i128::from(self.times.raw());
        self.recipe.inputs.iter().map(move |input| {
            let product = i128::from(input.amount.raw()) * times;
            let scale = i128::from(SCALE);
            let raw = (product + scale - 1) / scale;
            GoodAmount {
                good: input.good,
                // At most the stock: `times` is at most stock / amount.
                amount: Fx::from_raw(i64::try_from(raw).unwrap_or(i64::MAX)),
            }
        })
    }

    /// What to add to the stock, rounded down.
    pub fn made(&self) -> impl Iterator<Item = GoodAmount> + 'a {
        let times = self.times;
        self.recipe.outputs.iter().map(move |output| GoodAmount {
            good: output.good,
            // `run` checked that it fits.
            amount: output.amount * times,
        })
    }
}
