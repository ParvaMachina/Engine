//! One way to read the world from every place the game reads it: a snapshot
//! (command validation), a decide system's context, an effect or event handler's
//! context. Commands and the AI share their checks through it, and the rule
//! language reads the tables through [`WorldData`].

use parva_rules::{ColumnRef, DataSource, Value};
use parva_sim::{ApplyCtx, DecideCtx, Fx, RowId, Snapshot, Table, TableAccessError};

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
/// default.
pub struct WorldData<'a, V: View + ?Sized>(pub &'a V);

impl<V: View + ?Sized> DataSource for WorldData<'_, V> {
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
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
