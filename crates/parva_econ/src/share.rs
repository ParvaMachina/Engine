//! Sharing out: an amount split over claims, or taken from values at rates.
//!
//! [`apportion`] (of the ledger) splits a whole in proportion to weights, so that
//! the parts add up to it exactly. On top of it, [`fill`] serves claims from what
//! there is and [`meet`] matches two lists of claims; [`portions`] takes a part
//! of each of many values without losing the small ones to rounding.

use parva_det::{Fx, fx::SCALE};
pub use parva_sim::{ApportionError, apportion};

use crate::Error;
use crate::error::{fit, non_negative};

/// Claims served from what there is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fill {
    /// What each claim gets, at most the claim.
    pub parts: Vec<Fx>,
    /// The sum of the parts.
    pub total: Fx,
}

/// Two lists of claims served from each other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meet {
    /// The parts of the first list, at most its claims.
    pub first: Vec<Fx>,
    /// The parts of the second list, at most its claims.
    pub second: Vec<Fx>,
    /// What each list adds up to: the smaller of the two sums of claims.
    pub total: Fx,
}

/// A part of each of a list of values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Portions {
    /// The part of each value.
    pub parts: Vec<Fx>,
    /// The sum of the parts.
    pub total: Fx,
}

fn sum_of(what: &'static str, values: &[Fx]) -> Result<i128, Error> {
    let mut sum = 0i128;
    for (at, value) in values.iter().enumerate() {
        non_negative(what, at, *value)?;
        sum += i128::from(value.raw());
    }
    Ok(sum)
}

/// Every claim in full when `available` covers them all, else `available` split
/// in proportion to the claims (the earlier claim first among equal remainders).
///
/// # Errors
///
/// [`Error::Negative`].
pub fn fill(available: Fx, claims: &[Fx]) -> Result<Fill, Error> {
    non_negative("available", 0, available)?;
    let wanted = sum_of("claim", claims)?;
    let total = fit(wanted.min(i128::from(available.raw())))?;
    Ok(Fill {
        parts: apportion(total, claims)?,
        total,
    })
}

/// Matches two sides: both move the smaller of their sums, each split in
/// proportion to its own claims. The larger side is rationed, the smaller one is
/// served in full.
///
/// # Errors
///
/// [`Error::Negative`], and [`Error::Overflow`] when the smaller sum does not fit.
pub fn meet(first: &[Fx], second: &[Fx]) -> Result<Meet, Error> {
    let total = fit(sum_of("first claim", first)?.min(sum_of("second claim", second)?))?;
    Ok(Meet {
        first: apportion(total, first)?,
        second: apportion(total, second)?,
        total,
    })
}

/// `values[i] * rates[i]` for every `i`, such that the parts add up to the sum of
/// the exact products rounded down: what each part loses to rounding goes to the
/// parts that lost the most (the earlier first among equal ones) instead of being
/// lost by all of them. With rates of at most one no part exceeds its value.
///
/// # Errors
///
/// [`Error::Length`], [`Error::Negative`] and [`Error::Overflow`].
pub fn portions(values: &[Fx], rates: &[Fx]) -> Result<Portions, Error> {
    if values.len() != rates.len() {
        return Err(Error::Length {
            expected: values.len(),
            found: rates.len(),
        });
    }
    for (at, rate) in rates.iter().enumerate() {
        non_negative("rate", at, *rate)?;
    }
    portions_by(values, |at| rates[at])
}

/// [`portions`] with one rate for every value.
///
/// # Errors
///
/// [`Error::Negative`] and [`Error::Overflow`].
pub fn portions_at(values: &[Fx], rate: Fx) -> Result<Portions, Error> {
    non_negative("rate", 0, rate)?;
    portions_by(values, |_| rate)
}

/// The rates are not negative.
fn portions_by(values: &[Fx], rate: impl Fn(usize) -> Fx) -> Result<Portions, Error> {
    let scale = i128::from(SCALE);
    let mut parts = Vec::with_capacity(values.len());
    let mut remainders = Vec::with_capacity(values.len());
    let mut exact = 0i128;
    let mut whole = 0i128;
    for (at, value) in values.iter().enumerate() {
        non_negative("value", at, *value)?;
        // Scale 10^8; both factors fit in 63 bits, so the product fits.
        let product = i128::from(value.raw()) * i128::from(rate(at).raw());
        exact = exact.checked_add(product).ok_or(Error::Overflow)?;
        whole += product / scale;
        parts.push(product / scale);
        remainders.push((product % scale, at));
    }
    let total = exact / scale;
    // Fewer units are left than there are parts with a remainder.
    let left = usize::try_from(total - whole).map_err(|_| Error::Overflow)?;
    if left > 0 {
        remainders.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for (_, at) in remainders.into_iter().take(left) {
            parts[at] += 1;
        }
    }
    Ok(Portions {
        parts: parts.into_iter().map(fit).collect::<Result<_, _>>()?,
        total: fit(total)?,
    })
}
