//! The `economy` load: once a quarter every market runs a cycle of work, production,
//! consumption, pay, tax, births, deaths, moves, prices and trade with its neighbours. It
//! models nothing; it exists to make the engine do what a game's economy does, with the
//! primitives of `parva_econ` and `parva_map::flow` and every transfer in the ledger.
//!
//! - A market is the passable land of one leaf region. A turn of a market covers
//!   `CYCLE_MONTHS` months. The turns are spread over the months of a cycle and over the
//!   days of a month, from its second day on, so the ticks carry about the same work.
//! - The rates are those of a month. A turn applies an amount that flows once for each
//!   month it covers, and takes a share of what is there as if that month by month.
//! - A market's turn is decided by the `market` system and applied as one effect: a batch of
//!   postings and the columns that are not balances. Its exports are a second effect, applied
//!   after every market of the day has booked its turn.
//! - The pop rows are never walked over goods: a basket is priced once for each stratum.
//! - The money goes round: pops buy from the market, the market pays wages to those at work,
//!   the owner of a province levies them and spends the levy back into the market.

use std::collections::{BTreeMap, BTreeSet};

use parva_cli::BoxError;
use parva_det::Fx;
use parva_econ::GoodAmount;
use parva_econ::basket::{Basket, afford};
use parva_econ::market::clear;
use parva_econ::population::{change, employ, migrate, split_holding};
use parva_econ::price::{PriceInputs, PriceRule};
use parva_econ::recipe::Recipe;
use parva_econ::share::{apportion, portions_at};
use parva_econ::tax::{effective_rate, levy};
use parva_map::{FlowBudget, FlowEdge, FlowNetwork, Shipment, allocate};
use parva_rules::{ColumnRef, Ctx, DataSource, ModifierTarget, Value};
use parva_sim::ledger::{self, Batch, Ledger, Party, Reason, Unit, post_batch, post_up_to};
use parva_sim::{
    Access, ApplyCtx, Date, DecideCtx, Effect, EffectSink, Resource, Schedule, SimBuilder, Slice,
    SystemError, SystemSpec, WorkBudget,
};

use crate::content::{PRICE_KEY, Prices};
use crate::map::StressMap;
use crate::tables::{
    CensusId, CensusTable, MarketGoodId, MarketGoodTable, MarketId, MarketTable, PopId, PopTable,
    ProvinceId, ProvinceTable, TreasuryId, TreasuryTable, WorkplaceId, WorkplaceTable,
};

/// Goods traded, each with one recipe that makes it.
pub const GOODS: usize = 8;
/// Goods below this one are made from nothing, the others from two of these.
const RAW_GOODS: usize = 4;
/// Kinds of pops, each with its own basket.
pub const STRATA: usize = 3;
/// Months one turn of a market covers: a market takes one turn in that many months.
const CYCLE_MONTHS: i64 = 3;
/// Head count one unit of a basket is for, and workers one run of a recipe takes.
const UNIT_HEADS: Fx = Fx::from_int(1_000);
/// Share of its money a market pays out as wages each month.
const PAID_OUT: Fx = Fx::from_raw(8_000);
/// Share of an income that is levied, before the collector's efficiency.
const TAX_RATE: Fx = Fx::from_raw(1_000);
/// Share of the levy an actor spends back into the market it came from, as upkeep.
const UPKEEP: Fx = Fx::from_raw(9_000);
/// Share of what its treasury holds that an actor spends with it, so that it does not
/// drain the pops.
const RELEASE: Fx = Fx::from_raw(500);
/// Share of the stock left over that is lost each month.
const SPOILAGE: Fx = Fx::from_raw(500);
/// Share of the way to its target a price goes each month.
const PRICE_SHARE: Fx = Fx::from_raw(2_500);
/// Share of the heads of working age.
const PARTICIPATION: Fx = Fx::from_raw(5_000);
/// What one edge between markets carries in a month.
const EDGE_CAPACITY: Fx = Fx::from_int(200);
/// Pops whose needs are met by less than this share are destitute and some of them leave.
const DESTITUTE: Fx = Fx::from_raw(5_000);
/// The entry of a province that is in no market.
const NO_MARKET: u32 = u32::MAX;

const BOUGHT: Reason = Reason::new("bought");
const WAGE: Reason = Reason::new("wage");
const TAX: Reason = Reason::new("tax");
const UPKEEP_REASON: Reason = Reason::new("upkeep");
const MADE: Reason = Reason::new("made");
const USED: Reason = Reason::new("used");
const EATEN: Reason = Reason::new("eaten");
const SPOILED: Reason = Reason::new("spoiled");
const BORN: Reason = Reason::new("born");
const DIED: Reason = Reason::new("died");
const MOVED: Reason = Reason::new("moved");
const EXPORTED: Reason = Reason::new("exported");

/// The unit of the head counts.
const PERSON: Unit = Unit::named("person");

/// The base price of a good.
pub(crate) fn base_price(good: usize) -> Fx {
    if good < RAW_GOODS {
        Fx::ONE
    } else {
        Fx::from_int(3)
    }
}

/// The row of `good` in the market of row `market`, in `market_good`.
pub(crate) fn good_row(market: u32, good: usize) -> u32 {
    market * GOODS as u32 + good as u32
}

fn item(good: usize, tenths: i64) -> GoodAmount {
    GoodAmount {
        good,
        amount: Fx::from_raw(tenths * 1_000),
    }
}

/// What a thousand heads of each stratum ask for in a month.
fn baskets() -> Result<Vec<Basket>, BoxError> {
    Ok(vec![
        Basket::new(vec![item(0, 10), item(1, 5), item(4, 2)])?,
        Basket::new(vec![item(0, 8), item(2, 5), item(5, 3), item(6, 2)])?,
        Basket::new(vec![item(1, 5), item(3, 5), item(6, 4), item(7, 3)])?,
    ])
}

/// What an amount of one month comes to over a turn.
fn over_cycle(monthly: Fx) -> Fx {
    monthly * Fx::from_int(CYCLE_MONTHS)
}

/// The share of what is there that a share taken each month comes to over a turn.
fn share_over_cycle(monthly: Fx) -> Fx {
    let left = (0..CYCLE_MONTHS).fold(Fx::ONE, |left, _| left * (Fx::ONE - monthly));
    Fx::ONE - left
}

/// Whether the market of row `row` takes its turn in the month of `date`. Its day is that
/// of its slice; the months of a cycle are shared out in turn among the markets of each
/// day, starting at a different month from one day to the next.
fn takes_turn(row: u32, slice: Slice, date: Date) -> bool {
    let cycle = CYCLE_MONTHS.unsigned_abs();
    let phase = (u64::from(row) / slice.count() + slice.index()) % cycle;
    let month = i64::from(date.year) * 12 + i64::from(date.month) - 1;
    month.rem_euclid(CYCLE_MONTHS).unsigned_abs() == phase
}

/// Recipe `good` makes `good`; the made goods take one unit of two raw ones.
fn recipes() -> Result<Vec<Recipe>, BoxError> {
    (0..GOODS)
        .map(|good| {
            let (inputs, made) = if good < RAW_GOODS {
                (Vec::new(), 100)
            } else {
                let first = good - RAW_GOODS;
                let second = (first + 1) % RAW_GOODS;
                (vec![item(first, 10), item(second, 10)], 30)
            };
            Ok(Recipe::new(inputs, vec![item(good, made)])?)
        })
        .collect()
}

/// The markets of a map and what the economy of a world on it reads: a resource of the
/// simulation, a pure function of the map.
#[derive(Debug)]
pub struct Economy {
    /// The land rows of each market, ascending.
    provinces: Vec<Vec<u32>>,
    /// The markets next to each market, ascending.
    neighbours: Vec<Vec<u32>>,
    /// The markets as a network: one edge each way between neighbours.
    network: FlowNetwork,
    baskets: Vec<Basket>,
    recipes: Vec<Recipe>,
    prices: Prices,
    fingerprint: [u8; 32],
}

impl Resource for Economy {
    const NAME: &'static str = "stress.economy";

    fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

impl Economy {
    /// The markets of `map`.
    ///
    /// # Errors
    ///
    /// The map puts no land in a region, or a part of the load does not build (a bug).
    pub fn new(map: &StressMap) -> Result<Economy, BoxError> {
        let provinces = market_provinces(map);
        if provinces.is_empty() {
            return Err("the map has no regions, which the `economy` load needs".into());
        }
        let count = u32::try_from(provinces.len())?;
        let mut market_of = vec![NO_MARKET; map.graph().province_count()];
        for (market, rows) in (0u32..).zip(&provinces) {
            for &row in rows {
                market_of[row as usize] = market;
            }
        }
        let mut edges = BTreeSet::new();
        for (market, rows) in (0u32..).zip(&provinces) {
            for &row in rows {
                for &next in map.neighbours(row) {
                    let other = market_of[next as usize];
                    if other != NO_MARKET && other != market {
                        edges.insert((market, other));
                        edges.insert((other, market));
                    }
                }
            }
        }
        let mut neighbours = vec![Vec::new(); provinces.len()];
        for &(from, to) in &edges {
            neighbours[from as usize].push(to);
        }
        let network = FlowNetwork::new(
            count,
            edges
                .iter()
                .map(|&(from, to)| FlowEdge {
                    from,
                    to,
                    capacity: over_cycle(EDGE_CAPACITY),
                    cost: 1,
                })
                .collect(),
        )?;
        Ok(Economy {
            neighbours,
            network,
            baskets: baskets()?,
            recipes: recipes()?,
            prices: Prices::build(count * GOODS as u32)?,
            fingerprint: map.fingerprint(),
            provinces,
        })
    }

    /// Markets.
    pub fn markets(&self) -> usize {
        self.provinces.len()
    }
}

/// The land rows of each market of `map`, in market row order: one market for each leaf
/// region with passable land, by region id.
pub(crate) fn market_provinces(map: &StressMap) -> Vec<Vec<u32>> {
    let mut regions: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for &row in map.land() {
        if let Some(region) = map.region_of(row) {
            regions.entry(region).or_default().push(row);
        }
    }
    regions.into_values().collect()
}

/// The balances of the load.
pub fn books() -> Ledger {
    Ledger::new()
        .table::<MarketTable>()
        .table::<MarketGoodTable>()
        .table::<PopTable>()
        .table::<TreasuryTable>()
}

/// Registers the resource, the `market` system and the ledger of the load.
pub(crate) fn add_systems(builder: &mut SimBuilder, map: &StressMap) -> Result<(), BoxError> {
    builder.resource(std::sync::Arc::new(Economy::new(map)?))?;
    let access = Access::new()
        .read::<ProvinceTable>()
        .write::<MarketTable>()
        .write::<MarketGoodTable>()
        .write::<PopTable>()
        .write::<WorkplaceTable>()
        .write::<CensusTable>()
        .write::<TreasuryTable>()
        .resource::<Economy>();
    builder.add_system(SystemSpec::decide_each::<MarketTable>(
        "market",
        Schedule::monthly().staggered().starting_after(1),
        ledger::access(access),
        u32::MAX,
        run_market,
    ))?;
    builder.add_ledger(books());
    Ok(())
}

fn failed(error: impl std::fmt::Display) -> SystemError {
    SystemError::Failed(error.to_string())
}

/// What a price reads of its own row: what the market offered and asked for in this turn.
struct Offered {
    supply: Fx,
    demand: Fx,
}

impl DataSource for Offered {
    fn read(&self, column: ColumnRef, _row: u32) -> Option<Value> {
        match column.column {
            "supply" => Some(Value::Fx(self.supply)),
            "demand" => Some(Value::Fx(self.demand)),
            _ => None,
        }
    }
}

/// The new columns of a `market_good` row.
struct GoodTurn {
    id: MarketGoodId,
    price_before: Fx,
    price: Fx,
    supply: Fx,
    demand: Fx,
    traded: Fx,
}

/// A turn of one market: its postings and the columns that are not balances.
struct Turn {
    batch: Batch,
    /// Needs met and employed of each pop.
    pops: Vec<(PopId, Fx, Fx)>,
    /// Workers and units made of each workplace.
    workplaces: Vec<(WorkplaceId, Fx, Fx)>,
    goods: Vec<GoodTurn>,
    census: Vec<(CensusId, Fx)>,
}

impl Effect for Turn {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        post_batch(ctx, &self.batch)?;
        let pops = ctx.table_mut::<PopTable>()?;
        for &(id, needs_met, employed) in &self.pops {
            pops.set_needs_met(id, needs_met);
            pops.set_employed(id, employed);
        }
        let workplaces = ctx.table_mut::<WorkplaceTable>()?;
        for &(id, workers, output) in &self.workplaces {
            workplaces.set_workers(id, workers);
            workplaces.set_output(id, output);
        }
        let goods = ctx.table_mut::<MarketGoodTable>()?;
        for row in &self.goods {
            goods.set_price_before(row.id, row.price_before);
            goods.set_price(row.id, row.price);
            goods.set_supply(row.id, row.supply);
            goods.set_demand(row.id, row.demand);
            goods.set_traded(row.id, row.traded);
        }
        let census = ctx.table_mut::<CensusTable>()?;
        for &(id, population) in &self.census {
            census.set_population(id, population);
        }
        Ok(())
    }
}

/// One shipment of an export: goods of the seller against money of the buyer.
struct Export {
    good: usize,
    to: u32,
    amount: Fx,
    price: Fx,
}

/// The exports of one market. Other markets book their turn in the same tick, so every leg
/// takes only what is there.
struct Exports {
    from: u32,
    legs: Vec<Export>,
}

impl Effect for Exports {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let seller = MarketId::new(self.from, 0);
        for leg in &self.legs {
            let buyer = MarketId::new(leg.to, 0);
            let cash = ctx.table::<MarketTable>()?.get_cash(buyer);
            let cash = cash.unwrap_or(Fx::ZERO).max(Fx::ZERO);
            let amount = if leg.price > Fx::ZERO {
                leg.amount.min(cash / leg.price)
            } else {
                leg.amount
            };
            let stock = |market| {
                let id = MarketGoodId::new(good_row(market, leg.good), 0);
                Party::Cell(MarketGoodTable::stock_cell(id))
            };
            let moved = post_up_to(ctx, stock(self.from), stock(leg.to), amount, EXPORTED)?;
            post_up_to(
                ctx,
                Party::Cell(MarketTable::cash_cell(buyer)),
                Party::Cell(MarketTable::cash_cell(seller)),
                moved * leg.price,
                EXPORTED,
            )?;
        }
        Ok(())
    }
}

/// The pops and workplaces of a market as they stand at the start of its turn.
#[derive(Default)]
struct Residents {
    pops: Vec<PopId>,
    stratum: Vec<usize>,
    size: Vec<Fx>,
    wealth: Vec<Fx>,
    /// For each province: its row, the end of its pops and the end of its workplaces.
    provinces: Vec<(u32, usize, usize)>,
    workplaces: Vec<WorkplaceId>,
    recipes: Vec<usize>,
    capacity: Vec<Fx>,
}

impl Residents {
    fn of(
        rows: &[u32],
        pops: &PopTable,
        workplaces: &WorkplaceTable,
    ) -> Result<Residents, SystemError> {
        let dead = || SystemError::Failed("a row of the index is not live".to_owned());
        let mut found = Residents::default();
        // The reverse index holds live rows only, so the cells are read by slot:
        // three of each pop would otherwise ask whether it lives.
        let (strata, sizes, wealth) = (
            pops.stratum_column(),
            pops.size_column(),
            pops.wealth_column(),
        );
        for &row in rows {
            let province = ProvinceId::new(row, 0);
            for &id in pops.by_home(province) {
                let at = id.index() as usize;
                found.pops.push(id);
                found
                    .stratum
                    .push(*strata.get(at).ok_or_else(dead)? as usize % STRATA);
                found.size.push(*sizes.get(at).ok_or_else(dead)?);
                found.wealth.push(*wealth.get(at).ok_or_else(dead)?);
            }
            for &id in workplaces.by_province(province) {
                let recipe = workplaces.get_recipe(id).ok_or_else(dead)?;
                found.workplaces.push(id);
                found.recipes.push(recipe as usize % GOODS);
                found
                    .capacity
                    .push(workplaces.get_capacity(id).ok_or_else(dead)?);
            }
            found
                .provinces
                .push((row, found.pops.len(), found.workplaces.len()));
        }
        Ok(found)
    }
}

/// The `market` system, for the market of row `row`: its turn, if this month is one of
/// its own.
#[allow(clippy::too_many_lines)]
fn run_market(
    ctx: &DecideCtx<'_>,
    row: u32,
    _work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    if !takes_turn(row, ctx.slice(), ctx.date()) {
        return Ok(());
    }
    let economy = ctx.resource::<Economy>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let goods = ctx.table::<MarketGoodTable>()?;
    let cash = ctx.table::<MarketTable>()?;
    let treasuries = ctx.table::<TreasuryTable>()?;
    let market = MarketId::new(row, 0);
    let (Some(rows), Some(neighbours), Some(cash_now)) = (
        economy.provinces.get(row as usize),
        economy.neighbours.get(row as usize),
        cash.get_cash(market),
    ) else {
        return Err(SystemError::Failed(format!("no market in row {row}")));
    };
    let here = Residents::of(
        rows,
        ctx.table::<PopTable>()?,
        ctx.table::<WorkplaceTable>()?,
    )?;
    let count = here.pops.len();
    let good_id = |market, good| MarketGoodId::new(good_row(market, good), 0);
    let mut stock = [Fx::ZERO; GOODS];
    let mut price = [Fx::ZERO; GOODS];
    for good in 0..GOODS {
        stock[good] = goods.get_stock(good_id(row, good)).unwrap_or(Fx::ZERO);
        price[good] = goods.get_price(good_id(row, good)).unwrap_or(Fx::ZERO);
    }

    // Work, and what the workplaces make of it. The stock is what the ledger holds plus what
    // this turn makes, less what it takes.
    let mut employed = Vec::with_capacity(count);
    let mut workplaces = Vec::with_capacity(here.workplaces.len());
    let mut used = [Fx::ZERO; GOODS];
    let mut made = [Fx::ZERO; GOODS];
    let (mut pop_start, mut work_start) = (0, 0);
    for &(province, pop_end, work_end) in &here.provinces {
        let seeking: Vec<Fx> = here.size[pop_start..pop_end]
            .iter()
            .map(|size| *size * PARTICIPATION)
            .collect();
        let work = employ(&seeking, &here.capacity[work_start..work_end]).map_err(failed)?;
        employed.extend_from_slice(&work.employed);
        let development = provinces
            .get_development(ProvinceId::new(province, 0))
            .unwrap_or(Fx::ZERO);
        let yield_of = Fx::ONE + development / Fx::from_int(1_000);
        for (at, filled) in (work_start..work_end).zip(&work.filled) {
            let recipe = &economy.recipes[here.recipes[at]];
            let wanted = over_cycle(*filled) * yield_of / UNIT_HEADS;
            let run = recipe.run(wanted, &stock).map_err(failed)?;
            for input in run.used() {
                stock[input.good] -= input.amount;
                used[input.good] += input.amount;
            }
            let mut output = Fx::ZERO;
            for product in run.made() {
                stock[product.good] += product.amount;
                made[product.good] += product.amount;
                output += product.amount;
            }
            workplaces.push((here.workplaces[at], *filled, output));
        }
        (pop_start, work_start) = (pop_end, work_end);
    }
    let supply = stock;

    // Consumption: each basket is priced and delivered once.
    let mut cost = [Fx::ZERO; STRATA];
    for (stratum, basket) in economy.baskets.iter().enumerate() {
        cost[stratum] = basket.cost(&price).map_err(failed)?;
    }
    let mut orders = Vec::with_capacity(count);
    let mut units = [Fx::ZERO; STRATA];
    for at in 0..count {
        let stratum = here.stratum[at];
        let wanted = over_cycle(here.size[at]) / UNIT_HEADS;
        let order = afford(wanted, here.wealth[at], cost[stratum]).map_err(failed)?;
        units[stratum] += order.units;
        orders.push(order);
    }
    let mut demand = [Fx::ZERO; GOODS];
    for (stratum, basket) in economy.baskets.iter().enumerate() {
        basket
            .add_demand(units[stratum], &mut demand)
            .map_err(failed)?;
    }
    let mut fills = [Fx::ONE; GOODS];
    let mut traded = [Fx::ZERO; GOODS];
    for good in 0..GOODS {
        let clearing = clear(supply[good], demand[good]).map_err(failed)?;
        fills[good] = clearing.fill();
        traded[good] = clearing.traded;
        stock[good] -= clearing.traded;
    }
    let mut delivery = Vec::with_capacity(STRATA);
    for basket in &economy.baskets {
        delivery.push(basket.delivered(&price, &fills).map_err(failed)?);
    }
    let mut paid = Vec::with_capacity(count);
    let mut met = Vec::with_capacity(count);
    let mut sales = Fx::ZERO;
    for (at, order) in orders.iter().enumerate() {
        let served = &delivery[here.stratum[at]];
        let payment = served.payment(order.units).map_err(failed)?;
        sales += payment;
        paid.push(payment);
        met.push(order.share * served.met);
    }
    let lost = portions_at(&stock, share_over_cycle(SPOILAGE))
        .map_err(failed)?
        .parts;
    for good in 0..GOODS {
        stock[good] -= lost[good];
    }

    // Pay to those at work, a levy on it for the owner of the province, and the upkeep the
    // owner spends back into the market.
    let at_work: Fx = employed.iter().copied().sum();
    let payroll = if at_work > Fx::ZERO {
        (cash_now + sales) * share_over_cycle(PAID_OUT)
    } else {
        Fx::ZERO
    };
    let wages = apportion(payroll, &employed).map_err(failed)?;
    let rate = effective_rate(TAX_RATE, Fx::ZERO).map_err(failed)?;
    let mut taxes = vec![Fx::ZERO; count];
    // Levied and spent, by the row of the owner.
    let mut owners: BTreeMap<u32, (Fx, Fx)> = BTreeMap::new();
    let mut start = 0;
    for &(province, end, _) in &here.provinces {
        let owner = provinces.get_owner(ProvinceId::new(province, 0));
        if let Some(owner) = owner.filter(|owner| !owner.is_none() && end > start) {
            let due = levy(&wages[start..end], Fx::ZERO, rate).map_err(failed)?;
            taxes[start..end].copy_from_slice(&due.due);
            owners.entry(owner.index()).or_default().0 += due.total;
        }
        start = end;
    }
    for (&owner, (levied, spent)) in &mut owners {
        let held = treasuries
            .get_held(TreasuryId::new(owner, 0))
            .unwrap_or(Fx::ZERO);
        *spent = *levied * UPKEEP + held.max(Fx::ZERO) * share_over_cycle(RELEASE);
    }

    // Births and deaths by how well a pop was served.
    let born_rate = over_cycle(Fx::from_raw(20));
    let (died_rate, died_unmet) = (over_cycle(Fx::from_raw(10)), over_cycle(Fx::from_raw(40)));
    let births: Vec<Fx> = met.iter().map(|met| born_rate * *met).collect();
    let deaths: Vec<Fx> = met
        .iter()
        .map(|met| died_rate + died_unmet * (Fx::ONE - *met))
        .collect();
    let step = change(&here.size, &births, &deaths).map_err(failed)?;
    let after: Vec<Fx> = (0..count)
        .map(|at| here.size[at] + step.born[at] - step.died[at])
        .collect();
    // Some of the destitute move within the market, taking their share of the money, to the
    // best served pop at work of each stratum. Few leave and there are few places to go, so
    // moves stay a small part of the postings of a turn.
    let leaving: Vec<Fx> = met
        .iter()
        .map(|met| over_cycle((DESTITUTE - *met).max(Fx::ZERO)) / Fx::from_int(10))
        .collect();
    let mut havens: [Option<usize>; STRATA] = [None; STRATA];
    for at in 0..count {
        let haven = &mut havens[here.stratum[at]];
        if met[at] >= DESTITUTE
            && employed[at] > Fx::ZERO
            && haven.is_none_or(|best| met[at] > met[best])
        {
            *haven = Some(at);
        }
    }
    let mut pulls = vec![Fx::ZERO; count];
    for at in havens.into_iter().flatten() {
        pulls[at] = employed[at];
    }
    let moves = migrate(&after, &leaving, &pulls).map_err(failed)?;
    let mut carried = vec![Fx::ZERO; count];
    let mut all_carried = Fx::ZERO;
    for at in 0..count {
        if moves.left[at] > Fx::ZERO {
            let held = here.wealth[at] - paid[at] + wages[at] - taxes[at];
            carried[at] = split_holding(held, moves.left[at], after[at]).map_err(failed)?;
            all_carried += carried[at];
        }
    }
    let arrived_heads: Fx = moves.arrived.iter().copied().sum();
    let settled = if arrived_heads > Fx::ZERO {
        apportion(all_carried, &moves.arrived).map_err(failed)?
    } else {
        vec![Fx::ZERO; count]
    };

    // The books of the turn.
    let mut batch = Batch::new();
    let till = MarketTable::cash_cell(market);
    batch.give(till, sales, BOUGHT);
    batch.take(till, payroll, WAGE);
    for good in 0..GOODS {
        let cell = MarketGoodTable::stock_cell(good_id(row, good));
        let unit = Unit::member("good", good as u32);
        if made[good] > Fx::ZERO {
            batch.take_external(unit, made[good], MADE);
            batch.give(cell, made[good], MADE);
        }
        for (amount, reason) in [
            (used[good], USED),
            (traded[good], EATEN),
            (lost[good], SPOILED),
        ] {
            if amount > Fx::ZERO {
                batch.take(cell, amount, reason);
                batch.give_external(unit, amount, reason);
            }
        }
    }
    for (&owner, &(levied, spent)) in &owners {
        let treasury = TreasuryTable::held_cell(TreasuryId::new(owner, 0));
        if levied > Fx::ZERO {
            batch.give(treasury, levied, TAX);
        }
        if spent > Fx::ZERO {
            batch.take(treasury, spent, UPKEEP_REASON);
            batch.give(till, spent, UPKEEP_REASON);
        }
    }
    let (mut born, mut died) = (Fx::ZERO, Fx::ZERO);
    let mut pops = Vec::with_capacity(count);
    for at in 0..count {
        let id = here.pops[at];
        let wealth = PopTable::wealth_cell(id);
        let size = PopTable::size_cell(id);
        if paid[at] > Fx::ZERO {
            batch.take(wealth, paid[at], BOUGHT);
        }
        if wages[at] > Fx::ZERO {
            batch.give(wealth, wages[at], WAGE);
        }
        if taxes[at] > Fx::ZERO {
            batch.take(wealth, taxes[at], TAX);
        }
        if step.born[at] > Fx::ZERO {
            batch.give(size, step.born[at], BORN);
            born += step.born[at];
        }
        if step.died[at] > Fx::ZERO {
            batch.take(size, step.died[at], DIED);
            died += step.died[at];
        }
        // A pop either leaves or takes in: the destitute are no destination.
        if moves.left[at] > Fx::ZERO {
            batch.take(size, moves.left[at], MOVED);
        }
        if carried[at] > Fx::ZERO {
            batch.take(wealth, carried[at], MOVED);
        }
        if moves.arrived[at] > Fx::ZERO {
            batch.give(size, moves.arrived[at], MOVED);
        }
        if settled[at] > Fx::ZERO {
            batch.give(wealth, settled[at], MOVED);
        }
        pops.push((id, met[at], employed[at]));
    }
    if born > Fx::ZERO {
        batch.take_external(PERSON, born, BORN);
    }
    if died > Fx::ZERO {
        batch.give_external(PERSON, died, DIED);
    }

    let mut census = Vec::with_capacity(here.provinces.len());
    let mut start = 0;
    for &(province, end, _) in &here.provinces {
        let population: Fx = (start..end)
            .map(|at| after[at] - moves.left[at] + moves.arrived[at])
            .sum();
        census.push((CensusId::new(province, 0), population));
        start = end;
    }

    // Prices, each from what its own row was offered and asked for.
    let rule = PriceRule {
        modifiers: &economy.prices.modifiers,
        schema: &economy.prices.schema,
        key: PRICE_KEY,
        scope: economy.prices.scope,
    };
    let mut good_turns = Vec::with_capacity(GOODS);
    let mut next = [Fx::ZERO; GOODS];
    for good in 0..GOODS {
        let target = ModifierTarget {
            table: "market_good",
            row: good_row(row, good),
        };
        let inputs = PriceInputs {
            previous: price[good],
            base: base_price(good),
            share: share_over_cycle(PRICE_SHARE),
        };
        let offered = Offered {
            supply: supply[good],
            demand: demand[good],
        };
        let bound = [Some(target.row)];
        next[good] = rule
            .price(target, inputs, &Ctx::new(&offered, &bound))
            .map_err(failed)?
            .value;
        good_turns.push(GoodTurn {
            id: good_id(row, good),
            price_before: price[good],
            price: next[good],
            supply: supply[good],
            demand: demand[good],
            traded: traded[good],
        });
    }

    // Trade: what is left beyond the demand of a turn goes to the neighbours that pay more
    // than the way costs.
    let mut shipments = Vec::new();
    let mut cargo = Vec::new();
    for good in 0..GOODS {
        let spare = stock[good] - demand[good];
        if spare <= Fx::ZERO {
            continue;
        }
        let way = base_price(good) / Fx::from_int(10);
        let dearer: Vec<(u32, Fx)> = neighbours
            .iter()
            .filter_map(|&other| {
                let there = goods.get_price(good_id(other, good))?;
                (there - next[good] > way).then_some((other, there))
            })
            .collect();
        let share = spare / Fx::from_int(dearer.len().max(1) as i64);
        for (other, there) in dearer {
            let cash_there = cash.get_cash(MarketId::new(other, 0)).unwrap_or(Fx::ZERO);
            let amount = share.min(cash_there.max(Fx::ZERO) / there);
            if amount > Fx::ZERO {
                shipments.push(Shipment::new(row, other, amount).within(1));
                cargo.push((good, other, there));
            }
        }
    }
    let plan = allocate(&economy.network, &shipments, FlowBudget::UNLIMITED).map_err(failed)?;
    let legs: Vec<Export> = shipments
        .iter()
        .zip(&plan.unmet)
        .zip(cargo)
        .filter_map(|((shipment, unmet), (good, to, price))| {
            let amount = shipment.amount - *unmet;
            (amount > Fx::ZERO).then_some(Export {
                good,
                to,
                amount,
                price,
            })
        })
        .collect();

    out.emit(
        u64::from(row),
        Turn {
            batch,
            pops,
            workplaces,
            goods: good_turns,
            census,
        },
    );
    if !legs.is_empty() {
        // Sorted after the turn of every market of the tick.
        let after_turns = u64::try_from(economy.markets()).unwrap_or(u64::MAX);
        out.emit(after_turns + u64::from(row), Exports { from: row, legs });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markets_take_one_turn_a_cycle_and_the_days_share_them_evenly() {
        // As many markets as the `s30k` profile has, over the days of a staggered month.
        let (markets, days) = (409u32, 27u64);
        let turns = |day: u64, month: u8| {
            let slice = Slice::new(day, days);
            let date = Date {
                year: 1,
                month,
                day: 1,
            };
            (0..markets)
                .filter(|&row| slice.contains(u64::from(row)) && takes_turn(row, slice, date))
                .count()
        };
        for row in 0..markets {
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
        let loads: Vec<usize> = (1..=12)
            .flat_map(|month| (0..days).map(move |day| (day, month)))
            .map(|(day, month)| turns(day, month))
            .collect();
        assert_eq!(
            (loads.iter().min(), loads.iter().max()),
            (Some(&5), Some(&6))
        );
    }

    #[test]
    fn a_turn_applies_the_rates_of_every_month_it_covers() {
        assert_eq!(over_cycle(Fx::from_int(200)), Fx::from_int(600));
        // 1 - 0.95^3 and 1 - 0.75^3, to the four places of `Fx`.
        assert_eq!(share_over_cycle(SPOILAGE), Fx::from_raw(1_427));
        assert_eq!(share_over_cycle(PRICE_SHARE), Fx::from_raw(5_782));
    }
}
