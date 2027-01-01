//! Levies: what is due from a list of bases.
//!
//! A game says what the base of each payer is (an income, a stock), what is
//! exempt and at what rate; [`levy`] says what each owes. The dues add up to the
//! total of the exact products rounded down, and no payer owes more than its
//! base above the exemption. Moving the dues, under a reason of the game's, is a
//! ledger posting.

use parva_det::Fx;

use crate::Error;
use crate::error::{non_negative, unit_interval};
use crate::share::portions_at;

/// What is due.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Levy {
    /// What each payer owes.
    pub due: Vec<Fx>,
    /// The sum of the dues.
    pub total: Fx,
}

/// `rate * (1 + efficiency)`, held within `0..=1`: a rate a collector's
/// efficiency raises or, when negative, lowers. The rate itself must lie within
/// `0..=1` as for [`levy`]; only what the efficiency does to it is clamped.
///
/// # Errors
///
/// [`Error::Negative`] and [`Error::AboveOne`] for the rate.
pub fn effective_rate(rate: Fx, efficiency: Fx) -> Result<Fx, Error> {
    unit_interval("rate", 0, rate)?;
    Ok((rate * (Fx::ONE + efficiency)).clamp(Fx::ZERO, Fx::ONE))
}

/// Takes `rate` of what each of `bases` holds above `exempt`.
///
/// # Errors
///
/// [`Error::Negative`], [`Error::AboveOne`] for the rate and [`Error::Overflow`].
pub fn levy(bases: &[Fx], exempt: Fx, rate: Fx) -> Result<Levy, Error> {
    non_negative("exemption", 0, exempt)?;
    unit_interval("rate", 0, rate)?;
    let mut taxable = Vec::with_capacity(bases.len());
    for (at, base) in bases.iter().enumerate() {
        non_negative("base", at, *base)?;
        taxable.push((*base - exempt).max(Fx::ZERO));
    }
    let due = portions_at(&taxable, rate)?;
    Ok(Levy {
        due: due.parts,
        total: due.total,
    })
}
