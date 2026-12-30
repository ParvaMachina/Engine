//! The economy of the sandbox (ADR-024): the tables of markets, their goods,
//! the cohorts of people and the workplaces, and the books of what is held.
//!
//! Money, goods and people are **balances** ([`parva_sim::ledger`]): the
//! treasury of a country, the cash of a market, the wealth and the head count of
//! a cohort and the stock of a market change only by a posting. So nothing comes
//! out of nowhere: what enters or leaves the world is posted against the other
//! world under a reason.
//!
//! A market is one leaf region of the map. The cohorts and workplaces stand in
//! the rows of their market, one after another, which is a matter of speed only.

use parva_sim::ledger::{ApportionError, BalanceCell, Batch, Ledger, Reason, Unit, apportion};
use parva_sim::{Fx, World, WorldError, ledger};

use super::tables::{CountryTable, ProvinceId};

pub mod setup;
pub mod tables;

use tables::{CohortId, CohortTable, MarketGoodTable, MarketTable, WorkplaceTable};

/// The unit of money.
pub const GOLD: Unit = Unit::named("gold");
/// The unit of head counts, which are kept in thousands.
pub const PERSON: Unit = Unit::named("person");

/// The taxes a country collects.
pub const TAX: Reason = Reason::new("tax");
/// What a country pays its armies.
pub const UPKEEP: Reason = Reason::new("upkeep");
/// What a country pays for a construction.
pub const CONSTRUCTION: Reason = Reason::new("construction");
/// What the content's events give and take.
pub const EVENT: Reason = Reason::new("event");

/// The most markets a save is read with; a market is a region of the map.
pub const MAX_MARKET_ROWS_READ: usize = 1 << 12;
/// The most goods of markets a save is read with.
pub const MAX_MARKET_GOOD_ROWS_READ: usize = 1 << 16;
/// The most cohorts a save is read with.
pub const MAX_COHORT_ROWS_READ: usize = 1 << 19;
/// The most workplaces a save is read with.
pub const MAX_WORKPLACE_ROWS_READ: usize = 1 << 19;
/// The most external accounts a save is read with: one per unit and reason.
pub const MAX_EXTERNAL_ROWS_READ: usize = 1 << 16;
/// The most ledger lines a save is read with: one per account and reason.
pub const MAX_LINE_ROWS_READ: usize = 1 << 18;

/// The balances of the sandbox. Every table with a `#[balance]` is in it.
pub fn books() -> Ledger {
    Ledger::new()
        .table::<CountryTable>()
        .table::<MarketTable>()
        .table::<MarketGoodTable>()
        .table::<CohortTable>()
}

/// Adds the empty tables of the economy and of the ledger to `world`.
///
/// # Errors
///
/// [`WorldError`] when one is already there.
pub fn add_tables(world: &mut World) -> Result<(), WorldError> {
    world.insert(MarketTable::new())?;
    world.insert(MarketGoodTable::new())?;
    world.insert(CohortTable::new())?;
    world.insert(WorkplaceTable::new())?;
    ledger::add_tables(world)
}

/// The cohorts of `provinces` and their head counts.
fn people(cohorts: &CohortTable, provinces: &[ProvinceId]) -> (Vec<CohortId>, Vec<Fx>) {
    provinces
        .iter()
        .flat_map(|province| cohorts.by_home(*province))
        .map(|id| (*id, cohorts.get_size(*id).unwrap_or_default()))
        .unzip()
}

/// Adds to `batch` the legs that hand `amount` from `payer` to the people of
/// `province` as wages, in proportion to their numbers. When nobody lives there
/// the people of `elsewhere`, the provinces of the country that pays, take it;
/// with nobody there either, the money leaves the world.
///
/// # Errors
///
/// [`ApportionError`] when a head count is negative.
pub fn pay_wages(
    batch: &mut Batch,
    cohorts: &CohortTable,
    province: ProvinceId,
    elsewhere: &[ProvinceId],
    payer: BalanceCell,
    amount: Fx,
    reason: Reason,
) -> Result<(), ApportionError> {
    for provinces in [std::slice::from_ref(&province), elsewhere] {
        let (ids, sizes) = people(cohorts, provinces);
        match apportion(amount, &sizes) {
            Ok(parts) => {
                batch.take(payer, amount, reason);
                for (id, part) in ids.iter().zip(parts) {
                    batch.give(CohortTable::wealth_cell(*id), part, reason);
                }
                return Ok(());
            }
            Err(ApportionError::NoWeight) => {}
            Err(error) => return Err(error),
        }
    }
    batch
        .take(payer, amount, reason)
        .give_external(GOLD, amount, reason);
    Ok(())
}
