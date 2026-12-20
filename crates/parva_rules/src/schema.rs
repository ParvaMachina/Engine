//! The names and types an expression can use, derived from table reflection.
//!
//! A [`Schema`] is built from the [`TableMeta`] of the simulation tables
//! (`#[derive(Table)]`, see [`parva_sim::Reflect`]) plus a list of *scopes*:
//! named entry points that expressions start from (`actor`, `province`, ...),
//! each bound to a table. A path walks relation columns from there.
//!
//! Column value types map as follows. Numeric cells (`u8`, `u16`, `u32`, `u64`,
//! `i32`, `i64`, `Fx`) are all [`Ty::Fx`]; integers convert exactly up to about
//! 9.2 * 10^14 and saturate beyond, which keeps the language to one number type.
//! `bool` is [`Ty::Bool`]. A relation column is [`Ty::Row`] of its target table.
//! Any other cell type is not readable by rules.

use parva_sim::{ColumnMeta, TableMeta};

/// Index of a table inside a [`Schema`].
pub type TableIx = u16;

/// The value types of the language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ty {
    /// Decimal fixed-point number (integer cells included).
    Fx,
    /// Boolean.
    Bool,
    /// A row of the given table (a relation value or a scope).
    Row(TableIx),
}

/// A column of a table, by name. This is the unit of read sets and write sets
/// (it is also the granularity of dirty tracking in the storage layer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColumnRef {
    /// Table name (`#[table(name = ..)]`).
    pub table: &'static str,
    /// Column (field) name.
    pub column: &'static str,
}

impl core::fmt::Display for ColumnRef {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}", self.table, self.column)
    }
}

/// Why a [`Schema`] could not be built.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// Two tables share a name.
    #[error("table `{0}` is declared twice")]
    DuplicateTable(&'static str),
    /// Two scopes share a name.
    #[error("scope `{0}` is declared twice")]
    DuplicateScope(String),
    /// Scope names must be plain identifiers that are not keywords.
    #[error("`{0}` is not a valid scope name")]
    InvalidScopeName(String),
    /// A scope names a table the schema does not contain.
    #[error("no table `{0}` in the schema")]
    UnknownTable(String),
    /// A relation column points at a table the schema does not contain.
    #[error("column `{table}.{column}` points at table `{target}`, which is not in the schema")]
    UnknownRelationTarget {
        /// Table holding the relation column.
        table: &'static str,
        /// The relation column.
        column: &'static str,
        /// The missing target table.
        target: &'static str,
    },
    /// More tables or columns than the index types hold.
    #[error("the schema has too many tables or columns")]
    TooLarge,
}

#[derive(Clone, Debug)]
struct TableInfo {
    meta: &'static TableMeta,
    /// Language type per column, in declaration order; `None` if rules cannot read it.
    types: Vec<Option<Ty>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopeInfo {
    name: String,
    table: TableIx,
}

/// Tables and scopes an expression is checked against.
#[derive(Clone, Debug)]
pub struct Schema {
    tables: Vec<TableInfo>,
    scopes: Vec<ScopeInfo>,
}

const KEYWORDS: [&str; 5] = ["and", "or", "not", "true", "false"];

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn scalar_ty(type_name: &str) -> Option<Ty> {
    match type_name {
        "Fx" | "u8" | "u16" | "u32" | "u64" | "i32" | "i64" => Some(Ty::Fx),
        "bool" => Some(Ty::Bool),
        _ => None,
    }
}

impl Schema {
    /// Builds a schema over `tables`; scopes are added with
    /// [`with_scope`](Schema::with_scope).
    ///
    /// # Errors
    ///
    /// Fails on duplicate table names and on relation columns whose target
    /// table is not part of `tables`.
    pub fn new(tables: &[&'static TableMeta]) -> Result<Schema, SchemaError> {
        if tables.len() > usize::from(TableIx::MAX) {
            return Err(SchemaError::TooLarge);
        }
        for (index, meta) in tables.iter().enumerate() {
            if tables[..index].iter().any(|other| other.name == meta.name) {
                return Err(SchemaError::DuplicateTable(meta.name));
            }
        }
        let table_index = |name: &str| tables.iter().position(|meta| meta.name == name);
        let mut infos = Vec::with_capacity(tables.len());
        for meta in tables {
            let mut types = Vec::with_capacity(meta.columns.len());
            for column in meta.columns {
                types.push(Self::column_ty(meta, column, &table_index)?);
            }
            infos.push(TableInfo { meta, types });
        }
        Ok(Schema {
            tables: infos,
            scopes: Vec::new(),
        })
    }

    fn column_ty(
        meta: &'static TableMeta,
        column: &'static ColumnMeta,
        table_index: &impl Fn(&str) -> Option<usize>,
    ) -> Result<Option<Ty>, SchemaError> {
        let Some(target) = column.relation else {
            return Ok(scalar_ty(column.ty));
        };
        let index = table_index(target).ok_or(SchemaError::UnknownRelationTarget {
            table: meta.name,
            column: column.name,
            target,
        })?;
        // `tables.len()` was checked against the index type in `new`.
        TableIx::try_from(index)
            .map(|ix| Some(Ty::Row(ix)))
            .map_err(|_| SchemaError::TooLarge)
    }

    /// Declares a scope `name` bound to the table called `table`.
    ///
    /// # Errors
    ///
    /// Fails on an invalid or duplicate scope name and on an unknown table.
    pub fn with_scope(mut self, name: &str, table: &str) -> Result<Schema, SchemaError> {
        if !is_identifier(name) || KEYWORDS.contains(&name) {
            return Err(SchemaError::InvalidScopeName(name.to_string()));
        }
        if self.scopes.iter().any(|scope| scope.name == name) {
            return Err(SchemaError::DuplicateScope(name.to_string()));
        }
        let Some(index) = self.table_index(table) else {
            return Err(SchemaError::UnknownTable(table.to_string()));
        };
        self.scopes.push(ScopeInfo {
            name: name.to_string(),
            table: index,
        });
        Ok(self)
    }

    /// Number of declared scopes.
    pub fn scope_count(&self) -> usize {
        self.scopes.len()
    }

    /// Index of the scope called `name`; evaluation contexts bind rows by this index.
    pub fn scope_index(&self, name: &str) -> Option<usize> {
        self.scopes.iter().position(|scope| scope.name == name)
    }

    /// Name of the scope at `index`.
    pub fn scope_name(&self, index: usize) -> Option<&str> {
        self.scopes.get(index).map(|scope| scope.name.as_str())
    }

    /// Table the scope at `index` is bound to.
    pub fn scope_table(&self, index: usize) -> Option<TableIx> {
        self.scopes.get(index).map(|scope| scope.table)
    }

    /// Declared scope names, in declaration order.
    pub fn scope_names(&self) -> impl Iterator<Item = &str> {
        self.scopes.iter().map(|scope| scope.name.as_str())
    }

    /// Index of the table called `name`.
    pub fn table_index(&self, name: &str) -> Option<TableIx> {
        self.tables
            .iter()
            .position(|info| info.meta.name == name)
            .and_then(|index| TableIx::try_from(index).ok())
    }

    /// Metadata of a table.
    pub fn table(&self, index: TableIx) -> Option<&'static TableMeta> {
        self.tables.get(usize::from(index)).map(|info| info.meta)
    }

    /// Reflection metadata and language type of column `name` of a table.
    /// The type is `None` when rules cannot read that cell type.
    pub fn column(&self, table: TableIx, name: &str) -> Option<(&'static ColumnMeta, Option<Ty>)> {
        let info = self.tables.get(usize::from(table))?;
        let position = info.meta.columns.iter().position(|c| c.name == name)?;
        Some((&info.meta.columns[position], info.types[position]))
    }

    /// Names of the columns of a table, for "available: ..." messages.
    pub fn column_names(&self, table: TableIx) -> Vec<&'static str> {
        self.table(table)
            .map(|meta| meta.columns.iter().map(|c| c.name).collect())
            .unwrap_or_default()
    }

    /// Display name of a type: `Fx`, `Bool` or `row of <table>`.
    pub fn ty_name(&self, ty: Ty) -> String {
        match ty {
            Ty::Fx => "Fx".to_string(),
            Ty::Bool => "Bool".to_string(),
            Ty::Row(table) => format!(
                "row of `{}`",
                self.table(table).map_or("?", |meta| meta.name)
            ),
        }
    }
}
