//! UI bindings written in the rule language: the application's side of a data-driven UI.
//!
//! A UI definition names bindings (`"visible": "province_is_owned"`); `parva_ui` asks a
//! [`BindingResolver`] what each name reads and what it is worth. This module is that resolver
//! for definitions that come from content. A binding is a `ui_binding` definition holding one
//! expression of the rule language (ADR-016): the content pipeline compiles it, and the
//! **read set comes from the compiler** ([`parva_rules::Program`]), not from anything the
//! author wrote down, so a binding cannot forget a column it reads.
//!
//! The pieces:
//!
//! * [`ColumnMap`] numbers the columns of the rule schema for the UI's change tracking
//!   ([`parva_ui::ColumnKey`]). The application's [`Snapshot`] answers with the same numbers.
//! * [`BindingSet`] holds the compiled expressions of one build, their read sets and the
//!   scopes they use. It is immutable and shared by [`ExprResolver`]s.
//! * [`ExprResolver`] implements [`BindingResolver`] over any snapshot that is a [`UiSnapshot`]
//!   (a snapshot that can also be read as a rule [`DataSource`]).
//! * [`UiState`] is the client state (the selected province, the played country, a flag) as the
//!   `ui` pseudo table the rules can read, and [`WithUi`] overlays it on a data source.
//!
//! # Scopes
//!
//! The scopes of the rule schema (`province`, `country`, ...) are rows. A binding is evaluated
//! with the rows the UI's [`Scope`] holds under the same names, so `province.development`
//! reads the selected province when the UI scope has `province` set. A read that goes straight
//! through a scope (`province.development`) is a row-level read: only the version of that row
//! matters ([`ReadRow::Scope`]). A read that follows a relation (`province.owner.stability`
//! reads `country.stability` of some other row) is a whole-column read, because which row it
//! lands on depends on the data.
//!
//! # The `ui` table and the clock
//!
//! A game that wants client state in expressions declares a table called [`UI_TABLE`] in the
//! rule schema (one row, row `0`) and keeps a [`UiState`]. Every column of that table is
//! numbered by [`ColumnMap`] like any other, and the snapshot reports [`UiState::version`] as
//! the version of each of them ([`ColumnMap::ui_columns`]). An expression that reads the date
//! (`year()`, `had_event(..)`) depends on one more pseudo column, [`ColumnMap::clock`], which
//! the snapshot bumps whenever the day changes.
//!
//! Evaluation is total (ADR-016): a missing row gives the default of the type, never a panic.
//! Nothing here touches the simulation; the data source is read-only.

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_det::Fx;
use parva_rules::{
    ColumnRef as RuleColumn, Ctx, DataSource, Moment, Node, Program, Schema, Ty, Value,
};
use parva_ui::{
    BindingId, BindingResolver, ColumnKey, EventSource, NotificationSource, ReadRow, ReadSpec,
    RowSource, Scope, Snapshot, SourceKind, UiValue,
};

/// The name of the table that holds client state in the rule schema.
pub const UI_TABLE: &str = "ui";

/// A snapshot the UI can bind expressions to: the UI's change tracking ([`Snapshot`]) and the
/// rule engine's view of the same data ([`DataSource`]).
pub trait UiSnapshot: Snapshot {
    /// The cells expressions read. Reads of the [`UI_TABLE`] come from the application's
    /// [`UiState`] (see [`WithUi`]).
    fn data(&self) -> &dyn DataSource;
}

/// Why a binding could not be bound.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    /// The expression reads a column the [`ColumnMap`] has no number for (it was compiled
    /// against another schema than the one the map was made from).
    #[error("binding `{binding}` reads `{column}`, which the column map does not know")]
    UnmappedColumn {
        /// The binding.
        binding: String,
        /// The column, as `table.column`.
        column: String,
    },
    /// Two bindings share a name.
    #[error("binding `{0}` is defined twice")]
    Duplicate(String),
}

/// Numbers the columns of a rule schema for the UI's change tracking.
///
/// Tables in schema order, columns in table order, from `0`; one more number follows for the
/// clock. The application's [`Snapshot`] implementation must answer
/// [`Snapshot::column_version`] for exactly these numbers.
#[derive(Clone, Debug)]
pub struct ColumnMap {
    keys: BTreeMap<RuleColumn, ColumnKey>,
    clock: ColumnKey,
    ui: Vec<ColumnKey>,
}

impl ColumnMap {
    /// Numbers every column of `schema`.
    pub fn from_schema(schema: &Schema) -> ColumnMap {
        let mut keys = BTreeMap::new();
        let mut ui = Vec::new();
        let mut next: u32 = 0;
        for index in 0..schema.table_count() {
            let Some(meta) = u16::try_from(index)
                .ok()
                .and_then(|table| schema.table(table))
            else {
                continue;
            };
            for column in meta.columns {
                let key = ColumnKey(next);
                next = next.saturating_add(1);
                keys.insert(
                    RuleColumn {
                        table: meta.name,
                        column: column.name,
                    },
                    key,
                );
                if meta.name == UI_TABLE {
                    ui.push(key);
                }
            }
        }
        ColumnMap {
            keys,
            clock: ColumnKey(next),
            ui,
        }
    }

    /// The number of `column`.
    pub fn key(&self, column: RuleColumn) -> Option<ColumnKey> {
        self.keys.get(&column).copied()
    }

    /// The number of the pseudo column expressions that read the date or the event history
    /// depend on.
    pub fn clock(&self) -> ColumnKey {
        self.clock
    }

    /// The numbers of the columns of the [`UI_TABLE`]: their version is [`UiState::version`].
    pub fn ui_columns(&self) -> &[ColumnKey] {
        &self.ui
    }

    /// Number of numbered columns (the clock not counted).
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether no column is numbered.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// One compiled binding.
#[derive(Clone, Debug)]
struct Item {
    name: String,
    program: Program,
    reads: Vec<ReadSpec>,
}

/// The compiled bindings of one content build.
///
/// Build it with [`BindingSet::new`] and [`BindingSet::add`] from the programs the content
/// pipeline compiled; wrap it in an [`ExprResolver`] to hand it to the UI.
#[derive(Clone, Debug)]
pub struct BindingSet {
    columns: ColumnMap,
    scope_names: Vec<String>,
    ui_scope: Option<usize>,
    names: BTreeMap<String, BindingId>,
    items: Vec<Item>,
}

impl BindingSet {
    /// An empty set over `schema`, with the column numbers of `columns`.
    pub fn new(schema: &Schema, columns: ColumnMap) -> BindingSet {
        let scope_names: Vec<String> = (0..schema.scope_count())
            .map(|index| schema.scope_name(index).unwrap_or_default().to_owned())
            .collect();
        let ui_scope = scope_names.iter().position(|name| name == UI_TABLE);
        BindingSet {
            columns,
            scope_names,
            ui_scope,
            names: BTreeMap::new(),
            items: Vec::new(),
        }
    }

    /// Adds the binding `name`, compiled to `program`, and works out what it reads.
    ///
    /// # Errors
    ///
    /// Fails on a repeated name or a column the [`ColumnMap`] does not know.
    pub fn add(&mut self, name: &str, program: Program) -> Result<BindingId, BindError> {
        if self.names.contains_key(name) {
            return Err(BindError::Duplicate(name.to_owned()));
        }
        let reads = self.reads_of(name, &program)?;
        let id = BindingId(u32::try_from(self.items.len()).unwrap_or(u32::MAX));
        self.items.push(Item {
            name: name.to_owned(),
            program,
            reads,
        });
        self.names.insert(name.to_owned(), id);
        Ok(id)
    }

    /// The read set of a program, taken from its IR: every column read, whole-column unless
    /// the read goes straight through a scope.
    fn reads_of(&self, binding: &str, program: &Program) -> Result<Vec<ReadSpec>, BindError> {
        let nodes = program.nodes();
        let mut specs: Vec<ReadSpec> = Vec::new();
        for node in nodes {
            let (base, column) = match node {
                Node::ReadFx(base, column)
                | Node::ReadBool(base, column)
                | Node::ReadRow(base, column) => (*base, *column),
                _ => continue,
            };
            let key = self
                .columns
                .key(column)
                .ok_or_else(|| BindError::UnmappedColumn {
                    binding: binding.to_owned(),
                    column: column.to_string(),
                })?;
            let row = match nodes.get(base as usize) {
                Some(Node::Scope(scope)) if Some(*scope) == self.ui_scope => ReadRow::Fixed(0),
                Some(Node::Scope(scope)) => self
                    .scope_names
                    .get(*scope)
                    .map_or(ReadRow::All, |name| ReadRow::Scope(name.clone())),
                _ => ReadRow::All,
            };
            let spec = ReadSpec { column: key, row };
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
        if program.uses_clock() || !program.event_ids().is_empty() {
            let spec = ReadSpec::column(self.columns.clock());
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
        Ok(specs)
    }

    /// The number of the binding called `name`.
    pub fn lookup(&self, name: &str) -> Option<BindingId> {
        self.names.get(name).copied()
    }

    /// What the binding reads, as the compiler found it.
    pub fn reads(&self, id: BindingId) -> &[ReadSpec] {
        self.items
            .get(id.0 as usize)
            .map_or(&[], |item| item.reads.as_slice())
    }

    /// The compiled expression of a binding.
    pub fn program(&self, id: BindingId) -> Option<&Program> {
        self.items.get(id.0 as usize).map(|item| &item.program)
    }

    /// The names of the bindings, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.keys().map(String::as_str)
    }

    /// Number of bindings.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether there are no bindings.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The column numbering the read sets use.
    pub fn columns(&self) -> &ColumnMap {
        &self.columns
    }

    /// The name of the binding with number `id`.
    pub fn name_of(&self, id: BindingId) -> Option<&str> {
        self.items.get(id.0 as usize).map(|item| item.name.as_str())
    }

    /// Evaluates a binding. Total: an unknown binding is `false`, a missing row is the
    /// default of the type.
    pub fn eval(&self, id: BindingId, data: &dyn DataSource, scope: &Scope) -> UiValue {
        let Some(item) = self.items.get(id.0 as usize) else {
            return UiValue::Bool(false);
        };
        let mut rows: Vec<Option<u32>> = self
            .scope_names
            .iter()
            .map(|name| scope.get(name))
            .collect();
        if let Some(ui) = self.ui_scope {
            rows[ui] = Some(0);
        }
        let ctx = Ctx::new(data, &rows);
        let value = item.program.eval(&ctx);
        match item.program.ty() {
            Ty::Fx => UiValue::Fx(value.fx()),
            Ty::Bool => UiValue::Bool(value.bool()),
            // "No row" is false as a condition and a row is true; `UiValue::Row` has no empty.
            Ty::Row(_) => value.row().map_or(UiValue::Bool(false), UiValue::Row),
        }
    }
}

/// Named data sources (row tables, pending events, notifications) a game provides next to the
/// expression bindings: the same four questions a [`BindingResolver`] answers for them.
pub trait SourceProvider<S: ?Sized> {
    /// What kind of source `name` is.
    fn source_kind(&self, name: &str) -> Option<SourceKind>;

    /// The rows of the source `name`.
    fn rows<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        None
    }

    /// The pending events of the source `name`.
    fn events<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        None
    }

    /// The notifications of the source `name`.
    fn notifications<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        None
    }
}

/// The [`BindingResolver`] over a [`BindingSet`]: lookups, read sets and evaluation come from
/// the compiled expressions.
pub struct ExprResolver<S: ?Sized> {
    set: Arc<BindingSet>,
    sources: Option<Arc<dyn SourceProvider<S>>>,
}

impl<S: ?Sized> Clone for ExprResolver<S> {
    fn clone(&self) -> Self {
        Self {
            set: Arc::clone(&self.set),
            sources: self.sources.clone(),
        }
    }
}

impl<S: ?Sized> std::fmt::Debug for ExprResolver<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExprResolver")
            .field("bindings", &self.set.len())
            .field("sources", &self.sources.is_some())
            .finish()
    }
}

impl<S: ?Sized> ExprResolver<S> {
    /// A resolver over `set`, with no data sources.
    pub fn new(set: Arc<BindingSet>) -> Self {
        Self { set, sources: None }
    }

    /// The same resolver with the named data sources of `sources`.
    #[must_use]
    pub fn with_sources(mut self, sources: Arc<dyn SourceProvider<S>>) -> Self {
        self.sources = Some(sources);
        self
    }

    /// The compiled bindings.
    pub fn set(&self) -> &Arc<BindingSet> {
        &self.set
    }
}

impl<S: UiSnapshot + ?Sized> BindingResolver<S> for ExprResolver<S> {
    fn lookup(&self, name: &str) -> Option<BindingId> {
        self.set.lookup(name)
    }

    fn reads(&self, id: BindingId) -> &[ReadSpec] {
        self.set.reads(id)
    }

    fn eval(&self, id: BindingId, snapshot: &S, scope: &Scope) -> UiValue {
        self.set.eval(id, snapshot.data(), scope)
    }

    fn source_kind(&self, name: &str) -> Option<SourceKind> {
        self.sources.as_ref()?.source_kind(name)
    }

    fn rows<'a>(
        &'a self,
        name: &str,
        snapshot: &'a S,
        scope: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        self.sources.as_ref()?.rows(name, snapshot, scope)
    }

    fn events<'a>(
        &'a self,
        name: &str,
        snapshot: &'a S,
        scope: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        self.sources.as_ref()?.events(name, snapshot, scope)
    }

    fn notifications<'a>(
        &'a self,
        name: &str,
        snapshot: &'a S,
        scope: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        self.sources.as_ref()?.notifications(name, snapshot, scope)
    }
}

/// Client state as the cells of the `ui` table (row `0`): what is selected, what is played,
/// which map mode is on. It is the application's, not the simulation's: it is never saved or
/// hashed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    values: BTreeMap<String, Value>,
    version: u64,
}

impl UiState {
    /// An empty state: every cell reads as the default of its type.
    pub fn new() -> UiState {
        UiState::default()
    }

    /// Sets the cell `column`. Returns whether it changed (and [`UiState::version`] moved).
    pub fn set(&mut self, column: &str, value: Value) -> bool {
        if self.values.get(column) == Some(&value) {
            return false;
        }
        self.values.insert(column.to_owned(), value);
        self.version += 1;
        true
    }

    /// Sets a number cell.
    pub fn set_fx(&mut self, column: &str, value: Fx) -> bool {
        self.set(column, Value::Fx(value))
    }

    /// Sets a boolean cell.
    pub fn set_flag(&mut self, column: &str, value: bool) -> bool {
        self.set(column, Value::Bool(value))
    }

    /// Sets a relation cell (`None`: nothing selected).
    pub fn set_row(&mut self, column: &str, row: Option<u32>) -> bool {
        self.set(column, Value::Row(row))
    }

    /// The cell `column`, if it was ever set.
    pub fn get(&self, column: &str) -> Option<Value> {
        self.values.get(column).copied()
    }

    /// Changes whenever a cell changed. The snapshot reports it as the version of every column
    /// of the `ui` table ([`ColumnMap::ui_columns`]).
    pub fn version(&self) -> u64 {
        self.version
    }
}

/// A data source with the `ui` table answered from a [`UiState`] and everything else from the
/// source underneath.
pub struct WithUi<'a> {
    /// The data underneath.
    pub base: &'a dyn DataSource,
    /// The client state.
    pub state: &'a UiState,
}

impl DataSource for WithUi<'_> {
    fn read(&self, column: RuleColumn, row: u32) -> Option<Value> {
        if column.table == UI_TABLE {
            // One row, always there; a cell nobody set is the default of its column's type,
            // which the evaluator supplies when we answer `None` for the cell.
            return if row == 0 {
                self.state.get(column.column)
            } else {
                None
            };
        }
        self.base.read(column, row)
    }

    fn moment(&self) -> Moment {
        self.base.moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.base.event_age(id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        if table == UI_TABLE {
            return if limit == 0 { Vec::new() } else { vec![0] };
        }
        self.base.rows(table, limit)
    }
}
