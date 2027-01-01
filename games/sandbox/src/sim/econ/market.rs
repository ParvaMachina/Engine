//! The market: what the people buy, what those at work are paid and what is
//! levied on it, the step of the prices and what a country spends.
//!
//! # Pay
//!
//! A market pays a share of its money to those at work, [`PAID_OUT`] of it a
//! month. A turn covers [`CYCLE_MONTHS`](super::CYCLE_MONTHS) months, so it
//! pays what month by month payment would have: the money the market started
//! with at [`share_over_cycle`], and of the sales of the turn, taken to come in
//! evenly, only what the months after each sale would have paid out of it
//! ([`share_of_sales`]). Paying all of it as if it had been there at the start
//! would pay a little more than monthly payment does.
//!
//! The pay of a worker is in proportion to what its stratum's basket costs, so
//! that no stratum piles up money the others lack. What a cohort holds beyond
//! the cost of its needs it spends a share of at the market as well
//! ([`SURPLUS_SPENT`]), on nothing the goods stand for: upkeep and construction
//! go to the people of one province, who would keep that money for ever.

use parva_det::Fx;
use parva_econ::basket::{Order, afford};
use parva_econ::market::clear;
use parva_econ::price::{PriceInputs, PriceRule};
use parva_econ::share::apportion;
use parva_econ::tax::{effective_rate, levy};
use parva_rules::{ColumnRef, Ctx, DataSource, ModifierTarget, Value};
use parva_sim::ledger::{self, Batch, Unit};
use parva_sim::{ApplyCtx, DecideCtx, SystemError};

use super::cycle::{Cycle, Quote};
use super::markets::{MarketMap, NO_MARKET};
use super::tables::{CohortTable, MarketGoodTable, MarketId, MarketTable};
use super::{
    BOUGHT, CYCLE_MONTHS, EATEN, HEADS_PER_LOT, SPENDING, TAX, WAGE, over_cycle, share_over_cycle,
};
use crate::sim::content::{PRICE, Runtime};
use crate::sim::systems::efficiency_of;
use crate::sim::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};

/// Share of its money a market pays out to those at work in a month: all of it.
/// What a market keeps back between its turns is what its neighbours' exports
/// can take, and a market that buys more than it sells would lose its money to
/// them for good. The other side of it: a market can buy from its neighbours
/// only out of what it earned from them and what treasuries spent there since
/// its last turn, so less is traded than with a share kept back.
const PAID_OUT: Fx = Fx::from_raw(10_000);
/// Share of the way to its target a price goes in a month.
const PRICE_SHARE: Fx = Fx::from_raw(2_500);
/// Share of what a cohort holds beyond the cost of its needs that it spends at
/// the market in a month.
const SURPLUS_SPENT: Fx = Fx::from_raw(1_000);
/// Share of its treasury a country spends at the markets of its provinces in a
/// month, so that what it levies comes back to the people.
const SPENDING_SHARE: Fx = Fx::from_raw(500);

fn failed(error: impl std::fmt::Display) -> SystemError {
    SystemError::Failed(format!("market: {error}"))
}

/// The share of the sales of a turn, coming in evenly over its months, that a
/// monthly payment of `monthly` of the money at hand would have paid out by its
/// end.
pub(super) fn share_of_sales(monthly: Fx) -> Fx {
    let (_, kept) = (0..CYCLE_MONTHS).fold((Fx::ONE, Fx::ZERO), |(left, kept), _| {
        let left = left * (Fx::ONE - monthly);
        (left, kept + left)
    });
    Fx::ONE - kept / Fx::from_int(CYCLE_MONTHS)
}

/// The price rule of the sandbox: the modifiers of the price key from the
/// content, on a row of `market_good`.
pub(super) fn price_rule(runtime: &Runtime) -> PriceRule<'_> {
    PriceRule {
        modifiers: &runtime.modifiers,
        schema: &runtime.schema,
        key: PRICE,
        scope: runtime.price_scope,
    }
}

/// What a price step of the good `good` starts from, after `previous`.
pub(super) fn price_inputs(runtime: &Runtime, good: usize, previous: Fx) -> Option<PriceInputs> {
    Some(PriceInputs {
        previous,
        base: *runtime.economy.base_prices.get(good)?,
        share: share_over_cycle(PRICE_SHARE),
    })
}

/// What the people of the market buy: each stratum's basket is priced and
/// delivered once, and each cohort orders as much of it as its money buys.
pub(super) fn consume(cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let baskets = &cycle.runtime.economy.baskets;
    cycle.basket_cost = baskets
        .iter()
        .map(|basket| basket.cost(&cycle.price))
        .collect::<Result<_, _>>()
        .map_err(failed)?;
    let mut orders: Vec<Order> = Vec::with_capacity(cycle.people.len());
    let mut units = vec![Fx::ZERO; baskets.len()];
    for person in &cycle.people {
        let wanted = over_cycle(person.size) / HEADS_PER_LOT;
        let order =
            afford(wanted, person.wealth, cycle.basket_cost[person.stratum]).map_err(failed)?;
        units[person.stratum] += order.units;
        orders.push(order);
    }
    for (basket, units) in baskets.iter().zip(&units) {
        basket
            .add_demand(*units, &mut cycle.demand)
            .map_err(failed)?;
    }
    let mut fills = vec![Fx::ONE; cycle.stock.len()];
    for good in 0..cycle.stock.len() {
        let clearing = clear(cycle.supply[good], cycle.demand[good]).map_err(failed)?;
        fills[good] = clearing.fill();
        cycle.traded[good] = clearing.traded;
        cycle.stock[good] -= clearing.traded;
    }
    let delivery = baskets
        .iter()
        .map(|basket| basket.delivered(&cycle.price, &fills))
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed)?;
    for (person, order) in cycle.people.iter_mut().zip(&orders) {
        let served = &delivery[person.stratum];
        let wanted = over_cycle(person.size) / HEADS_PER_LOT;
        let needs = wanted * cycle.basket_cost[person.stratum];
        let surplus = (person.wealth - needs).max(Fx::ZERO);
        // At most what it holds: the payment is not above what its order costs,
        // which is not above what its needs do.
        person.paid = served.payment(order.units).map_err(failed)?
            + surplus * share_over_cycle(SURPLUS_SPENT);
        person.met = order.share * served.met;
        cycle.sales += person.paid;
    }
    let till = MarketTable::cash_cell(MarketId::new(cycle.market, 0));
    if cycle.sales > Fx::ZERO {
        cycle.batch.give(till, cycle.sales, BOUGHT);
    }
    for (good, traded) in cycle.traded.clone().into_iter().enumerate() {
        if traded > Fx::ZERO {
            let unit = Unit::member("good", u32::try_from(good).map_err(failed)?);
            let cell = MarketGoodTable::stock_cell(cycle.good_id(cycle.market, good));
            cycle.batch.take(cell, traded, EATEN);
            cycle.batch.give_external(unit, traded, EATEN);
        }
    }
    for person in &cycle.people {
        if person.paid > Fx::ZERO {
            let wealth = CohortTable::wealth_cell(person.id);
            cycle.batch.take(wealth, person.paid, BOUGHT);
        }
    }
    Ok(())
}

/// Pays those at work and levies what the owner of each province takes of it.
pub(super) fn pay(ctx: &DecideCtx<'_>, cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let at_work: Fx = cycle.people.iter().map(|person| person.employed).sum();
    if at_work <= Fx::ZERO {
        return Ok(());
    }
    let payroll = cycle.cash * share_over_cycle(PAID_OUT) + cycle.sales * share_of_sales(PAID_OUT);
    let mut weights: Vec<Fx> = cycle
        .people
        .iter()
        .map(|person| person.employed * cycle.basket_cost[person.stratum])
        .collect();
    if weights.iter().all(|weight| *weight <= Fx::ZERO) {
        weights = cycle.people.iter().map(|person| person.employed).collect();
    }
    let wages = apportion(payroll, &weights).map_err(failed)?;
    for (person, wage) in cycle.people.iter_mut().zip(&wages) {
        person.wage = *wage;
    }

    let provinces = ctx.table::<ProvinceTable>()?;
    let countries = ctx.table::<CountryTable>()?;
    // The effective rate and what was levied, by the owner.
    let mut owners: Vec<(CountryId, Fx, Fx)> = Vec::new();
    let mut start = 0;
    for home in &cycle.homes {
        let end = home.cohorts_end;
        let owner = provinces
            .get_owner(home.province)
            .filter(|owner| !owner.is_none() && end > start);
        if let Some(owner) = owner {
            let at = match owners.iter().position(|(other, ..)| *other == owner) {
                Some(at) => at,
                None => {
                    let rate = countries.get_tax_rate(owner).unwrap_or_default();
                    let efficiency = efficiency_of(ctx, cycle.runtime, owner)?;
                    let rate = effective_rate(rate, efficiency).map_err(failed)?;
                    owners.push((owner, rate, Fx::ZERO));
                    owners.len() - 1
                }
            };
            let due = levy(&wages[start..end], Fx::ZERO, owners[at].1).map_err(failed)?;
            for (person, due) in cycle.people[start..end].iter_mut().zip(due.due) {
                person.tax = due;
            }
            owners[at].2 += due.total;
        }
        start = end;
    }

    let till = MarketTable::cash_cell(MarketId::new(cycle.market, 0));
    if payroll > Fx::ZERO {
        cycle.batch.take(till, payroll, WAGE);
    }
    for person in &cycle.people {
        let wealth = CohortTable::wealth_cell(person.id);
        if person.wage > Fx::ZERO {
            cycle.batch.give(wealth, person.wage, WAGE);
        }
        if person.tax > Fx::ZERO {
            cycle.batch.take(wealth, person.tax, TAX);
        }
    }
    for (owner, _, levied) in owners {
        if levied > Fx::ZERO {
            let treasury = CountryTable::treasury_cell(owner);
            cycle.batch.give(treasury, levied, TAX);
        }
    }
    Ok(())
}

/// What a price reads of its own row, as the turn has it: the columns the rules
/// may name, which the turn writes or never changes.
struct Offered {
    market: u32,
    good: u32,
    supply: Fx,
    demand: Fx,
    traded: Fx,
}

impl DataSource for Offered {
    fn read(&self, column: ColumnRef, _row: u32) -> Option<Value> {
        match column.column {
            "market" => Some(Value::Row(Some(self.market))),
            "good" => Some(Value::Fx(Fx::from_int(i64::from(self.good)))),
            "supply" => Some(Value::Fx(self.supply)),
            "demand" => Some(Value::Fx(self.demand)),
            "traded" => Some(Value::Fx(self.traded)),
            _ => None,
        }
    }
}

/// The step of every price of the market, from what was offered and asked for,
/// by the workplaces and by the people alike.
pub(super) fn prices(cycle: &mut Cycle<'_>) -> Result<(), SystemError> {
    let rule = price_rule(cycle.runtime);
    for good in 0..cycle.stock.len() {
        let id = cycle.good_id(cycle.market, good);
        let target = ModifierTarget {
            table: "market_good",
            row: id.index(),
        };
        let inputs = price_inputs(cycle.runtime, good, cycle.price[good])
            .ok_or_else(|| failed("a good with no base price"))?;
        let offered = Offered {
            market: cycle.market,
            good: u32::try_from(good).map_err(failed)?,
            supply: cycle.offered(good),
            demand: cycle.asked(good),
            traded: cycle.traded[good] + cycle.used[good],
        };
        let price = rule
            .price(target, inputs, &Ctx::new(&offered, &[]))
            .map_err(failed)?;
        let quote = Quote {
            id,
            price_before: cycle.price[good],
            price: price.value,
            supply: offered.supply,
            demand: offered.demand,
            traded: offered.traded,
        };
        cycle.quotes.push(quote);
    }
    Ok(())
}

/// Spends the share of a country's treasury it spends in a month at the markets
/// of the provinces it owns, by their populations. A treasury in debt spends
/// nothing.
pub(super) fn spend(
    ctx: &mut ApplyCtx<'_>,
    country: CountryId,
    owned: &[ProvinceId],
) -> Result<(), SystemError> {
    let treasury = ctx
        .table::<CountryTable>()?
        .get_treasury(country)
        .unwrap_or_default();
    let amount = treasury * SPENDING_SHARE;
    if amount <= Fx::ZERO {
        return Ok(());
    }
    let map = ctx.resource::<MarketMap>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let mut people = vec![Fx::ZERO; map.provinces.len()];
    for province in owned {
        let market = map.market_of.get(province.index() as usize).copied();
        if let Some(total) = market
            .filter(|market| *market != NO_MARKET)
            .and_then(|market| people.get_mut(market as usize))
        {
            *total += provinces.get_population(*province).unwrap_or_default();
        }
    }
    // Nobody to spend it on.
    if people.iter().all(|people| *people <= Fx::ZERO) {
        return Ok(());
    }
    let parts = apportion(amount, &people).map_err(failed)?;
    let mut books = Batch::new();
    books.take(CountryTable::treasury_cell(country), amount, SPENDING);
    for (market, part) in (0u32..).zip(parts) {
        if part > Fx::ZERO {
            let till = MarketTable::cash_cell(MarketId::new(market, 0));
            books.give(till, part, SPENDING);
        }
    }
    ledger::post_batch(ctx, &books)?;
    Ok(())
}
