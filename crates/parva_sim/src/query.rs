//! A generic query over the world's tables.
//!
//! The typed API of a generated table is fast and checked at compile time, but
//! it needs the table's Rust type. The command line, the inspector and agents
//! have only names: they ask "the rows of `country` whose `treasury` is below
//! 100, richest first" with a [`Query`], and read the cells as [`CellValue`]s
//! through reflection. Nothing here is a second source of truth: a query reads
//! the same columns the typed accessors do.
//!
//! A query is `table`, `filters` (all must hold), `select` (empty selects every
//! column), an optional `order` and a `limit`. Rows come back in slot order
//! unless ordered; equal keys keep slot order, so the answer never depends on
//! the sort algorithm. [`QueryResult::matched`] counts every matching row, not
//! only the `limit` that were returned.
//!
//! A [`Query`] is validated before it runs: unknown table or column, a value of
//! a kind the column cannot be compared with, a filter or an order on a history
//! ring, and a `limit` of `0` or past [`MAX_QUERY_LIMIT`] are errors, not empty
//! results.

use std::cmp::Ordering;

use crate::reflect::{CellValue, ColumnMeta, TableMeta, ValueKind};
use crate::table::AnyTable;
use crate::world::{Snapshot, World};

/// The limit of a [`Query::new`] query.
pub const DEFAULT_QUERY_LIMIT: u32 = 1_000;
/// The largest accepted limit.
pub const MAX_QUERY_LIMIT: u32 = 1_000_000;

/// How a filter compares a cell with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    /// `==`.
    Eq,
    /// `!=`.
    Ne,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
}

impl CmpOp {
    /// Whether `ordering` (cell against value) satisfies the operator.
    pub const fn holds(self, ordering: Ordering) -> bool {
        match self {
            CmpOp::Eq => ordering.is_eq(),
            CmpOp::Ne => ordering.is_ne(),
            CmpOp::Lt => ordering.is_lt(),
            CmpOp::Le => ordering.is_le(),
            CmpOp::Gt => ordering.is_gt(),
            CmpOp::Ge => ordering.is_ge(),
        }
    }
}

/// Sort direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Smallest first.
    Asc,
    /// Largest first.
    Desc,
}

/// One condition on a row: `column <op> value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    /// The column.
    pub column: String,
    /// The comparison.
    pub op: CmpOp,
    /// What the cell is compared with.
    pub value: CellValue,
}

/// A request for rows. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The table.
    pub table: String,
    /// Conditions that must all hold.
    pub filters: Vec<Filter>,
    /// Columns to return; empty means every column, in declaration order.
    pub select: Vec<String>,
    /// Sort column and direction.
    pub order: Option<(String, Dir)>,
    /// Most rows to return.
    pub limit: u32,
}

impl Query {
    /// Every row of `table`, up to [`DEFAULT_QUERY_LIMIT`].
    pub fn new(table: impl Into<String>) -> Query {
        Query {
            table: table.into(),
            filters: Vec::new(),
            select: Vec::new(),
            order: None,
            limit: DEFAULT_QUERY_LIMIT,
        }
    }

    /// Adds the condition `column <op> value`.
    #[must_use]
    pub fn filter(mut self, column: impl Into<String>, op: CmpOp, value: CellValue) -> Query {
        self.filters.push(Filter {
            column: column.into(),
            op,
            value,
        });
        self
    }

    /// Returns only these columns.
    #[must_use]
    pub fn select<I, S>(mut self, columns: I) -> Query
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.select = columns.into_iter().map(Into::into).collect();
        self
    }

    /// Sorts by `column`.
    #[must_use]
    pub fn order_by(mut self, column: impl Into<String>, dir: Dir) -> Query {
        self.order = Some((column.into(), dir));
        self
    }

    /// Returns at most `limit` rows.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Query {
        self.limit = limit;
        self
    }
}

/// Why a query was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// The world has no such table.
    #[error("unknown table `{0}`")]
    UnknownTable(String),
    /// The table has no such column.
    #[error("table `{table}` has no column `{column}`")]
    UnknownColumn {
        /// The table.
        table: String,
        /// The missing column.
        column: String,
    },
    /// The value cannot be compared with the column's values.
    #[error("column `{column}` holds {expected} values, not {got}")]
    TypeMismatch {
        /// The column.
        column: String,
        /// The kind of value the column holds.
        expected: &'static str,
        /// The kind of the value given.
        got: &'static str,
    },
    /// A filter or an order on a history ring.
    #[error("column `{column}` is a series and cannot be filtered or ordered")]
    NotComparable {
        /// The column.
        column: String,
    },
    /// `limit` is `0` or past [`MAX_QUERY_LIMIT`].
    #[error("limit {0} is outside 1..={MAX_QUERY_LIMIT}")]
    LimitOutOfRange(u32),
}

/// One returned row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryRow {
    /// Slot of the row.
    pub index: u32,
    /// Generation of the slot, so `(index, generation)` is the row's id.
    pub generation: u32,
    /// The selected cells, in the order of [`QueryResult::columns`].
    pub cells: Vec<CellValue>,
}

/// The answer to a [`Query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryResult {
    /// The table.
    pub table: &'static str,
    /// The returned columns.
    pub columns: Vec<&'static str>,
    /// How many live rows matched the filters (the rows returned may be fewer:
    /// the limit).
    pub matched: u64,
    /// The rows, at most `limit`.
    pub rows: Vec<QueryRow>,
}

struct ResolvedFilter<'a> {
    column: &'a dyn crate::column::AnyColumn,
    name: &'static str,
    op: CmpOp,
    value: &'a CellValue,
}

fn resolve<'a>(
    table: &'a dyn AnyTable,
    meta: &'static TableMeta,
    name: &str,
) -> Result<(&'static ColumnMeta, &'a dyn crate::column::AnyColumn), QueryError> {
    let unknown = || QueryError::UnknownColumn {
        table: meta.name.to_owned(),
        column: name.to_owned(),
    };
    let column_meta = meta.column(name).ok_or_else(unknown)?;
    let column = table.column_by_name(name).ok_or_else(unknown)?;
    Ok((column_meta, column))
}

fn check_comparable(meta: &ColumnMeta, value: Option<&CellValue>) -> Result<(), QueryError> {
    let kind = ValueKind::of_column(meta);
    if kind == Some(ValueKind::Series) {
        return Err(QueryError::NotComparable {
            column: meta.name.to_owned(),
        });
    }
    if let (Some(kind), Some(value)) = (kind, value)
        && !kind.comparable_with(value.kind())
    {
        return Err(QueryError::TypeMismatch {
            column: meta.name.to_owned(),
            expected: kind.name(),
            got: value.kind().name(),
        });
    }
    Ok(())
}

fn run(world: &World, query: &Query) -> Result<QueryResult, QueryError> {
    if query.limit == 0 || query.limit > MAX_QUERY_LIMIT {
        return Err(QueryError::LimitOutOfRange(query.limit));
    }
    let table = world
        .any_table(&query.table)
        .ok_or_else(|| QueryError::UnknownTable(query.table.clone()))?;
    let meta = table.meta();

    let mut filters = Vec::with_capacity(query.filters.len());
    for filter in &query.filters {
        let (column_meta, column) = resolve(table, meta, &filter.column)?;
        check_comparable(column_meta, Some(&filter.value))?;
        filters.push(ResolvedFilter {
            column,
            name: column_meta.name,
            op: filter.op,
            value: &filter.value,
        });
    }

    let mut selected = Vec::new();
    if query.select.is_empty() {
        for column_meta in meta.columns {
            selected.push(resolve(table, meta, column_meta.name)?);
        }
    } else {
        for name in &query.select {
            selected.push(resolve(table, meta, name)?);
        }
    }

    let order = match &query.order {
        Some((name, dir)) => {
            let (column_meta, column) = resolve(table, meta, name)?;
            check_comparable(column_meta, None)?;
            Some((column, *dir))
        }
        None => None,
    };

    // Rows that pass every filter, with their sort key when ordered.
    let mut matches: Vec<(u32, u32, Option<CellValue>)> = Vec::new();
    for (slot, generation) in table.live_slot_list() {
        let row = slot as usize;
        let mut keep = true;
        for filter in &filters {
            let cell = filter.column.cell_value(row);
            let ordering = cell.as_ref().and_then(|cell| cell.compare(filter.value));
            match ordering {
                Some(ordering) if filter.op.holds(ordering) => {}
                Some(_) => {
                    keep = false;
                    break;
                }
                // The kind of a non-relation id column is unknown until a cell
                // is read; a value that cannot be compared is a type error then.
                None => {
                    return Err(QueryError::TypeMismatch {
                        column: filter.name.to_owned(),
                        expected: cell.as_ref().map_or("a value", |cell| cell.kind().name()),
                        got: filter.value.kind().name(),
                    });
                }
            }
        }
        if keep {
            let key = order.and_then(|(column, _)| column.cell_value(row));
            matches.push((slot, generation, key));
        }
    }
    let matched = matches.len() as u64;

    if let Some((_, dir)) = order {
        // Two keys of one column always compare: the kinds that do not (series)
        // were refused above, and a column of unknown kind holds ids.
        matches.sort_by(|a, b| {
            let ordering = match (&a.2, &b.2) {
                (Some(a), Some(b)) => a.compare(b).unwrap_or(Ordering::Equal),
                _ => Ordering::Equal,
            };
            let ordering = match dir {
                Dir::Asc => ordering,
                Dir::Desc => ordering.reverse(),
            };
            ordering.then(a.0.cmp(&b.0))
        });
    }

    let rows = matches
        .into_iter()
        .take(query.limit as usize)
        .map(|(slot, generation, _)| QueryRow {
            index: slot,
            generation,
            cells: selected
                .iter()
                .filter_map(|(_, column)| column.cell_value(slot as usize))
                .collect(),
        })
        .collect();

    Ok(QueryResult {
        table: meta.name,
        columns: selected.iter().map(|(meta, _)| meta.name).collect(),
        matched,
        rows,
    })
}

impl World {
    /// Runs a [`Query`] over the table it names. See the [`query`](self) module.
    pub fn query(&self, query: &Query) -> Result<QueryResult, QueryError> {
        run(self, query)
    }
}

impl Snapshot {
    /// Runs a [`Query`] on the snapshot (see [`World::query`]).
    pub fn query(&self, query: &Query) -> Result<QueryResult, QueryError> {
        run(self.as_world(), query)
    }
}
