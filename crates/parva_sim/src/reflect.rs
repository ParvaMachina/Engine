//! Table metadata (reflection).
//!
//! The derive emits one static [`TableMeta`] per table: column names, value
//! types, relation targets and whether a column is part of the canonical state.
//! The rule language scopes, the inspector and the save format read it.

/// How rows of a table come and go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    /// Rows are only ever appended; ids are never recycled.
    Static,
    /// Rows can be removed; slots are recycled (LIFO) with a new generation.
    Dynamic,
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
    /// Columns in declaration order.
    pub columns: &'static [ColumnMeta],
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
