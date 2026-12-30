//! The turn of a market: what it reads, the stages in their order and the one
//! effect that writes what they found.
//!
//! The `market` system runs for every market once a month, spread over the days,
//! and a market takes its turn in one month of [`CYCLE_MONTHS`]. The stages
//! work on the [`Cycle`], which holds the market as the turn goes, and put their
//! postings in one batch: the turn is booked whole or not at all. Its exports are
//! booked after it, in the same effect.

use std::sync::Arc;

use parva_cli::BoxError;
use parva_rules::event::EventRuntime;
use parva_sim::ledger::{self, Batch, post_batch};
use parva_sim::{
    Access, ApplyCtx, Date, DecideCtx, Effect, EffectSink, EventHistoryTable, Fx, Schedule,
    SimBuilder, Slice, SystemError, SystemSpec, WorkBudget,
};

use super::markets::MarketMap;
use super::tables::{
    CohortId, CohortTable, MarketGoodId, MarketGoodTable, MarketId, MarketTable, WorkplaceId,
    WorkplaceTable,
};
use super::{CYCLE_MONTHS, demography, market, production, trade};
use crate::sim::content::{Runtime, runtime_of};
use crate::sim::tables::{CountryTable, ProvinceId, ProvinceTable};

/// A province of the market: where its cohorts and workplaces end in the lists
/// of the turn.
pub(super) struct Home {
    pub(super) province: ProvinceId,
    pub(super) cohorts_end: usize,
    pub(super) workplaces_end: usize,
}

/// A cohort as the turn goes.
#[derive(Clone, Copy)]
pub(super) struct Person {
    pub(super) id: CohortId,
    pub(super) stratum: usize,
    /// Head count, in thousands, at the start of the turn.
    pub(super) size: Fx,
    /// Money at the start of the turn.
    pub(super) wealth: Fx,
    /// Those at work in this turn.
    pub(super) employed: Fx,
    /// The share of the needs met.
    pub(super) met: Fx,
    /// Paid to the market.
    pub(super) paid: Fx,
    /// Paid by the market.
    pub(super) wage: Fx,
    /// Levied on the wage.
    pub(super) tax: Fx,
}

/// A workplace as the turn goes.
pub(super) struct Post {
    pub(super) id: WorkplaceId,
    pub(super) recipe: usize,
    pub(super) capacity: Fx,
    pub(super) workers: Fx,
    pub(super) output: Fx,
}

/// The new columns of a `market_good` row.
pub(super) struct Quote {
    pub(super) id: MarketGoodId,
    pub(super) price_before: Fx,
    pub(super) price: Fx,
    pub(super) supply: Fx,
    pub(super) demand: Fx,
    pub(super) traded: Fx,
}

/// One market in the turn it takes.
pub(super) struct Cycle<'a> {
    pub(super) runtime: &'a Runtime,
    pub(super) map: &'a MarketMap,
    /// The row of the market.
    pub(super) market: u32,
    /// Money the market holds at the start of the turn.
    pub(super) cash: Fx,
    /// What the market holds of each good, as the turn goes.
    pub(super) stock: Vec<Fx>,
    pub(super) price: Vec<Fx>,
    /// What the market holds of each good for the people to buy: what is left
    /// after the workplaces took their inputs.
    pub(super) supply: Vec<Fx>,
    /// What the people ask for.
    pub(super) demand: Vec<Fx>,
    /// What the people get.
    pub(super) traded: Vec<Fx>,
    /// What the workplaces took of each good.
    pub(super) used: Vec<Fx>,
    /// What the workplaces asked for, whether or not the stock had it.
    pub(super) input_demand: Vec<Fx>,
    pub(super) homes: Vec<Home>,
    pub(super) people: Vec<Person>,
    pub(super) posts: Vec<Post>,
    /// What a unit of each stratum's basket costs.
    pub(super) basket_cost: Vec<Fx>,
    /// What the people paid for what they got.
    pub(super) sales: Fx,
    pub(super) batch: Batch,
    pub(super) quotes: Vec<Quote>,
}

impl Cycle<'_> {
    /// All that was on offer of `good` in the turn: to the workplaces and to
    /// the people.
    pub(super) fn offered(&self, good: usize) -> Fx {
        self.supply[good] + self.used[good]
    }

    /// All that was asked for of `good` in the turn, by the workplaces and by
    /// the people: what its price answers to and what the market keeps back
    /// from its neighbours.
    pub(super) fn asked(&self, good: usize) -> Fx {
        self.demand[good] + self.input_demand[good]
    }

    /// The row of `good` in `market`: the goods of a market stand together, in
    /// the order of the content.
    pub(super) fn good_id(&self, market: u32, good: usize) -> MarketGoodId {
        let goods = self.stock.len();
        let row = u32::try_from(goods)
            .ok()
            .and_then(|goods| market.checked_mul(goods))
            .and_then(|first| first.checked_add(u32::try_from(good).ok()?))
            .unwrap_or(u32::MAX);
        MarketGoodId::new(row, 0)
    }
}

/// Whether the market of row `row` takes its turn in the month of `date`. Its
/// day is that of its slice; the months of a cycle are shared out in turn among
/// the markets of each day, starting at a different month from one day to the
/// next.
pub(super) fn takes_turn(row: u32, slice: Slice, date: Date) -> bool {
    let cycle = CYCLE_MONTHS.unsigned_abs();
    let count = slice.count().max(1);
    let phase = (u64::from(row) / count + slice.index()) % cycle;
    let month = i64::from(date.year) * 12 + i64::from(date.month) - 1;
    month.rem_euclid(CYCLE_MONTHS).unsigned_abs() == phase
}

fn failed(error: impl std::fmt::Display) -> SystemError {
    SystemError::Failed(error.to_string())
}

fn dead() -> SystemError {
    SystemError::Failed("a row of the economy is not there".to_owned())
}

/// The market of row `row` as it stands at the start of its turn.
fn gather<'a>(ctx: &'a DecideCtx<'_>, row: u32) -> Result<Cycle<'a>, SystemError> {
    let runtime = runtime_of(ctx)?;
    let map: &'a MarketMap = ctx.resource::<MarketMap>()?;
    let rows = map.provinces.get(row as usize).ok_or_else(dead)?;
    let cash = ctx
        .table::<MarketTable>()?
        .get_cash(MarketId::new(row, 0))
        .ok_or_else(dead)?;
    let count = runtime.economy.base_prices.len();
    let mut cycle = Cycle {
        runtime,
        map,
        market: row,
        cash,
        stock: vec![Fx::ZERO; count],
        price: vec![Fx::ZERO; count],
        supply: vec![Fx::ZERO; count],
        demand: vec![Fx::ZERO; count],
        traded: vec![Fx::ZERO; count],
        used: vec![Fx::ZERO; count],
        input_demand: vec![Fx::ZERO; count],
        homes: Vec::with_capacity(rows.len()),
        people: Vec::new(),
        posts: Vec::new(),
        basket_cost: Vec::new(),
        sales: Fx::ZERO,
        batch: Batch::new(),
        quotes: Vec::new(),
    };
    let goods = ctx.table::<MarketGoodTable>()?;
    for good in 0..count {
        let id = cycle.good_id(row, good);
        if goods.get_market(id) != Some(MarketId::new(row, 0)) {
            return Err(failed(format!(
                "the goods of market {row} are not where they belong"
            )));
        }
        cycle.stock[good] = goods.get_stock(id).ok_or_else(dead)?;
        cycle.price[good] = goods.get_price(id).ok_or_else(dead)?;
    }

    let cohorts = ctx.table::<CohortTable>()?;
    let workplaces = ctx.table::<WorkplaceTable>()?;
    let strata = runtime.economy.strata;
    let recipes = runtime.economy.recipes_count;
    for &province in rows {
        let province = ProvinceId::new(province, 0);
        for &id in cohorts.by_home(province) {
            let cohort = cohorts.get(id).ok_or_else(dead)?;
            let stratum = usize::try_from(cohort.stratum)
                .ok()
                .filter(|stratum| *stratum < strata)
                .ok_or_else(|| failed("a cohort of a stratum the content has not"))?;
            cycle.people.push(Person {
                id,
                stratum,
                size: cohort.size,
                wealth: cohort.wealth,
                employed: cohort.employed,
                met: cohort.needs_met,
                paid: Fx::ZERO,
                wage: Fx::ZERO,
                tax: Fx::ZERO,
            });
        }
        for &id in workplaces.by_province(province) {
            let workplace = workplaces.get(id).ok_or_else(dead)?;
            let recipe = usize::try_from(workplace.recipe)
                .ok()
                .filter(|recipe| *recipe < recipes)
                .ok_or_else(|| failed("a workplace of a recipe the content has not"))?;
            cycle.posts.push(Post {
                id,
                recipe,
                capacity: workplace.capacity,
                workers: workplace.workers,
                output: workplace.output,
            });
        }
        cycle.homes.push(Home {
            province,
            cohorts_end: cycle.people.len(),
            workplaces_end: cycle.posts.len(),
        });
    }
    Ok(cycle)
}

/// A turn of one market: its postings and the columns that are not balances.
struct Turn {
    market: MarketId,
    batch: Batch,
    exports: Vec<trade::Export>,
    /// Needs met and employed of each cohort.
    cohorts: Vec<(CohortId, Fx, Fx)>,
    /// Workers and units made of each workplace.
    workplaces: Vec<(WorkplaceId, Fx, Fx)>,
    quotes: Vec<Quote>,
}

impl Effect for Turn {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        post_batch(ctx, &self.batch)?;
        trade::book(ctx, self.market, &self.exports)?;
        let cohorts = ctx.table_mut::<CohortTable>()?;
        for &(id, needs_met, employed) in &self.cohorts {
            cohorts.set_needs_met(id, needs_met);
            cohorts.set_employed(id, employed);
        }
        let workplaces = ctx.table_mut::<WorkplaceTable>()?;
        for &(id, workers, output) in &self.workplaces {
            workplaces.set_workers(id, workers);
            workplaces.set_output(id, output);
        }
        if self.quotes.is_empty() {
            return Ok(());
        }
        let goods = ctx.table_mut::<MarketGoodTable>()?;
        for quote in &self.quotes {
            goods.set_price_before(quote.id, quote.price_before);
            goods.set_price(quote.id, quote.price);
            goods.set_supply(quote.id, quote.supply);
            goods.set_demand(quote.id, quote.demand);
            goods.set_traded(quote.id, quote.traded);
        }
        Ok(())
    }
}

/// The `market` system, for the market of row `row`: its turn, if this month is
/// one of its own.
fn run(
    ctx: &DecideCtx<'_>,
    row: u32,
    _work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    if !takes_turn(row, ctx.slice(), ctx.date()) {
        return Ok(());
    }
    let mut cycle = gather(ctx, row)?;
    production::run(ctx, &mut cycle)?;
    cycle.supply.copy_from_slice(&cycle.stock);
    market::consume(&mut cycle)?;
    production::spoil(&mut cycle)?;
    market::pay(ctx, &mut cycle)?;
    demography::run(&mut cycle)?;
    market::prices(&mut cycle)?;
    let exports = trade::export(ctx, &cycle)?;
    out.emit(
        u64::from(row),
        Turn {
            market: MarketId::new(row, 0),
            exports,
            cohorts: cycle
                .people
                .iter()
                .map(|person| (person.id, person.met, person.employed))
                .collect(),
            workplaces: cycle
                .posts
                .iter()
                .map(|post| (post.id, post.workers, post.output))
                .collect(),
            batch: cycle.batch,
            quotes: cycle.quotes,
        },
    );
    Ok(())
}

/// Registers the map of the markets and the `market` system.
pub(super) fn add_system(builder: &mut SimBuilder) -> Result<(), BoxError> {
    builder.resource(Arc::new(MarketMap::new()?))?;
    let access = Access::new()
        .read::<ProvinceTable>()
        .write::<CountryTable>()
        .read::<EventHistoryTable>()
        .write::<MarketTable>()
        .write::<MarketGoodTable>()
        .write::<CohortTable>()
        .write::<WorkplaceTable>()
        .resource::<MarketMap>()
        .resource::<Runtime>()
        .resource::<EventRuntime>();
    builder.add_system(SystemSpec::decide_each::<MarketTable>(
        "market",
        Schedule::monthly().staggered().starting_after(1),
        ledger::access(access),
        0,
        run,
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_market_takes_one_turn_a_cycle() {
        let days = 27;
        for row in 0..80u32 {
            let slice = Slice::new(u64::from(row), days);
            let taken: Vec<u8> = (1..=12)
                .filter(|&month| {
                    takes_turn(
                        row,
                        slice,
                        Date {
                            year: 1,
                            month,
                            day: 1,
                        },
                    )
                })
                .collect();
            assert_eq!(taken.len(), 4, "market {row}: {taken:?}");
            assert!(taken.windows(2).all(|pair| pair[1] - pair[0] == 3));
        }
    }
}
