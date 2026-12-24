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
//!
//! # Declarations (design D6)
//!
//! What content may write and which modifier keys exist are declared when the
//! schema is set up, typed and checked against the table metadata:
//!
//! ```ignore
//! let schema = Schema::new(&[CountryTable::table_meta()])?
//!     .with_scope("actor", "country")?
//!     .writable::<CountryTable>(&["treasury", "stability"])?
//!     .modifier_key(ModifierKeyDecl {
//!         name: "tax",
//!         target: "country",
//!         stacking: Stacking::unbounded(),
//!     })?;
//! ```
//!
//! A schema that never calls [`Schema::writable`] keeps the permissive M1 rule
//! (any canonical, non-derived column may be written). The first call switches
//! the whole schema to *declared* mode: [`compile_effects`](crate::compile_effects)
//! then accepts only the declared columns and rejects everything else with
//! [`ErrorKind::NotWritable`](crate::ErrorKind::NotWritable).

use std::collections::BTreeSet;

use parva_sim::{ColumnMeta, Reflect, TableMeta};

use crate::modifier::{ModifierKey, Stacking};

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
    /// A declaration names a table the schema does not contain.
    #[error("table `{0}` is not part of the schema")]
    TableNotInSchema(&'static str),
    /// A declared writable column does not exist.
    #[error("table `{table}` has no column `{column}`")]
    UnknownColumn {
        /// The table.
        table: &'static str,
        /// The missing column.
        column: &'static str,
    },
    /// A declared writable column is derived or `#[save(skip)]`, so a write
    /// to it would be recomputed or lost.
    #[error("column `{table}.{column}` is not part of the canonical state and cannot be writable")]
    NotCanonical {
        /// The table.
        table: &'static str,
        /// The column.
        column: &'static str,
    },
    /// A declared writable column has a type rules cannot read or write.
    #[error("column `{table}.{column}` has a type rules cannot use, so it cannot be writable")]
    UnsupportedColumnType {
        /// The table.
        table: &'static str,
        /// The column.
        column: &'static str,
    },
    /// Modifier key names must be plain identifiers.
    #[error("`{0}` is not a valid modifier key name")]
    InvalidModifierKeyName(&'static str),
    /// Two modifier keys share a name.
    #[error("modifier key `{0}` is declared twice")]
    DuplicateModifierKey(&'static str),
    /// A modifier key targets a table the schema does not contain.
    #[error("modifier key `{key}` targets table `{target}`, which is not in the schema")]
    UnknownModifierTarget {
        /// The key.
        key: &'static str,
        /// The missing table.
        target: &'static str,
    },
    /// A stacking rule whose lower cap exceeds its upper cap.
    #[error("modifier key `{0}` has a lower cap above its upper cap")]
    InvalidStacking(&'static str),
}

/// Declaration of a modifier key: its name, the table whose rows it applies to
/// and how contributions to it stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModifierKeyDecl {
    /// Name content refers to the key by.
    pub name: &'static str,
    /// Table the key applies to.
    pub target: &'static str,
    /// How contributions combine (caps).
    pub stacking: Stacking,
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
    writable: BTreeSet<ColumnRef>,
    declared_writes: bool,
    keys: Vec<ModifierKeyDecl>,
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
            writable: BTreeSet::new(),
            declared_writes: false,
            keys: Vec::new(),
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

    /// Declares which columns of table `T` content may write, switching the
    /// schema to *declared* mode (see the module documentation). Several calls
    /// add up; naming a column twice is harmless.
    ///
    /// # Errors
    ///
    /// Fails when `T` is not part of the schema, when a name is not a column of
    /// `T`, when a column is derived or `#[save(skip)]` (not canonical), or when
    /// its type is one rules cannot read.
    pub fn writable<T: Reflect>(self, columns: &[&'static str]) -> Result<Schema, SchemaError> {
        self.writable_in(T::table_meta(), columns)
    }

    fn writable_in(
        mut self,
        meta: &'static TableMeta,
        columns: &[&'static str],
    ) -> Result<Schema, SchemaError> {
        let Some(table) = self.table_index(meta.name) else {
            return Err(SchemaError::TableNotInSchema(meta.name));
        };
        let mut declared = Vec::with_capacity(columns.len());
        for name in columns {
            let Some((column, ty)) = self.column(table, name) else {
                return Err(SchemaError::UnknownColumn {
                    table: meta.name,
                    column: name,
                });
            };
            if !column.canonical || column.derived {
                return Err(SchemaError::NotCanonical {
                    table: meta.name,
                    column: column.name,
                });
            }
            if ty.is_none() {
                return Err(SchemaError::UnsupportedColumnType {
                    table: meta.name,
                    column: column.name,
                });
            }
            declared.push(ColumnRef {
                table: meta.name,
                column: column.name,
            });
        }
        self.declared_writes = true;
        self.writable.extend(declared);
        Ok(self)
    }

    /// Declares a modifier key. Keys get dense [`ModifierKey`] indices in
    /// declaration order.
    ///
    /// # Errors
    ///
    /// Fails on an invalid or duplicate name, on a target table the schema does
    /// not contain and on a stacking rule whose lower cap exceeds its upper cap.
    pub fn modifier_key(mut self, key: ModifierKeyDecl) -> Result<Schema, SchemaError> {
        if !is_identifier(key.name) {
            return Err(SchemaError::InvalidModifierKeyName(key.name));
        }
        if self.keys.iter().any(|known| known.name == key.name) {
            return Err(SchemaError::DuplicateModifierKey(key.name));
        }
        if self.table_index(key.target).is_none() {
            return Err(SchemaError::UnknownModifierTarget {
                key: key.name,
                target: key.target,
            });
        }
        if !key.stacking.is_valid() {
            return Err(SchemaError::InvalidStacking(key.name));
        }
        if self.keys.len() >= u32::MAX as usize {
            return Err(SchemaError::TooLarge);
        }
        self.keys.push(key);
        Ok(self)
    }

    /// Whether the schema is in declared mode (some [`writable`](Schema::writable)
    /// call was made).
    pub fn declares_writes(&self) -> bool {
        self.declared_writes
    }

    /// Whether content may write `column`: in declared mode exactly the declared
    /// columns, otherwise every canonical, non-derived column.
    pub fn is_writable(&self, column: ColumnRef) -> bool {
        if self.declared_writes {
            return self.writable.contains(&column);
        }
        let Some(table) = self.table_index(column.table) else {
            return false;
        };
        self.column(table, column.column)
            .is_some_and(|(meta, ty)| meta.canonical && !meta.derived && ty.is_some())
    }

    /// The columns content may write, sorted: the declared ones, or in the
    /// permissive mode every canonical, non-derived column rules can use.
    pub fn writable_columns(&self) -> Vec<ColumnRef> {
        if self.declared_writes {
            return self.writable.iter().copied().collect();
        }
        let mut columns = BTreeSet::new();
        for info in &self.tables {
            for (column, ty) in info.meta.columns.iter().zip(&info.types) {
                if column.canonical && !column.derived && ty.is_some() {
                    columns.insert(ColumnRef {
                        table: info.meta.name,
                        column: column.name,
                    });
                }
            }
        }
        columns.into_iter().collect()
    }

    /// The declared modifier keys, in declaration order (the position is the
    /// [`ModifierKey`] index).
    pub fn modifier_keys(&self) -> &[ModifierKeyDecl] {
        &self.keys
    }

    /// The key called `name`.
    pub fn modifier_key_id(&self, name: &str) -> Option<ModifierKey> {
        self.keys
            .iter()
            .position(|key| key.name == name)
            .and_then(|index| u32::try_from(index).ok())
            .map(ModifierKey)
    }

    /// The declaration behind `key`.
    pub fn modifier_key_decl(&self, key: ModifierKey) -> Option<&ModifierKeyDecl> {
        self.keys.get(key.0 as usize)
    }

    /// Number of tables.
    pub fn table_count(&self) -> usize {
        self.tables.len()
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
