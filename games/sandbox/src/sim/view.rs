//! One way to read the world from every place the game reads it: a snapshot
//! (command validation), a decide system's context, an effect or event handler's
//! context. Commands and the AI share their checks through it, and the rule
//! language reads the tables through [`WorldData`].

use parva_rules::event::{EventRuntime, event_age_days_in_slot};
use parva_rules::{ColumnRef, DataSource, Moment, Value};
use parva_sim::{
    ApplyCtx, DecideCtx, EventHistoryTable, Fx, RowId, Snapshot, Table, TableAccessError,
};

use super::calendar::date_of;
use super::econ::tables::{MarketGoodTable, MarketTable};
use super::resources::Resources;
use super::tables::{CountryTable, ProvinceTable};

/// Read access to the world's tables.
pub trait View {
    /// The table of type `T`.
    ///
    /// # Errors
    ///
    /// Fails when the world has no such table or the caller may not read it.
    fn table<T: Table>(&self) -> Result<&T, TableAccessError>;

    /// The tick being processed (for a snapshot: the tick it was taken at).
    fn now(&self) -> u64;
}

impl View for Snapshot {
    fn table<T: Table>(&self) -> Result<&T, TableAccessError> {
        Snapshot::table::<T>(self).ok_or(TableAccessError::Missing {
            table: T::table_meta().name,
        })
    }

    fn now(&self) -> u64 {
        self.tick()
    }
}

impl View for DecideCtx<'_> {
    fn table<T: Table>(&self) -> Result<&T, TableAccessError> {
        DecideCtx::table::<T>(self)
    }

    fn now(&self) -> u64 {
        self.tick()
    }
}

impl View for ApplyCtx<'_> {
    fn table<T: Table>(&self) -> Result<&T, TableAccessError> {
        ApplyCtx::table::<T>(self)
    }

    fn now(&self) -> u64 {
        self.tick()
    }
}

/// A row id as the rule language sees it: the slot, or no row.
fn row_of<I: RowId>(id: I) -> Value {
    Value::Row((!id.is_none()).then(|| id.index()))
}

/// An unsigned number as a rule value, saturating.
fn number(value: u64) -> Value {
    Value::Fx(Fx::from_int(i64::try_from(value).unwrap_or(i64::MAX)))
}

/// The world's tables as a rule-language [`DataSource`].
///
/// A table the reader may not read, a row that does not exist and a column the
/// rules cannot read all answer `None`, which the language turns into the type's
/// default. `had_event` needs the event runtime resource and the
/// `event_history` table; a reader that declared neither sees no event.
pub struct WorldData<'a, V: View + Resources + ?Sized>(pub &'a V);

impl<V: View + Resources + ?Sized> DataSource for WorldData<'_, V> {
    fn moment(&self) -> Moment {
        let tick = self.0.now();
        let date = date_of(tick);
        Moment {
            tick,
            year: date.year,
            month: date.month,
            day: date.day,
        }
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        let runtime = self.0.resource::<EventRuntime>().ok()?;
        let history = self.0.table::<EventHistoryTable>().ok()?;
        // Countries and provinces are never removed, so a slot names one row.
        event_age_days_in_slot(runtime.set(), history, self.0.now(), id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        fn slots<I: RowId>(ids: impl Iterator<Item = I>, limit: usize) -> Vec<u32> {
            ids.take(limit).map(RowId::index).collect()
        }
        match table {
            "country" => self
                .0
                .table::<CountryTable>()
                .map(|table| slots(table.ids(), limit)),
            "province" => self
                .0
                .table::<ProvinceTable>()
                .map(|table| slots(table.ids(), limit)),
            "market" => self
                .0
                .table::<MarketTable>()
                .map(|table| slots(table.ids(), limit)),
            "market_good" => self
                .0
                .table::<MarketGoodTable>()
                .map(|table| slots(table.ids(), limit)),
            _ => return Vec::new(),
        }
        .unwrap_or_default()
    }

    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        let row = usize::try_from(row).ok()?;
        match column.table {
            "province" => {
                let table = self.0.table::<ProvinceTable>().ok()?;
                match column.column {
                    "owner" => table.owner_column().get(row).map(|id| row_of(*id)),
                    "kind" => table.kind_column().get(row).map(|v| number(u64::from(*v))),
                    "development" => table.development_column().get(row).map(|v| Value::Fx(*v)),
                    "population" => table.population_column().get(row).map(|v| Value::Fx(*v)),
                    "besieger" => table.besieger_column().get(row).map(|id| row_of(*id)),
                    "siege_days" => table
                        .siege_days_column()
                        .get(row)
                        .map(|v| number(u64::from(*v))),
                    "garrison_strength" => table
                        .garrison_strength_column()
                        .get(row)
                        .map(|v| Value::Fx(*v)),
                    _ => None,
                }
            }
            "country" => {
                let table = self.0.table::<CountryTable>().ok()?;
                match column.column {
                    "tag" => table.tag_column().get(row).map(|v| number(u64::from(*v))),
                    "capital" => table.capital_column().get(row).map(|id| row_of(*id)),
                    "treasury" => table.treasury_column().get(row).map(|v| Value::Fx(*v)),
                    "tax_rate" => table.tax_rate_column().get(row).map(|v| Value::Fx(*v)),
                    "stability" => table.stability_column().get(row).map(|v| Value::Fx(*v)),
                    "ai" => table.ai_column().get(row).map(|v| Value::Bool(*v)),
                    "at_war" => table.at_war_column().get(row).map(|v| Value::Bool(*v)),
                    "enemy" => table.enemy_column().get(row).map(|id| row_of(*id)),
                    "truce_until" => table.truce_until_column().get(row).map(|v| number(*v)),
                    "army_strength" => table.army_strength_column().get(row).map(|v| Value::Fx(*v)),
                    _ => None,
                }
            }
            "market" => {
                let table = self.0.table::<MarketTable>().ok()?;
                match column.column {
                    "region" => table
                        .region_column()
                        .get(row)
                        .map(|v| number(u64::from(*v))),
                    "cash" => table.cash_column().get(row).map(|v| Value::Fx(*v)),
                    _ => None,
                }
            }
            "market_good" => {
                let table = self.0.table::<MarketGoodTable>().ok()?;
                match column.column {
                    "market" => table.market_column().get(row).map(|id| row_of(*id)),
                    "good" => table.good_column().get(row).map(|v| number(u64::from(*v))),
                    "stock" => table.stock_column().get(row).map(|v| Value::Fx(*v)),
                    "price" => table.price_column().get(row).map(|v| Value::Fx(*v)),
                    "price_before" => table.price_before_column().get(row).map(|v| Value::Fx(*v)),
                    "supply" => table.supply_column().get(row).map(|v| Value::Fx(*v)),
                    "demand" => table.demand_column().get(row).map(|v| Value::Fx(*v)),
                    "traded" => table.traded_column().get(row).map(|v| Value::Fx(*v)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
