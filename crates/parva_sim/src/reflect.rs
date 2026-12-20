//! Table metadata (reflection).
//!
//! The derive emits one static [`TableMeta`] per table: column names, value
//! types, relation targets and whether a column is part of the canonical state.
//! The rule language scopes, the inspector and the save format read it.
//!
//! Besides the shape, reflection can read one cell as a [`CellValue`]: a small
//! dynamic value that the generic query API ([`query`](mod@crate::query)) and the
//! state diff ([`diff`](mod@crate::diff)) work with, so that neither needs the
//! table's Rust type.

use std::cmp::Ordering;

use parva_det::Fx;

use crate::history::HistoryEvery;

/// How rows of a table come and go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    /// Rows are only ever appended; ids are never recycled.
    Static,
    /// Rows can be removed; slots are recycled (LIFO) with a new generation.
    Dynamic,
    /// A relation between two rows: dynamic, with a unique `(first, second)`
    /// key and an index over it (see [`PairMeta`], [`PairIndex`](crate::PairIndex)).
    Pair,
}

/// Which two columns key a [`TableKind::Pair`] table, and whether the pair is
/// unordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairMeta {
    /// Name of the first key column.
    pub first: &'static str,
    /// Name of the second key column.
    pub second: &'static str,
    /// Whether `(a, b)` and `(b, a)` are the same pair. The stored row is
    /// normalized so that the smaller raw id comes first.
    pub symmetric: bool,
}

/// A history ring the derive added next to a column (`#[history(..)]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryMeta {
    /// Name of the generated ring column (`<source>_history`).
    pub column: &'static str,
    /// Name of the column that is sampled.
    pub source: &'static str,
    /// Type name of the sampled value.
    pub value_ty: &'static str,
    /// Number of samples the ring keeps.
    pub len: u32,
    /// How often the sampling system records a value.
    pub every: HistoryEvery,
}

/// Metadata of one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnMeta {
    /// Field name.
    pub name: &'static str,
    /// Value type name ([`Cell::TYPE_NAME`](crate::Cell::TYPE_NAME)).
    pub ty: &'static str,
    /// Name of the table this column points at, for relation columns.
    pub relation: Option<&'static str>,
    /// Whether the column is part of the canonical state, i.e. saved and
    /// hashed. `#[save(skip)]` and `#[derived]` columns are not.
    pub canonical: bool,
    /// Whether the column is recomputed from other state (`#[derived]`).
    pub derived: bool,
}

/// Metadata of one table.
#[derive(Debug)]
pub struct TableMeta {
    /// Table name, unique inside a [`World`](crate::World).
    pub name: &'static str,
    /// Static or dynamic rows.
    pub kind: TableKind,
    /// Name of the generated id type.
    pub id_type: &'static str,
    /// Columns in declaration order, the generated history rings last.
    pub columns: &'static [ColumnMeta],
    /// The key of a [`TableKind::Pair`] table.
    pub pair: Option<PairMeta>,
    /// The history rings, in declaration order of their source columns.
    pub histories: &'static [HistoryMeta],
}

impl TableMeta {
    /// The column called `name`.
    pub fn column(&self, name: &str) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// Columns that are part of the canonical state, in declaration order.
    pub fn canonical_columns(&self) -> impl Iterator<Item = &'static ColumnMeta> {
        self.columns.iter().filter(|column| column.canonical)
    }

    /// Relation columns, in declaration order.
    pub fn relation_columns(&self) -> impl Iterator<Item = &'static ColumnMeta> {
        self.columns
            .iter()
            .filter(|column| column.relation.is_some())
    }
}

/// Types that describe themselves. Implemented by the derive for each table.
pub trait Reflect {
    /// The static metadata of the type.
    fn table_meta() -> &'static TableMeta;
}

/// The kind of value a column holds, as reflection sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ValueKind {
    /// `bool`.
    Bool,
    /// `u8`, `u16`, `u32`, `u64`.
    Unsigned,
    /// `i32`, `i64`.
    Signed,
    /// A fixed-point number.
    Fx,
    /// A row id (any table).
    Id,
    /// A history ring.
    Series,
}

impl ValueKind {
    /// The kind of `column`'s values, or `None` for a type reflection does not
    /// know by name (a non-relation id column, for instance).
    pub fn of_column(column: &ColumnMeta) -> Option<ValueKind> {
        if column.relation.is_some() {
            return Some(ValueKind::Id);
        }
        match column.ty {
            "bool" => Some(ValueKind::Bool),
            "u8" | "u16" | "u32" | "u64" => Some(ValueKind::Unsigned),
            "i32" | "i64" => Some(ValueKind::Signed),
            "Fx" => Some(ValueKind::Fx),
            "Ring" => Some(ValueKind::Series),
            _ => None,
        }
    }

    /// Lowercase name, for messages.
    pub const fn name(self) -> &'static str {
        match self {
            ValueKind::Bool => "bool",
            ValueKind::Unsigned => "unsigned integer",
            ValueKind::Signed => "signed integer",
            ValueKind::Fx => "fixed-point number",
            ValueKind::Id => "row id",
            ValueKind::Series => "series",
        }
    }

    /// Whether a value of kind `other` can be compared with a value of this kind.
    pub const fn comparable_with(self, other: ValueKind) -> bool {
        matches!(
            (self, other),
            (ValueKind::Bool, ValueKind::Bool)
                | (ValueKind::Fx, ValueKind::Fx)
                | (ValueKind::Id, ValueKind::Id)
                | (
                    ValueKind::Unsigned | ValueKind::Signed,
                    ValueKind::Unsigned | ValueKind::Signed
                )
        )
    }
}

/// One cell, read through reflection.
///
/// Integers are widened to 64 bits; an id is its packed raw form
/// (`generation << 32 | index`, [`RowId::to_raw`](crate::RowId::to_raw)); a
/// history ring is its samples from the oldest to the newest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CellValue {
    /// A `bool`.
    Bool(bool),
    /// An unsigned integer.
    Unsigned(u64),
    /// A signed integer.
    Signed(i64),
    /// A fixed-point number.
    Fx(Fx),
    /// A row id in its raw form.
    Id(u64),
    /// The samples of a history ring, oldest first.
    Series(Vec<CellValue>),
}

impl CellValue {
    /// The kind of value.
    pub fn kind(&self) -> ValueKind {
        match self {
            CellValue::Bool(_) => ValueKind::Bool,
            CellValue::Unsigned(_) => ValueKind::Unsigned,
            CellValue::Signed(_) => ValueKind::Signed,
            CellValue::Fx(_) => ValueKind::Fx,
            CellValue::Id(_) => ValueKind::Id,
            CellValue::Series(_) => ValueKind::Series,
        }
    }

    /// Orders two values of comparable kinds (see [`ValueKind::comparable_with`]);
    /// `None` for anything else, a series included. Unsigned and signed
    /// integers compare by their mathematical value.
    pub fn compare(&self, other: &CellValue) -> Option<Ordering> {
        match (self, other) {
            (CellValue::Bool(a), CellValue::Bool(b)) => Some(a.cmp(b)),
            (CellValue::Unsigned(a), CellValue::Unsigned(b)) => Some(a.cmp(b)),
            (CellValue::Signed(a), CellValue::Signed(b)) => Some(a.cmp(b)),
            (CellValue::Unsigned(a), CellValue::Signed(b)) => {
                Some(i128::from(*a).cmp(&i128::from(*b)))
            }
            (CellValue::Signed(a), CellValue::Unsigned(b)) => {
                Some(i128::from(*a).cmp(&i128::from(*b)))
            }
            (CellValue::Fx(a), CellValue::Fx(b)) => Some(a.cmp(b)),
            (CellValue::Id(a), CellValue::Id(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}
