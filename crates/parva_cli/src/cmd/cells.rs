//! Cells and rows as the commands print them, and the world as the rule
//! language reads it.
//!
//! [`CellOut`] is the lossless JSON form of a [`CellValue`]: integers stay
//! integers (a consumer that keeps numbers in `f64` loses nothing it did not
//! already lose), a fixed-point number is its exact decimal text, an id is
//! `index:generation`. [`WorldData`] is a [`DataSource`] over any [`World`]
//! through reflection, so `--where` and `--expr` can read tables the command
//! has never heard of; [`rule_schema`] describes those tables to the rule
//! language.

use parva_det::Fx;
use parva_rules::{ColumnRef, DataSource, Moment, Schema, Value};
use parva_sim::reflect::TableMeta;
use parva_sim::{CellValue, World};
use schemars::JsonSchema;
use serde::Serialize;

use crate::codes;
use crate::output::CliError;

/// A cell, with its kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CellOut {
    /// A `bool`.
    Bool(bool),
    /// An unsigned integer.
    Unsigned(u64),
    /// A signed integer.
    Signed(i64),
    /// A fixed-point number, as exact decimal text (`12.5`).
    Fx(String),
    /// A row id, `index:generation`, or `none`.
    Id(String),
    /// The samples of a history ring, oldest first.
    Series(Vec<CellOut>),
}

impl CellOut {
    /// The printed form of `value`.
    pub fn of(value: &CellValue) -> CellOut {
        match value {
            CellValue::Bool(value) => CellOut::Bool(*value),
            CellValue::Unsigned(value) => CellOut::Unsigned(*value),
            CellValue::Signed(value) => CellOut::Signed(*value),
            CellValue::Fx(value) => CellOut::Fx(value.to_string()),
            CellValue::Id(raw) => CellOut::Id(id_text(*raw)),
            CellValue::Series(samples) => {
                CellOut::Series(samples.iter().map(CellOut::of).collect())
            }
        }
    }

    /// The value on one line, for text output.
    pub fn text(&self) -> String {
        match self {
            CellOut::Bool(value) => value.to_string(),
            CellOut::Unsigned(value) => value.to_string(),
            CellOut::Signed(value) => value.to_string(),
            CellOut::Fx(text) | CellOut::Id(text) => text.clone(),
            CellOut::Series(samples) => {
                let parts: Vec<String> = samples.iter().map(CellOut::text).collect();
                format!("[{}]", parts.join(", "))
            }
        }
    }
}

/// `index:generation` of a packed row id (`generation << 32 | index`), or `none`.
pub(crate) fn id_text(raw: u64) -> String {
    let (index, generation) = split_id(raw);
    if index == u32::MAX {
        "none".to_owned()
    } else {
        format!("{index}:{generation}")
    }
}

/// The slot index and the generation of a packed row id.
pub(crate) fn split_id(raw: u64) -> (u32, u32) {
    // The two halves of the packed form.
    (
        u32::try_from(raw & u64::from(u32::MAX)).unwrap_or(u32::MAX),
        u32::try_from(raw >> 32).unwrap_or(u32::MAX),
    )
}

/// The tables of `world` and the scopes of the rule language over them: one
/// scope per table, named like the table, the table `first` (when it has one)
/// as scope `0`. A table whose name is no rule-language identifier has no scope.
///
/// # Errors
///
/// `query.rejected` when the tables cannot be described to the language (a
/// relation to a table the world does not have).
pub(crate) fn rule_schema(world: &World, first: Option<&str>) -> Result<Schema, CliError> {
    let metas: Vec<&'static TableMeta> = world
        .table_names()
        .filter_map(|name| world.any_table(name).map(|table| table.meta()))
        .collect();
    let mut schema = Schema::new(&metas).map_err(|error| {
        CliError::new(
            codes::QUERY_REJECTED,
            format!("the world's tables cannot be described to the rule language: {error}"),
        )
    })?;
    let mut names: Vec<&str> = metas.iter().map(|meta| meta.name).collect();
    if let Some(first) = first
        && let Some(position) = names.iter().position(|name| *name == first)
    {
        let name = names.remove(position);
        names.insert(0, name);
    }
    for name in names {
        // A name the language refuses (a keyword) simply has no scope.
        if let Ok(next) = schema.clone().with_scope(name, name) {
            schema = next;
        }
    }
    Ok(schema)
}

/// A world read by the rule language.
pub(crate) struct WorldData<'a> {
    world: &'a World,
    moment: Moment,
}

impl<'a> WorldData<'a> {
    /// Reads `world`, answering the clock calls with `moment`.
    pub(crate) fn new(world: &'a World, moment: Moment) -> WorldData<'a> {
        WorldData { world, moment }
    }
}

/// An unsigned or signed integer as a rule number, saturating.
fn number_of(value: i128) -> Value {
    let clamped = i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX });
    Value::Fx(Fx::from_int(clamped))
}

impl DataSource for WorldData<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        let table = self.world.any_table(column.table)?;
        // A row that is not live does not exist.
        let (_, live) = table.slot_info(row)?;
        if !live {
            return None;
        }
        let cells = table.column_by_name(column.column)?;
        match cells.cell_value(usize::try_from(row).ok()?)? {
            CellValue::Bool(value) => Some(Value::Bool(value)),
            CellValue::Unsigned(value) => Some(number_of(i128::from(value))),
            CellValue::Signed(value) => Some(number_of(i128::from(value))),
            CellValue::Fx(value) => Some(Value::Fx(value)),
            CellValue::Id(raw) => {
                let (index, generation) = split_id(raw);
                if index == u32::MAX {
                    return Some(Value::Row(None));
                }
                // An id whose row was removed (or reused) is no row.
                let target = column.target_table(self.world, table.meta())?;
                let live_now = target
                    .slot_info(index)
                    .is_some_and(|(current, live)| live && current == generation);
                Some(Value::Row(live_now.then_some(index)))
            }
            CellValue::Series(_) => None,
        }
    }

    fn moment(&self) -> Moment {
        self.moment
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        self.world
            .any_table(table)
            .map(|table| {
                table
                    .live_slot_list()
                    .into_iter()
                    .take(limit)
                    .map(|(slot, _)| slot)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Resolves the table a relation column points at.
trait RelationTarget {
    fn target_table<'w>(
        &self,
        world: &'w World,
        source: &'static TableMeta,
    ) -> Option<&'w dyn parva_sim::AnyTable>;
}

impl RelationTarget for ColumnRef {
    fn target_table<'w>(
        &self,
        world: &'w World,
        source: &'static TableMeta,
    ) -> Option<&'w dyn parva_sim::AnyTable> {
        let target = source.column(self.column)?.relation?;
        world.any_table(target)
    }
}
