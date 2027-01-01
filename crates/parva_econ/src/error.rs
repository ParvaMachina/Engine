//! What a primitive refuses.

use parva_det::Fx;
use parva_rules::ModifierError;
use parva_sim::{ApportionError, SystemError};

/// Why nothing was computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// An input that may not be below zero is.
    #[error("{what} {at} is negative: {value}")]
    Negative {
        /// Which input.
        what: &'static str,
        /// Its position in the list, `0` for a single value.
        at: usize,
        /// What it holds.
        value: Fx,
    },
    /// A rate or share that must lie within `0..=1` is above one.
    #[error("{what} {at} is {value}, above 1")]
    AboveOne {
        /// Which input.
        what: &'static str,
        /// Its position in the list, `0` for a single value.
        at: usize,
        /// What it holds.
        value: Fx,
    },
    /// More of a group moves than it has.
    #[error("{moved} move out of a group of {size}")]
    TooManyMoved {
        /// Those who move.
        moved: Fx,
        /// The size of the group.
        size: Fx,
    },
    /// Two lists that go together differ in length.
    #[error("{expected} entries are expected, {found} are given")]
    Length {
        /// The length of the first list.
        expected: usize,
        /// The length of the other one.
        found: usize,
    },
    /// A good outside a list of stocks, prices or fills.
    #[error("there is no good {0}")]
    UnknownGood(usize),
    /// A recipe side or a basket names a good twice.
    #[error("good {0} is listed twice")]
    RepeatedGood(usize),
    /// A recipe or a basket names a good with an amount that is not above zero.
    #[error("the amount of good {0} is not above zero")]
    EmptyAmount(usize),
    /// A result does not fit.
    #[error("an amount overflows")]
    Overflow,
    /// An amount could not be split.
    #[error(transparent)]
    Apportion(#[from] ApportionError),
    /// The modifiers of a price could not be stacked.
    #[error(transparent)]
    Modifier(#[from] ModifierError),
}

impl From<Error> for SystemError {
    fn from(error: Error) -> SystemError {
        SystemError::Failed(error.to_string())
    }
}

/// Refuses a value below zero.
#[cfg(any(
    feature = "basket",
    feature = "price",
    feature = "recipe",
    feature = "share"
))]
pub(crate) fn non_negative(what: &'static str, at: usize, value: Fx) -> Result<(), Error> {
    if value < Fx::ZERO {
        return Err(Error::Negative { what, at, value });
    }
    Ok(())
}

/// Refuses a value outside `0..=1`.
#[cfg(any(
    feature = "basket",
    feature = "population",
    feature = "price",
    feature = "tax"
))]
pub(crate) fn unit_interval(what: &'static str, at: usize, value: Fx) -> Result<(), Error> {
    non_negative(what, at, value)?;
    if value > Fx::ONE {
        return Err(Error::AboveOne { what, at, value });
    }
    Ok(())
}

/// The raw value of an amount computed in `i128`.
#[cfg(any(
    feature = "basket",
    feature = "price",
    feature = "recipe",
    feature = "share"
))]
pub(crate) fn fit(raw: i128) -> Result<Fx, Error> {
    i64::try_from(raw)
        .map(Fx::from_raw)
        .map_err(|_| Error::Overflow)
}
