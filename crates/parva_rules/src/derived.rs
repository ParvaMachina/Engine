//! The attribute system: derived columns computed by rules.
//!
//! A *derived column* (`#[derived]` in the table definition) is not saved and not
//! hashed: it is recomputed from other state. An [`AttributeSpec`] says how: a
//! number expression evaluated for every row of the column's table (the
//! *base*), optionally stacked with the modifiers of a declared modifier key
//! ([`Schema::modifier_key`]). [`compile_attributes`] checks the specs and orders
//! them so that an attribute is computed after every attribute it reads;
//! [`AttributeSystem::compute`] then yields the values for the host to write into
//! the derived columns, and [`AttributeSystem::explain`] explains one value (base
//! expression, modifier breakdown, stacking).
//!
//! Rules of the road, all checked at compile time:
//!
//! - the column exists, is derived and is a number;
//! - the base reads only its own scope (the row it is computed for) and what is
//!   reachable from it through relations, and neither the clock nor event
//!   history: an attribute is a function of the tables;
//! - attributes may read other attributes' columns, but not in a cycle (a
//!   column reading itself, even through another row, is a cycle);
//! - the modifier key is declared for the attribute's table.
//!
//! Modifier conditions and amounts are evaluated with only the attribute's scope
//! bound. When one reads a derived column, it sees this pass's value if that
//! attribute is computed earlier and otherwise the value already in the data
//! source (the previous pass); that includes the attribute's own column, whose new
//! values are published only when all its rows are done, so the result does not
//! depend on row order. A modifier that reads the clock or asks about events
//! (`year()`, `had_event`) makes the attributes stacked on its set, and everything
//! computed from them, bypass the cache.
//!
//! [`AttributeSystem::compute_cached`] computes through a [`RuleCache`]: an
//! attribute value is recomputed only after something it reads was reported
//! changed, directly or through another attribute it depends on.
//!
//! [`Schema::modifier_key`]: crate::Schema::modifier_key

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;

use crate::cache::{CacheDeps, CacheKey, CachedValue, RuleCache};
use crate::eval::{Ctx, DataSource, Value};
use crate::explain::{ExplainKind, ExplainNode};
use crate::ir::Program;
use crate::modifier::{ModifierKey, ModifierSet, ModifierTarget, Stacking};
use crate::schema::{ColumnRef, Schema, Ty};
use crate::temporal::Moment;
use crate::{Error, compile_as};

/// Most attributes in one system.
pub const MAX_ATTRIBUTES: usize = 256;

/// Most rows one attribute is computed for.
pub const MAX_ATTRIBUTE_ROWS: usize = 100_000;

/// Surface form of an attribute definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeSpec {
    /// Table of the derived column.
    pub table: String,
    /// The derived column.
    pub column: String,
    /// Scope the base expression refers to the row by; it must be bound to `table`.
    pub scope: String,
    /// Number expression for the base value.
    pub base: String,
    /// Modifier key whose contributions stack on the base, if any.
    pub modifier_key: Option<String>,
}

impl AttributeSpec {
    /// A spec without modifiers.
    pub fn new(
        table: impl Into<String>,
        column: impl Into<String>,
        scope: impl Into<String>,
        base: impl Into<String>,
    ) -> AttributeSpec {
        AttributeSpec {
            table: table.into(),
            column: column.into(),
            scope: scope.into(),
            base: base.into(),
            modifier_key: None,
        }
    }

    /// Stacks the contributions of modifier key `key` on the base.
    pub fn with_modifier_key(mut self, key: impl Into<String>) -> AttributeSpec {
        self.modifier_key = Some(key.into());
        self
    }
}

/// Why an attribute does not compile.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AttributeErrorKind {
    /// More than [`MAX_ATTRIBUTES`] definitions.
    #[error("a system has at most {MAX_ATTRIBUTES} attributes")]
    TooMany,
    /// The table is not in the schema.
    #[error("no table `{0}` in the schema")]
    UnknownTable(String),
    /// The table has no such column.
    #[error("table `{table}` has no column `{column}`")]
    UnknownColumn {
        /// The table.
        table: String,
        /// The column.
        column: String,
    },
    /// The column is not `#[derived]`.
    #[error("column `{0}` is not derived; only derived columns are computed by attributes")]
    NotDerived(String),
    /// The column is not a number.
    #[error("column `{0}` is not a number column")]
    NotNumber(String),
    /// Two definitions for one column.
    #[error("column `{0}` is defined twice")]
    Duplicate(String),
    /// The scope is not declared.
    #[error("unknown scope `{0}`")]
    UnknownScope(String),
    /// The scope is bound to another table.
    #[error("scope `{scope}` is bound to table `{actual}`, not `{table}`")]
    ScopeTable {
        /// The scope.
        scope: String,
        /// The table it is bound to.
        actual: String,
        /// The table of the attribute.
        table: String,
    },
    /// The base expression does not compile or is not a number.
    #[error("base expression: {0}")]
    Expression(Error),
    /// The base reads a scope other than its own.
    #[error("the base reads scope `{0}`; an attribute may read only its own scope")]
    ForeignScope(String),
    /// The base reads the clock or the event history.
    #[error(
        "the base reads the clock or the event history; an attribute is a function of the tables"
    )]
    Volatile,
    /// The modifier key is not declared.
    #[error("modifier key `{0}` is not declared")]
    UnknownModifierKey(String),
    /// The modifier key applies to another table.
    #[error("modifier key `{key}` applies to table `{actual}`, not `{table}`")]
    ModifierKeyTable {
        /// The key.
        key: String,
        /// The table the key applies to.
        actual: String,
        /// The table of the attribute.
        table: String,
    },
    /// Attributes read each other in a circle.
    #[error("attributes depend on each other in a cycle: {}", .0.join(", "))]
    Cycle(Vec<String>),
}

/// A compile error of an attribute system, with the attribute it is about
/// (`table.column`; empty when the system as a whole is at fault).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{attribute}: {kind}")]
pub struct AttributeError {
    /// The attribute, as `table.column`.
    pub attribute: String,
    /// What is wrong.
    pub kind: AttributeErrorKind,
}

#[derive(Clone, Debug)]
struct Attribute {
    column: ColumnRef,
    scope: usize,
    base: Program,
    key: Option<(ModifierKey, Stacking)>,
}

/// A compiled set of attributes in computation order.
#[derive(Clone, Debug)]
pub struct AttributeSystem {
    attributes: Vec<Attribute>,
}

/// The values of a computation, for the host to write into the derived columns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComputedAttributes {
    values: BTreeMap<(ColumnRef, u32), Fx>,
    truncated: bool,
}

impl ComputedAttributes {
    /// The value computed for `column` of `row`.
    pub fn get(&self, column: ColumnRef, row: u32) -> Option<Fx> {
        self.values.get(&(column, row)).copied()
    }

    /// Every value as `(column, row, value)`, sorted by column and row.
    pub fn iter(&self) -> impl Iterator<Item = (ColumnRef, u32, Fx)> + '_ {
        self.values
            .iter()
            .map(|((column, row), value)| (*column, *row, *value))
    }

    /// Whether some table had more than [`MAX_ATTRIBUTE_ROWS`] rows, so that the rows
    /// beyond the ceiling got no value. Always the same for the same world.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Number of values.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether nothing was computed.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

fn fail(attribute: &str, kind: AttributeErrorKind) -> AttributeError {
    AttributeError {
        attribute: attribute.to_string(),
        kind,
    }
}

fn compile_one(spec: &AttributeSpec, schema: &Schema) -> Result<Attribute, AttributeError> {
    let name = format!("{}.{}", spec.table, spec.column);
    let table = schema
        .table_index(&spec.table)
        .ok_or_else(|| fail(&name, AttributeErrorKind::UnknownTable(spec.table.clone())))?;
    let meta = schema
        .table(table)
        .ok_or_else(|| fail(&name, AttributeErrorKind::UnknownTable(spec.table.clone())))?;
    let (column, ty) = schema.column(table, &spec.column).ok_or_else(|| {
        fail(
            &name,
            AttributeErrorKind::UnknownColumn {
                table: spec.table.clone(),
                column: spec.column.clone(),
            },
        )
    })?;
    if !column.derived {
        return Err(fail(&name, AttributeErrorKind::NotDerived(name.clone())));
    }
    if ty != Some(Ty::Fx) {
        return Err(fail(&name, AttributeErrorKind::NotNumber(name.clone())));
    }
    let scope = schema
        .scope_index(&spec.scope)
        .ok_or_else(|| fail(&name, AttributeErrorKind::UnknownScope(spec.scope.clone())))?;
    let scope_table = schema.scope_table(scope).unwrap_or_default();
    if scope_table != table {
        return Err(fail(
            &name,
            AttributeErrorKind::ScopeTable {
                scope: spec.scope.clone(),
                actual: schema
                    .table(scope_table)
                    .map_or_else(String::new, |meta| meta.name.to_string()),
                table: spec.table.clone(),
            },
        ));
    }
    let base = compile_as(&spec.base, schema, Ty::Fx)
        .map_err(|error| fail(&name, AttributeErrorKind::Expression(error)))?;
    if base.uses_clock() || !base.event_ids().is_empty() {
        return Err(fail(&name, AttributeErrorKind::Volatile));
    }
    if let Some(foreign) = base.scopes_used().into_iter().find(|used| *used != scope) {
        return Err(fail(
            &name,
            AttributeErrorKind::ForeignScope(
                schema.scope_name(foreign).unwrap_or_default().to_string(),
            ),
        ));
    }
    let key = match &spec.modifier_key {
        None => None,
        Some(key_name) => {
            let key = schema.modifier_key_id(key_name).ok_or_else(|| {
                fail(
                    &name,
                    AttributeErrorKind::UnknownModifierKey(key_name.clone()),
                )
            })?;
            let decl = schema.modifier_key_decl(key).ok_or_else(|| {
                fail(
                    &name,
                    AttributeErrorKind::UnknownModifierKey(key_name.clone()),
                )
            })?;
            if decl.target != meta.name {
                return Err(fail(
                    &name,
                    AttributeErrorKind::ModifierKeyTable {
                        key: key_name.clone(),
                        actual: decl.target.to_string(),
                        table: spec.table.clone(),
                    },
                ));
            }
            Some((key, decl.stacking))
        }
    };
    Ok(Attribute {
        column: ColumnRef {
            table: meta.name,
            column: column.name,
        },
        scope,
        base,
        key,
    })
}

/// Compiles attribute definitions against `schema` and orders them for
/// computation.
///
/// # Errors
///
/// Returns the first problem with the attribute it concerns (see
/// [`AttributeErrorKind`]); definitions are checked in the order given, and
/// cycles last.
pub fn compile_attributes(
    specs: &[AttributeSpec],
    schema: &Schema,
) -> Result<AttributeSystem, AttributeError> {
    if specs.len() > MAX_ATTRIBUTES {
        return Err(fail("", AttributeErrorKind::TooMany));
    }
    let mut compiled: Vec<Attribute> = Vec::with_capacity(specs.len());
    for spec in specs {
        let attribute = compile_one(spec, schema)?;
        if compiled
            .iter()
            .any(|known| known.column == attribute.column)
        {
            let name = attribute.column.to_string();
            return Err(fail(&name, AttributeErrorKind::Duplicate(name.clone())));
        }
        compiled.push(attribute);
    }
    // Order: an attribute comes after the attributes whose columns it reads. Ties
    // break by column name, so the order does not depend on the order of `specs`.
    compiled.sort_by_key(|attribute| attribute.column);
    let defined: BTreeSet<ColumnRef> = compiled.iter().map(|a| a.column).collect();
    let mut ordered: Vec<Attribute> = Vec::with_capacity(compiled.len());
    let mut done: BTreeSet<ColumnRef> = BTreeSet::new();
    while !compiled.is_empty() {
        let ready = compiled.iter().position(|attribute| {
            attribute
                .base
                .read_set()
                .iter()
                .filter(|column| defined.contains(column))
                .all(|column| done.contains(column))
        });
        let Some(index) = ready else {
            let names = compiled.iter().map(|a| a.column.to_string()).collect();
            return Err(fail("", AttributeErrorKind::Cycle(names)));
        };
        let attribute = compiled.remove(index);
        done.insert(attribute.column);
        ordered.push(attribute);
    }
    Ok(AttributeSystem {
        attributes: ordered,
    })
}

/// The data source an attribute is computed against: the values computed so far
/// shadow the derived columns of the underlying source.
struct Overlay<'a> {
    base: &'a dyn DataSource,
    computed: &'a BTreeMap<(ColumnRef, u32), Fx>,
}

impl DataSource for Overlay<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        match self.computed.get(&(column, row)) {
            Some(value) => Some(Value::Fx(*value)),
            None => self.base.read(column, row),
        }
    }

    fn moment(&self) -> Moment {
        self.base.moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.base.event_age(id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        self.base.rows(table, limit)
    }
}

impl Attribute {
    /// The value for `row`: the base, stacked with the modifiers of the key.
    fn value(&self, row: u32, source: &dyn DataSource, modifiers: &ModifierSet) -> Fx {
        let scopes = self.scopes(row);
        let ctx = Ctx::new(source, &scopes);
        let base = self.base.eval_fx(&ctx);
        match self.key {
            None => base,
            Some((key, stacking)) => {
                modifiers
                    .breakdown_stacked(self.target(row), key, base, stacking, self.scope, &ctx)
                    .total
            }
        }
    }

    fn scopes(&self, row: u32) -> Vec<Option<u32>> {
        let mut scopes = vec![None; self.scope + 1];
        scopes[self.scope] = Some(row);
        scopes
    }

    fn target(&self, row: u32) -> ModifierTarget {
        ModifierTarget {
            table: self.column.table,
            row,
        }
    }
}

impl AttributeSystem {
    /// Number of attributes.
    pub fn len(&self) -> usize {
        self.attributes.len()
    }

    /// Whether there are no attributes.
    pub fn is_empty(&self) -> bool {
        self.attributes.is_empty()
    }

    /// The derived columns computed, in computation order.
    pub fn columns(&self) -> Vec<ColumnRef> {
        self.attributes.iter().map(|a| a.column).collect()
    }

    /// Every column the base expressions read: what a host watches to know the
    /// attributes may have changed.
    pub fn read_set(&self) -> BTreeSet<ColumnRef> {
        let mut reads = BTreeSet::new();
        for attribute in &self.attributes {
            reads.extend(attribute.base.read_set().iter().copied());
        }
        reads
    }

    /// Computes every attribute for every row of its table.
    pub fn compute(&self, source: &dyn DataSource, modifiers: &ModifierSet) -> ComputedAttributes {
        self.run(source, modifiers, None, self.attributes.len())
    }

    /// Like [`compute`](AttributeSystem::compute), through `cache`: a value is
    /// recomputed only when something it reads was reported changed (see
    /// [`RuleCache`]). Attribute `i` of [`columns`](AttributeSystem::columns) is
    /// cache owner `owner_base + i`. Report changes to the modifier set with
    /// [`invalidate_modifier_key`](AttributeSystem::invalidate_modifier_key).
    pub fn compute_cached(
        &self,
        cache: &mut RuleCache,
        owner_base: u32,
        source: &dyn DataSource,
        modifiers: &ModifierSet,
    ) -> ComputedAttributes {
        self.run(
            source,
            modifiers,
            Some((cache, owner_base)),
            self.attributes.len(),
        )
    }

    /// Drops the cached values of every attribute stacked on `key`; call it when
    /// modifiers of that key were added or removed.
    pub fn invalidate_modifier_key(
        &self,
        cache: &mut RuleCache,
        owner_base: u32,
        key: ModifierKey,
    ) -> usize {
        let mut dropped = 0;
        for (index, attribute) in self.attributes.iter().enumerate() {
            if attribute.key.is_some_and(|(used, _)| used == key) {
                let owner = owner_base.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                dropped += cache.invalidate_owner(owner);
            }
        }
        dropped
    }

    fn run(
        &self,
        source: &dyn DataSource,
        modifiers: &ModifierSet,
        mut cache: Option<(&mut RuleCache, u32)>,
        count: usize,
    ) -> ComputedAttributes {
        let modifier_reads = modifiers.read_set();
        // Modifier conditions and amounts may read the clock or the event history, which
        // the cache cannot watch; so may anything computed from such an attribute.
        let modifiers_volatile = modifiers.uses_clock() || !modifiers.event_ids().is_empty();
        let mut volatile_columns: BTreeSet<ColumnRef> = BTreeSet::new();
        let mut computed = BTreeMap::new();
        let mut truncated = false;
        for (index, attribute) in self.attributes.iter().take(count).enumerate() {
            let mut rows = source.rows(attribute.column.table, MAX_ATTRIBUTE_ROWS + 1);
            if rows.len() > MAX_ATTRIBUTE_ROWS {
                rows.truncate(MAX_ATTRIBUTE_ROWS);
                truncated = true;
            }
            let mut deps = CacheDeps {
                reads: attribute.base.read_set().clone(),
                tables: BTreeSet::new(),
                produces: Some(attribute.column),
                volatile: attribute.key.is_some() && modifiers_volatile,
            };
            if attribute.key.is_some() {
                deps.reads.extend(modifier_reads.iter().copied());
            }
            if deps
                .reads
                .iter()
                .any(|read| volatile_columns.contains(read))
            {
                deps.volatile = true;
            }
            if deps.volatile {
                volatile_columns.insert(attribute.column);
            }
            // The column being computed keeps its previous values for the whole pass (a
            // modifier reading it sees the previous pass, whatever the row order); the new
            // values are published when every row is done.
            let mut fresh = BTreeMap::new();
            for row in rows {
                let value = {
                    let overlay = Overlay {
                        base: source,
                        computed: &computed,
                    };
                    let compute = || attribute.value(row, &overlay, modifiers);
                    match cache.as_mut() {
                        None => compute(),
                        Some((cache, owner_base)) => {
                            let owner =
                                owner_base.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                            let key = CacheKey::new(owner, vec![Some(row)]);
                            match cache.fetch(key, deps.clone(), || {
                                CachedValue::Value(Value::Fx(compute()))
                            }) {
                                CachedValue::Value(value) => value.fx(),
                                CachedValue::Outcome(_) => Fx::ZERO,
                            }
                        }
                    }
                };
                fresh.insert((attribute.column, row), value);
            }
            computed.extend(fresh);
        }
        ComputedAttributes {
            values: computed,
            truncated,
        }
    }

    /// Explains the value of `column` on `row`: the base expression's tree under
    /// the base node and, for a stacked attribute, the modifier breakdown (every
    /// contribution with its source, the stacking stages and the caps). `None`
    /// when `column` is not an attribute of this system.
    ///
    /// The explanation is recomputed from `source` and `modifiers`; nothing is
    /// stored. Its root value equals [`compute`](AttributeSystem::compute)'s.
    pub fn explain(
        &self,
        column: ColumnRef,
        row: u32,
        source: &dyn DataSource,
        modifiers: &ModifierSet,
    ) -> Option<ExplainNode> {
        let index = self.attributes.iter().position(|a| a.column == column)?;
        let attribute = &self.attributes[index];
        // What the attribute saw when it was computed: the attributes before it.
        let earlier = self.run(source, modifiers, None, index);
        let overlay = Overlay {
            base: source,
            computed: &earlier.values,
        };
        let scopes = attribute.scopes(row);
        let ctx = Ctx::new(&overlay, &scopes);
        let base = attribute.base.explain(&ctx);
        let label = format!("{column} of #{row}");
        let mut tree = match attribute.key {
            None => ExplainNode::node(
                ExplainKind::Total,
                label,
                base.value,
                vec![ExplainNode::node(
                    ExplainKind::Base,
                    "base",
                    base.value,
                    vec![base],
                )],
            ),
            Some((key, stacking)) => {
                let base_value = base.value.fx();
                let breakdown = modifiers.breakdown_stacked(
                    attribute.target(row),
                    key,
                    base_value,
                    stacking,
                    attribute.scope,
                    &ctx,
                );
                let mut tree = breakdown.explain();
                tree.text = label;
                if let Some(first) = tree.children.first_mut() {
                    first.children = vec![base];
                }
                tree
            }
        };
        tree.kind = ExplainKind::Total;
        Some(tree)
    }
}
