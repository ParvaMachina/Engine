//! Trade: what a market has left beyond the demand of its turn goes to the
//! neighbours that pay more than the way costs, over the links between markets,
//! as far as their money reaches. War closes the passages between two markets:
//! a link is open only when some pair of bordering provinces belongs to
//! countries that are not at war with each other.

use std::collections::BTreeMap;

use parva_det::Fx;
use parva_map::{FlowBudget, Shipment, allocate};
use parva_sim::ledger::{Party, post_up_to};
use parva_sim::{ApplyCtx, DecideCtx, SystemError};

use super::EXPORTED;
use super::cycle::{Cycle, takes_turn};
use super::markets::MarketMap;
use super::tables::{MarketGoodId, MarketGoodTable, MarketId, MarketTable};
use crate::sim::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};

/// The share of a good's base price that taking a unit to a neighbour costs: a
/// neighbour is supplied only when its price is higher by more than this.
const WAY_SHARE: Fx = Fx::from_raw(1_000);

/// One shipment of an export: goods of the seller against money of the buyer.
pub(super) struct Export {
    /// The row of the good in the seller and in the buyer.
    from: MarketGoodId,
    to: MarketGoodId,
    buyer: MarketId,
    amount: Fx,
    price: Fx,
}

/// Books the exports of the market `seller`, after its own turn. Other markets
/// may book theirs in the same tick, so every leg takes only what is there.
pub(super) fn book(
    ctx: &mut ApplyCtx<'_>,
    seller: MarketId,
    legs: &[Export],
) -> Result<(), SystemError> {
    for leg in legs {
        let cash = ctx.table::<MarketTable>()?.get_cash(leg.buyer);
        let cash = cash.unwrap_or(Fx::ZERO).max(Fx::ZERO);
        let amount = leg.amount.min(cash / leg.price);
        let stock = |id| Party::Cell(MarketGoodTable::stock_cell(id));
        let moved = post_up_to(ctx, stock(leg.from), stock(leg.to), amount, EXPORTED)?;
        post_up_to(
            ctx,
            Party::Cell(MarketTable::cash_cell(leg.buyer)),
            Party::Cell(MarketTable::cash_cell(seller)),
            moved * leg.price,
            EXPORTED,
        )?;
    }
    Ok(())
}

/// Whether some passage between the markets `from` and `to` is open: the owners
/// of the two provinces are not at war with each other.
fn is_open(
    map: &MarketMap,
    provinces: &ProvinceTable,
    countries: &CountryTable,
    from: u32,
    to: u32,
) -> bool {
    let owner = |row: u32| {
        provinces
            .get_owner(ProvinceId::new(row, 0))
            .unwrap_or(CountryId::NONE)
    };
    let passages = map.crossings.get(&(from, to)).into_iter().flatten();
    let back = map.crossings.get(&(to, from)).into_iter().flatten();
    passages.chain(back).any(|&(a, b)| {
        let (a, b) = (owner(a), owner(b));
        a.is_none() || b.is_none() || countries.get_enemy(a) != Some(b)
    })
}

/// What the market can spare for the neighbours that pay for the way, beyond
/// what its own workplaces and people ask for.
///
/// The turns of one tick are booked in any order to the same end: a market that
/// takes its turn in the tick is not sold to, and the money of one that does not
/// is shared out among the neighbours that take theirs, each of which plans all
/// of its goods within its share, so that no order runs into what another has
/// spent.
pub(super) fn export(ctx: &DecideCtx<'_>, cycle: &Cycle<'_>) -> Result<Vec<Export>, SystemError> {
    let goods = ctx.table::<MarketGoodTable>()?;
    let markets = ctx.table::<MarketTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let countries = ctx.table::<CountryTable>()?;
    let (slice, date) = (ctx.slice(), ctx.date());
    let at_turn =
        |market: u32| slice.contains(u64::from(market)) && takes_turn(market, slice, date);
    let neighbours = |market: u32| {
        cycle
            .map
            .neighbours
            .get(market as usize)
            .into_iter()
            .flatten()
            .copied()
    };
    let open: Vec<u32> = neighbours(cycle.market)
        .filter(|&to| !at_turn(to) && is_open(cycle.map, provinces, countries, cycle.market, to))
        .collect();
    // What this market may still sell to each neighbour, in money: its share of
    // the money there, less what the goods before have planned.
    let mut budgets: BTreeMap<u32, Fx> = open
        .iter()
        .map(|&to| {
            let sellers = neighbours(to).filter(|&market| at_turn(market)).count();
            let sellers = Fx::from_int(i64::try_from(sellers).unwrap_or(1).max(1));
            let cash = markets.get_cash(MarketId::new(to, 0)).unwrap_or(Fx::ZERO);
            (to, cash.max(Fx::ZERO) / sellers)
        })
        .collect();
    let mut shipments = Vec::new();
    let mut cargo = Vec::new();
    for (good, quote) in cycle.quotes.iter().enumerate() {
        let spare = cycle.stock[good] - cycle.asked(good);
        if spare <= Fx::ZERO {
            continue;
        }
        let way = cycle.runtime.economy.base_prices[good] * WAY_SHARE;
        let dearer: Vec<(u32, Fx)> = open
            .iter()
            .filter_map(|&to| {
                let there = goods.get_price(cycle.good_id(to, good))?;
                (there - quote.price > way).then_some((to, there))
            })
            .collect();
        let share = spare / Fx::from_int(i64::try_from(dearer.len()).unwrap_or(1).max(1));
        for (to, there) in dearer {
            let Some(budget) = budgets.get_mut(&to) else {
                continue;
            };
            let amount = share.min(*budget / there);
            if amount > Fx::ZERO {
                // As the payment is worked out when it is booked.
                *budget -= amount * there;
                shipments.push(Shipment::new(cycle.market, to, amount).within(1));
                cargo.push((good, to, there));
            }
        }
    }
    if shipments.is_empty() {
        return Ok(Vec::new());
    }
    let plan = allocate(&cycle.map.network, &shipments, FlowBudget::UNLIMITED)
        .map_err(|error| SystemError::Failed(format!("trade: {error}")))?;
    Ok(shipments
        .iter()
        .zip(&plan.unmet)
        .zip(cargo)
        .filter_map(|((shipment, unmet), (good, to, price))| {
            let amount = shipment.amount - *unmet;
            (amount > Fx::ZERO).then(|| Export {
                from: cycle.good_id(cycle.market, good),
                to: cycle.good_id(to, good),
                buyer: MarketId::new(to, 0),
                amount,
                price,
            })
        })
        .collect())
}
