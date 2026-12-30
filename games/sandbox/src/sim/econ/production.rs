//! Work and production: the people of a province who seek work take the posts
//! of its workplaces, each workplace runs its recipe as often as its workers,
//! the development of its province and the scarcest of its inputs allow, and
//! what is not used in a month is partly lost.

use parva_det::Fx;
use parva_econ::population::employ;
use parva_econ::share::portions_at;
use parva_sim::ledger::Unit;
use parva_sim::{DecideCtx, SystemError};

use super::cycle::Cycle;
use super::tables::MarketGoodTable;
use super::{HEADS_PER_LOT, MADE, SPOILED, USED, over_cycle, share_over_cycle};
use crate::sim::tables::ProvinceTable;

/// Share of the people who seek work.
const PARTICIPATION: Fx = Fx::from_raw(5_000);
/// Development that doubles what a workplace makes.
const YIELD_DEVELOPMENT: Fx = Fx::from_int(50);
/// Share of what a market holds that is lost in a month.
const SPOILAGE: Fx = Fx::from_raw(1_000);

fn failed(error: impl std::fmt::Display) -> SystemError {
    SystemError::Failed(format!("production: {error}"))
}

/// The work of every province and what its workplaces make of it.
pub(super) fn run(ctx: &DecideCtx<'_>, cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let provinces = ctx.table::<ProvinceTable>()?;
    let count = cycle.stock.len();
    let mut made = vec![Fx::ZERO; count];
    let (mut person_start, mut post_start) = (0, 0);
    for home in &cycle.homes {
        let people = &mut cycle.people[person_start..home.cohorts_end];
        let posts = &mut cycle.posts[post_start..home.workplaces_end];
        let seeking: Vec<Fx> = people
            .iter()
            .map(|person| person.size * PARTICIPATION)
            .collect();
        let capacity: Vec<Fx> = posts.iter().map(|post| post.capacity).collect();
        let work = employ(&seeking, &capacity).map_err(failed)?;
        for (person, employed) in people.iter_mut().zip(work.employed) {
            person.employed = employed;
        }
        let development = provinces.get_development(home.province).unwrap_or(Fx::ZERO);
        let yield_of = Fx::ONE + development / YIELD_DEVELOPMENT;
        for (post, filled) in posts.iter_mut().zip(work.filled) {
            // A run is what a lot of workers does in a month.
            let wanted = over_cycle(filled) * yield_of / HEADS_PER_LOT;
            let recipe = &cycle.runtime.economy.recipes[post.recipe];
            for input in recipe.inputs() {
                cycle.input_demand[input.good] += input.amount * wanted;
            }
            let run = recipe.run(wanted, &cycle.stock).map_err(failed)?;
            for input in run.used() {
                cycle.stock[input.good] -= input.amount;
                cycle.used[input.good] += input.amount;
            }
            post.output = Fx::ZERO;
            for product in run.made() {
                cycle.stock[product.good] += product.amount;
                made[product.good] += product.amount;
                post.output += product.amount;
            }
            post.workers = filled;
        }
        (person_start, post_start) = (home.cohorts_end, home.workplaces_end);
    }
    for good in 0..count {
        let unit = Unit::member("good", u32::try_from(good).map_err(failed)?);
        let cell = MarketGoodTable::stock_cell(cycle.good_id(cycle.market, good));
        if made[good] > Fx::ZERO {
            cycle.batch.take_external(unit, made[good], MADE);
            cycle.batch.give(cell, made[good], MADE);
        }
        let used = cycle.used[good];
        if used > Fx::ZERO {
            cycle.batch.take(cell, used, USED);
            cycle.batch.give_external(unit, used, USED);
        }
    }
    Ok(())
}

/// Takes the share of what is left over that is lost in store.
pub(super) fn spoil(cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let lost = portions_at(&cycle.stock, share_over_cycle(SPOILAGE))
        .map_err(failed)?
        .parts;
    for (good, lost) in lost.into_iter().enumerate() {
        if lost > Fx::ZERO {
            let unit = Unit::member("good", u32::try_from(good).map_err(failed)?);
            let cell = MarketGoodTable::stock_cell(cycle.good_id(cycle.market, good));
            cycle.stock[good] -= lost;
            cycle.batch.take(cell, lost, SPOILED);
            cycle.batch.give_external(unit, lost, SPOILED);
        }
    }
    Ok(())
}
