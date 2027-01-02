//! Births, deaths and moves: how well a cohort was served decides how it grows,
//! and the destitute move within their market to where they are served best,
//! with their share of what they hold. A cohort that grew brings new gold into
//! the world.

use parva_det::Fx;
use parva_econ::population::{change, migrate, split_holding};
use parva_econ::share::apportion;
use parva_sim::SystemError;

use super::cycle::Cycle;
use super::tables::CohortTable;
use super::{BORN, DIED, GOLD, HEADS_PER_LOT, MINTED, MOVED, PERSON, over_cycle, share_over_cycle};

/// Births per head and month of a cohort with its needs met.
const BIRTHS: Fx = Fx::from_raw(15);
/// Deaths per head and month of a cohort with its needs met.
const DEATHS: Fx = Fx::from_raw(8);
/// Further deaths per head and month of a cohort with none of its needs met.
const UNMET_DEATHS: Fx = Fx::from_raw(30);
/// A cohort served less than this is destitute, and some of it leaves.
const DESTITUTE: Fx = Fx::from_raw(5_000);
/// Share of the shortfall below [`DESTITUTE`] that leaves in a month.
const LEAVING: Fx = Fx::from_raw(1_000);

fn failed(error: impl std::fmt::Display) -> SystemError {
    SystemError::Failed(format!("demography: {error}"))
}

// Both rates are scaled to the turn before they are scaled by how well the
// cohort was served: a product of a month is cut to four decimals, which the
// turn would then triple.

/// Births per head of a turn of a cohort served this well.
fn birth_rate(met: Fx) -> Fx {
    over_cycle(BIRTHS) * met
}

/// Deaths per head of a turn of a cohort served this well: the share that dies
/// with all needs met, taken month by month, and the further deaths of what is
/// unmet. Those are so few that adding them up over the months is, to four
/// decimals, the same as taking them month by month.
fn death_rate(met: Fx) -> Fx {
    share_over_cycle(DEATHS) + over_cycle(UNMET_DEATHS) * (Fx::ONE - met)
}

/// The new gold of a cohort that had `born` births and `died` deaths, of a
/// stratum that brings `rate` per lot of the heads it grows by. A cohort that
/// shrank takes none with it.
fn minted(born: Fx, died: Fx, rate: Fx) -> Fx {
    (born - died).max(Fx::ZERO) * rate / HEADS_PER_LOT
}

/// The births, deaths and moves of the turn.
pub(super) fn run(cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let count = cycle.people.len();
    let sizes: Vec<Fx> = cycle.people.iter().map(|person| person.size).collect();
    let births: Vec<Fx> = cycle
        .people
        .iter()
        .map(|person| birth_rate(person.met))
        .collect();
    let deaths: Vec<Fx> = cycle
        .people
        .iter()
        .map(|person| death_rate(person.met))
        .collect();
    let step = change(&sizes, &births, &deaths).map_err(failed)?;
    let after: Vec<Fx> = (0..count)
        .map(|at| sizes[at] + step.born[at] - step.died[at])
        .collect();

    // The destitute go to the best served cohort at work of their stratum.
    let leaving: Vec<Fx> = cycle
        .people
        .iter()
        .map(|person| share_over_cycle((DESTITUTE - person.met).max(Fx::ZERO) * LEAVING))
        .collect();
    let mut havens: Vec<Option<usize>> = vec![None; cycle.runtime.economy.strata];
    for (at, person) in cycle.people.iter().enumerate() {
        let haven = &mut havens[person.stratum];
        if person.met >= DESTITUTE
            && person.employed > Fx::ZERO
            && haven.is_none_or(|best| person.met > cycle.people[best].met)
        {
            *haven = Some(at);
        }
    }
    // Strata move apart from one another.
    let mut left = vec![Fx::ZERO; count];
    let mut arrived = vec![Fx::ZERO; count];
    let mut carried = vec![Fx::ZERO; count];
    let mut settled = vec![Fx::ZERO; count];
    for (stratum, haven) in havens.iter().enumerate() {
        let Some(haven) = *haven else { continue };
        let of_stratum = |values: &[Fx]| -> Vec<Fx> {
            values
                .iter()
                .zip(&cycle.people)
                .map(|(value, person)| {
                    if person.stratum == stratum {
                        *value
                    } else {
                        Fx::ZERO
                    }
                })
                .collect()
        };
        let mut pulls = vec![Fx::ZERO; count];
        pulls[haven] = Fx::ONE;
        let moves = migrate(&of_stratum(&after), &of_stratum(&leaving), &pulls).map_err(failed)?;
        let mut all_carried = Fx::ZERO;
        for (at, person) in cycle.people.iter().enumerate() {
            if moves.left[at] > Fx::ZERO {
                let held = person.wealth - person.paid + person.wage - person.tax;
                carried[at] = split_holding(held, moves.left[at], after[at]).map_err(failed)?;
                all_carried += carried[at];
                left[at] = moves.left[at];
            }
        }
        if moves.arrived.iter().any(|heads| *heads > Fx::ZERO) {
            for (at, part) in apportion(all_carried, &moves.arrived)
                .map_err(failed)?
                .into_iter()
                .enumerate()
            {
                settled[at] += part;
                arrived[at] += moves.arrived[at];
            }
        }
    }

    let (mut born, mut died, mut new_gold) = (Fx::ZERO, Fx::ZERO, Fx::ZERO);
    for (at, person) in cycle.people.iter().enumerate() {
        let size = CohortTable::size_cell(person.id);
        let wealth = CohortTable::wealth_cell(person.id);
        if step.born[at] > Fx::ZERO {
            cycle.batch.give(size, step.born[at], BORN);
            born += step.born[at];
        }
        if step.died[at] > Fx::ZERO {
            cycle.batch.take(size, step.died[at], DIED);
            died += step.died[at];
        }
        if left[at] > Fx::ZERO {
            cycle.batch.take(size, left[at], MOVED);
        }
        if carried[at] > Fx::ZERO {
            cycle.batch.take(wealth, carried[at], MOVED);
        }
        if arrived[at] > Fx::ZERO {
            cycle.batch.give(size, arrived[at], MOVED);
        }
        if settled[at] > Fx::ZERO {
            cycle.batch.give(wealth, settled[at], MOVED);
        }
        let rate = cycle.runtime.economy.minted[person.stratum];
        let gold = minted(step.born[at], step.died[at], rate);
        if gold > Fx::ZERO {
            cycle.batch.give(wealth, gold, MINTED);
            new_gold += gold;
        }
    }
    if born > Fx::ZERO {
        cycle.batch.take_external(PERSON, born, BORN);
    }
    if died > Fx::ZERO {
        cycle.batch.give_external(PERSON, died, DIED);
    }
    if new_gold > Fx::ZERO {
        cycle.batch.take_external(GOLD, new_gold, MINTED);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Raw values are ten-thousandths.
    #[test]
    fn a_small_shortfall_moves_both_rates_of_a_turn() {
        assert_eq!(birth_rate(Fx::ONE), Fx::from_raw(45));
        assert_eq!(birth_rate(Fx::from_raw(9_999)), Fx::from_raw(44));
        assert_eq!(death_rate(Fx::ONE), Fx::from_raw(24));
        assert_eq!(death_rate(Fx::from_raw(9_700)), Fx::from_raw(26));
        // With nothing met: what 0.0038 a month comes to.
        assert_eq!(death_rate(Fx::ZERO), share_over_cycle(Fx::from_raw(38)));
    }

    #[test]
    fn only_growth_brings_new_gold() {
        let rate = Fx::from_ratio(3, 1);
        // Ten thousand more heads of a lot of a million: a hundredth of it.
        assert_eq!(
            minted(Fx::from_int(25), Fx::from_int(15), rate),
            Fx::from_raw(300)
        );
        assert_eq!(minted(Fx::from_int(15), Fx::from_int(25), rate), Fx::ZERO);
        assert_eq!(minted(Fx::from_int(15), Fx::from_int(15), rate), Fx::ZERO);
    }
}
