//! People in groups: births and deaths, moves between groups, what goes with
//! those who leave, and who works where.
//!
//! The groups are rows of the game's own table and the rates are the game's
//! formulas. Births and deaths are best computed over many groups at once (a
//! market, a province): the parts add up to the total of the exact products, so
//! small groups are not held still by rounding ([`portions`]).
//! A head count is a balance like any other, so births come from outside the
//! world, deaths go there and a move is a transfer.

use parva_det::Fx;

use crate::Error;
use crate::error::{fit, non_negative, unit_interval};
use crate::share::{apportion, meet, portions};

/// What one step does to the size of each group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Born in each group.
    pub born: Vec<Fx>,
    /// Died in each group, at most its size.
    pub died: Vec<Fx>,
}

/// Who leaves and where they arrive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Migration {
    /// What leaves each group, at most its size.
    pub left: Vec<Fx>,
    /// What arrives at each destination; adds up to what left.
    pub arrived: Vec<Fx>,
}

/// Work shared out between those who seek it and the posts that offer it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// The employed of each group of workers, at most its workers.
    pub employed: Vec<Fx>,
    /// The workers of each post, at most its size.
    pub filled: Vec<Fx>,
    /// All employed; also all filled places.
    pub total: Fx,
}

fn shares(what: &'static str, rates: &[Fx]) -> Result<(), Error> {
    for (at, rate) in rates.iter().enumerate() {
        unit_interval(what, at, *rate)?;
    }
    Ok(())
}

/// Births at `birth_rates` and deaths at `death_rates`, both of the sizes before
/// the step.
///
/// # Errors
///
/// [`Error::Length`], [`Error::Negative`], [`Error::AboveOne`] for a death rate
/// and [`Error::Overflow`].
pub fn change(sizes: &[Fx], birth_rates: &[Fx], death_rates: &[Fx]) -> Result<Change, Error> {
    shares("death rate", death_rates)?;
    Ok(Change {
        born: portions(sizes, birth_rates)?.parts,
        died: portions(sizes, death_rates)?.parts,
    })
}

/// Takes `leave_rates` of each group and splits those who leave over the
/// destinations in proportion to their `pulls`. Nobody leaves when no
/// destination pulls. A group may also be a destination; the two amounts then net
/// out in the ledger.
///
/// # Errors
///
/// [`Error::Length`], [`Error::Negative`], [`Error::AboveOne`] for a rate and
/// [`Error::Overflow`].
pub fn migrate(sizes: &[Fx], leave_rates: &[Fx], pulls: &[Fx]) -> Result<Migration, Error> {
    shares("leave rate", leave_rates)?;
    let mut pulled = false;
    for (at, pull) in pulls.iter().enumerate() {
        non_negative("pull", at, *pull)?;
        pulled |= *pull > Fx::ZERO;
    }
    let mut leaving = portions(sizes, leave_rates)?;
    if !pulled {
        leaving.parts.fill(Fx::ZERO);
        leaving.total = Fx::ZERO;
    }
    Ok(Migration {
        left: leaving.parts,
        arrived: apportion(leaving.total, pulls)?,
    })
}

/// What `moved` of the `size` members of a group take of what the group `held`:
/// the same share, rounded down, and all of it when everyone goes.
///
/// # Errors
///
/// [`Error::Negative`], and [`Error::TooManyMoved`] when more move than there
/// are.
pub fn split_holding(held: Fx, moved: Fx, size: Fx) -> Result<Fx, Error> {
    non_negative("holding", 0, held)?;
    non_negative("moved", 0, moved)?;
    non_negative("size", 0, size)?;
    if moved > size {
        return Err(Error::TooManyMoved { moved, size });
    }
    if moved == Fx::ZERO {
        return Ok(Fx::ZERO);
    }
    if moved == size {
        return Ok(held);
    }
    fit(i128::from(held.raw()) * i128::from(moved.raw()) / i128::from(size.raw()))
}

/// Allocates work: as many are employed as there are both `workers` and `posts`
/// for, split over the groups of workers in proportion to their workers and over
/// the posts in proportion to their sizes.
///
/// # Errors
///
/// [`Error::Negative`] and [`Error::Overflow`].
pub fn employ(workers: &[Fx], posts: &[Fx]) -> Result<Work, Error> {
    let met = meet(workers, posts)?;
    Ok(Work {
        employed: met.first,
        filled: met.second,
        total: met.total,
    })
}
