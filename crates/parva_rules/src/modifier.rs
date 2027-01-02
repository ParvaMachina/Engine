//! Modifier aggregation with provenance (ADR-021).
//!
//! A modifier is a contribution `(source, target, key, amount, condition)`: some
//! source (a trait, a building, a law) adds an amount to the value of a key on
//! one row. [`ModifierSet`] holds them; [`ModifierSet::breakdown`] computes the
//! value of one key on one row as a [`Breakdown`]: the base value plus the list
//! of contributions, every one naming its source, with the contributions whose
//! condition was false listed as inactive so "why not" can be answered too.
//!
//! Building the explanation costs several times the evaluation, so a caller that
//! only needs the number (a system on the tick's hot path) asks
//! [`ModifierSet::total_in`] instead. It applies the same stacking and returns
//! exactly the total of the breakdown.
//!
//! # Stacking
//!
//! Every contribution sits in one [`Layer`], and the layers apply in a fixed
//! order, whatever order contributions were added in:
//!
//! 1. **Flat** (the default): added to the base.
//! 2. **Increase**: the amounts of all active increases are summed into one
//!    factor, and the running value is multiplied by `1 + sum` once (`+25%` and
//!    `+10%` make `x1.35`, not `x1.375`).
//! 3. **Multiply**: each active multiplier is applied in turn, `x1.1` then `x0.5`.
//! 4. **Caps**: the [`Stacking`] declared for the key clamps the result.
//!
//! So `(base + flats) * (1 + increases) * multipliers`, then the caps. The
//! invariant checked by [`Breakdown::is_consistent`] is that the total equals
//! what [`Breakdown::stages`] recomputes from the base and the items.
//! Contributions that are all flat and a key without caps (the M1 behaviour)
//! reduce to `total == base + sum(applied items)`.
//!
//! What a source put on a row while the simulation ran is not in the set but in
//! the state ([`parva_sim::contribution`]). [`ModifierSet::total_with`] and
//! [`ModifierSet::breakdown_with`] stack those ([`ExtraContribution`]) with the
//! set's own, in one itemisation.
//!
//! Order is deterministic and independent of how contributions were added: items
//! sort by source `(kind, id)`, then by the order they were added for the same
//! source; layers apply in the order above and, inside a layer, in item order
//! (it matters for the rounding of multipliers).

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;
use parva_sim::{ContributionItem, LayerSums};

/// Where a contribution sits in the stacking order (see the module
/// documentation). The same layers as the contributions the state holds
/// ([`parva_sim::contribution`]).
pub use parva_sim::Layer;

use crate::eval::{Ctx, Value};
use crate::explain::{ExplainKind, ExplainNode};
use crate::ir::Program;
use crate::schema::{ColumnRef, Schema, Ty};

/// A content-defined modifier key (a dense index assigned at content load).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModifierKey(pub u32);

/// What a contribution comes from. The engine does not interpret the numbers:
/// `kind` says what sort of thing the source is (a trait, a building, ...) and
/// `id` which one. Content and games map them to names for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModifierSource {
    /// Category of the source.
    pub kind: u32,
    /// Identity of the source inside its category.
    pub id: u32,
}

/// The row a modifier applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModifierTarget {
    /// Table name.
    pub table: &'static str,
    /// Row slot index.
    pub row: u32,
}

/// Why a modifier could not be built or a breakdown could not be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModifierError {
    /// A computed amount must be a number expression.
    #[error("a computed modifier amount must be Fx")]
    AmountNotNumber,
    /// A condition must be a `Bool` expression.
    #[error("a modifier condition must be Bool")]
    ConditionNotBool,
    /// The key is not declared in the schema.
    #[error("modifier key {} is not declared in the schema", .0.0)]
    UnknownKey(ModifierKey),
    /// The key applies to another table than the target row's.
    #[error("modifier key {} applies to a different table than the target", .0.0)]
    WrongTarget(ModifierKey),
}

/// Caps of a modifier key: the final value is clamped into `[min, max]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stacking {
    /// Lowest value the key can reach.
    pub min: Option<Fx>,
    /// Highest value the key can reach.
    pub max: Option<Fx>,
}

impl Stacking {
    /// No caps.
    pub const fn unbounded() -> Stacking {
        Stacking {
            min: None,
            max: None,
        }
    }

    /// Clamped into `[min, max]`.
    pub const fn capped(min: Fx, max: Fx) -> Stacking {
        Stacking {
            min: Some(min),
            max: Some(max),
        }
    }

    /// Never below `min`.
    pub const fn at_least(min: Fx) -> Stacking {
        Stacking {
            min: Some(min),
            max: None,
        }
    }

    /// Never above `max`.
    pub const fn at_most(max: Fx) -> Stacking {
        Stacking {
            min: None,
            max: Some(max),
        }
    }

    /// Whether the lower cap does not exceed the upper cap.
    pub fn is_valid(&self) -> bool {
        match (self.min, self.max) {
            (Some(min), Some(max)) => min <= max,
            _ => true,
        }
    }

    /// Whether there are no caps.
    pub fn is_unbounded(&self) -> bool {
        self.min.is_none() && self.max.is_none()
    }

    /// Clamps `value` into the caps.
    pub fn clamp(&self, value: Fx) -> Fx {
        let value = self.min.map_or(value, |min| value.max(min));
        self.max.map_or(value, |max| value.min(max))
    }
}

/// How much a modifier adds.
#[derive(Clone, Debug)]
pub enum Amount {
    /// A constant.
    Fixed(Fx),
    /// A number expression evaluated when the breakdown is computed.
    Computed(Program),
}

/// One contribution to a key's value.
#[derive(Clone, Debug)]
pub struct Modifier {
    source: ModifierSource,
    amount: Amount,
    condition: Option<Program>,
    layer: Layer,
}

impl Modifier {
    /// An unconditional, constant contribution.
    pub fn fixed(source: ModifierSource, amount: Fx) -> Modifier {
        Modifier {
            source,
            amount: Amount::Fixed(amount),
            condition: None,
            layer: Layer::Flat,
        }
    }

    /// An unconditional increase: `amount` is a fraction, `0.25` meaning +25%.
    pub fn increase(source: ModifierSource, amount: Fx) -> Modifier {
        Modifier::fixed(source, amount).in_layer(Layer::Increase)
    }

    /// An unconditional multiplier: `1.1` multiplies the value by 1.1.
    pub fn multiply(source: ModifierSource, factor: Fx) -> Modifier {
        Modifier::fixed(source, factor).in_layer(Layer::Multiply)
    }

    /// Moves the contribution to `layer`.
    pub fn in_layer(mut self, layer: Layer) -> Modifier {
        self.layer = layer;
        self
    }

    /// The layer of the contribution.
    pub fn layer(&self) -> Layer {
        self.layer
    }

    /// A contribution whose amount is a number expression.
    ///
    /// # Errors
    ///
    /// Fails if the program is not of type `Fx`.
    pub fn computed(source: ModifierSource, amount: Program) -> Result<Modifier, ModifierError> {
        if amount.ty() != Ty::Fx {
            return Err(ModifierError::AmountNotNumber);
        }
        Ok(Modifier {
            source,
            amount: Amount::Computed(amount),
            condition: None,
            layer: Layer::Flat,
        })
    }

    /// Makes the contribution apply only while `condition` is true.
    ///
    /// # Errors
    ///
    /// Fails if the program is not of type `Bool`.
    pub fn when(mut self, condition: Program) -> Result<Modifier, ModifierError> {
        if condition.ty() != Ty::Bool {
            return Err(ModifierError::ConditionNotBool);
        }
        self.condition = Some(condition);
        Ok(self)
    }

    /// The source of the contribution.
    pub fn source(&self) -> ModifierSource {
        self.source
    }

    /// What the contribution adds or multiplies by when its condition holds,
    /// `None` when it does not; nothing is recorded for an explanation.
    fn evaluate(&self, ctx: &Ctx<'_>) -> Option<Fx> {
        let holds = self
            .condition
            .as_ref()
            .is_none_or(|program| program.eval_bool(ctx));
        holds.then(|| match &self.amount {
            Amount::Fixed(amount) => *amount,
            Amount::Computed(program) => program.eval_fx(ctx),
        })
    }
}

/// All modifiers of a simulation, grouped by target row and key.
#[derive(Clone, Debug, Default)]
pub struct ModifierSet {
    entries: BTreeMap<(ModifierTarget, ModifierKey), Vec<Modifier>>,
}

impl ModifierSet {
    /// An empty set.
    pub fn new() -> ModifierSet {
        ModifierSet::default()
    }

    /// Adds a contribution to `key` on `target`.
    pub fn add(&mut self, target: ModifierTarget, key: ModifierKey, modifier: Modifier) {
        let list = self.entries.entry((target, key)).or_default();
        // Keep the list sorted by source; among equal sources, insertion order
        // is preserved by inserting after the last equal one.
        let at = list.partition_point(|existing| existing.source <= modifier.source);
        list.insert(at, modifier);
    }

    /// Removes every contribution of `source` (a trait lost, a building
    /// destroyed); returns how many were removed.
    pub fn remove_source(&mut self, source: ModifierSource) -> usize {
        let mut removed = 0;
        for list in self.entries.values_mut() {
            let before = list.len();
            list.retain(|modifier| modifier.source != source);
            removed += before - list.len();
        }
        self.entries.retain(|_, list| !list.is_empty());
        removed
    }

    /// Number of contributions.
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    /// Whether there are no contributions.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keys that have at least one contribution on `target`, in order.
    pub fn keys_of(&self, target: ModifierTarget) -> Vec<ModifierKey> {
        self.entries
            .keys()
            .filter(|(t, _)| *t == target)
            .map(|(_, key)| *key)
            .collect()
    }

    /// Columns read by any condition or computed amount: the set a reactive
    /// cache has to watch.
    pub fn read_set(&self) -> BTreeSet<ColumnRef> {
        let mut reads = BTreeSet::new();
        for modifier in self.entries.values().flatten() {
            if let Amount::Computed(program) = &modifier.amount {
                reads.extend(program.read_set().iter().copied());
            }
            if let Some(condition) = &modifier.condition {
                reads.extend(condition.read_set().iter().copied());
            }
        }
        reads
    }

    /// Whether any condition or computed amount reads the date or tick
    /// (`year()`, `tick()`, ...). Such a set is not a function of the tables alone.
    pub fn uses_clock(&self) -> bool {
        self.programs().any(Program::uses_clock)
    }

    /// Ids of the events any condition or computed amount asks about with
    /// `had_event`, sorted and without duplicates.
    pub fn event_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.programs().flat_map(Program::event_ids).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn programs(&self) -> impl Iterator<Item = &Program> {
        self.entries.values().flatten().flat_map(|modifier| {
            let amount = match &modifier.amount {
                Amount::Computed(program) => Some(program),
                Amount::Fixed(_) => None,
            };
            amount.into_iter().chain(modifier.condition.as_ref())
        })
    }

    /// Computes the value of `key` on `target` with no caps: `base` plus every
    /// contribution whose condition holds (through the layers of the module
    /// documentation), with provenance for each.
    ///
    /// Conditions and computed amounts are evaluated with `target_scope` (a
    /// [`Schema::scope_index`](crate::Schema::scope_index)) bound to
    /// `target.row`, overriding whatever `ctx` binds there, so the breakdown
    /// always describes the row it is asked about. The scope must belong to the
    /// table of `target`; the other scopes of `ctx` are used as given.
    pub fn breakdown(
        &self,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        target_scope: usize,
        ctx: &Ctx<'_>,
    ) -> Breakdown {
        self.breakdown_stacked(target, key, base, Stacking::unbounded(), target_scope, ctx)
    }

    /// Like [`breakdown`](ModifierSet::breakdown), with the caps of the key.
    pub fn breakdown_stacked(
        &self,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        stacking: Stacking,
        target_scope: usize,
        ctx: &Ctx<'_>,
    ) -> Breakdown {
        let scopes = ctx.bindings_with(target_scope, target.row);
        let ctx = &Ctx::new(ctx.source(), &scopes);
        let list = self
            .entries
            .get(&(target, key))
            .map_or(&[][..], Vec::as_slice);
        let mut items = Vec::with_capacity(list.len());
        for modifier in list {
            let condition = modifier
                .condition
                .as_ref()
                .map(|program| program.explain(ctx));
            let active = condition.as_ref().is_none_or(|tree| tree.value.bool());
            let (amount, amount_explain) = match &modifier.amount {
                Amount::Fixed(amount) => (*amount, None),
                Amount::Computed(program) => {
                    let tree = program.explain(ctx);
                    (tree.value.fx(), Some(tree))
                }
            };
            items.push(Contribution {
                source: modifier.source,
                layer: modifier.layer,
                amount,
                active,
                condition,
                amount_explain,
            });
        }
        let mut breakdown = Breakdown {
            key,
            target,
            base,
            items,
            stacking,
            total: base,
        };
        breakdown.total = breakdown.stages().capped;
        breakdown
    }

    /// Like [`breakdown`](ModifierSet::breakdown), with the caps the schema
    /// declares for `key`.
    ///
    /// # Errors
    ///
    /// Fails when the schema does not declare `key` or declares it for another
    /// table than `target`'s.
    pub fn breakdown_in(
        &self,
        schema: &Schema,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        target_scope: usize,
        ctx: &Ctx<'_>,
    ) -> Result<Breakdown, ModifierError> {
        let stacking = declared_stacking(schema, target, key)?;
        Ok(self.breakdown_stacked(target, key, base, stacking, target_scope, ctx))
    }

    /// The `total` of [`breakdown_stacked`](ModifierSet::breakdown_stacked) with
    /// the same arguments, computed without building any explanation.
    pub fn total_stacked(
        &self,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        stacking: Stacking,
        target_scope: usize,
        ctx: &Ctx<'_>,
    ) -> Fx {
        let Some(list) = self.entries.get(&(target, key)) else {
            return stacking.clamp(base);
        };
        // The scopes are copied only when the target row is not bound already.
        let rebound;
        let scopes = if ctx.scope(target_scope) == Some(target.row) {
            ctx.bindings()
        } else {
            rebound = ctx.bindings_with(target_scope, target.row);
            &rebound
        };
        let ctx = &Ctx::new(ctx.source(), scopes);
        let mut sums = LayerSums::default();
        for modifier in list.iter().filter(|m| m.layer != Layer::Multiply) {
            if let Some(amount) = modifier.evaluate(ctx) {
                sums.add(modifier.layer, amount);
            }
        }
        let multipliers = list
            .iter()
            .filter(|m| m.layer == Layer::Multiply)
            .filter_map(|m| m.evaluate(ctx));
        stack(sums, base, multipliers, stacking).capped
    }

    /// The `total` of [`breakdown_in`](ModifierSet::breakdown_in) with the same
    /// arguments, computed without building any explanation: what a system uses
    /// when it needs the number and not the reasons.
    ///
    /// # Errors
    ///
    /// As [`breakdown_in`](ModifierSet::breakdown_in).
    pub fn total_in(
        &self,
        schema: &Schema,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        target_scope: usize,
        ctx: &Ctx<'_>,
    ) -> Result<Fx, ModifierError> {
        let stacking = declared_stacking(schema, target, key)?;
        Ok(self.total_stacked(target, key, base, stacking, target_scope, ctx))
    }

    /// Like [`breakdown_stacked`](ModifierSet::breakdown_stacked), with the
    /// `extra` contributions in the same itemisation. Items stay sorted by
    /// source; among equal sources the set's come first. The result does not
    /// depend on the order of `extra`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the arguments of breakdown_stacked and the extra items"
    )]
    pub fn breakdown_with(
        &self,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        stacking: Stacking,
        target_scope: usize,
        ctx: &Ctx<'_>,
        extra: &[ExtraContribution],
    ) -> Breakdown {
        let mut breakdown = self.breakdown_stacked(target, key, base, stacking, target_scope, ctx);
        let mut extra = extra.to_vec();
        extra.sort_unstable();
        breakdown
            .items
            .extend(extra.into_iter().map(|item| Contribution {
                source: item.source,
                layer: item.layer,
                amount: item.amount,
                active: true,
                condition: None,
                amount_explain: None,
            }));
        // Stable: the set's items stay before the extra ones of their source.
        breakdown.items.sort_by_key(|item| item.source);
        breakdown.total = breakdown.stages().capped;
        breakdown
    }

    /// The `total` of [`breakdown_with`](ModifierSet::breakdown_with) with the
    /// same arguments, computed without building any explanation.
    #[expect(
        clippy::too_many_arguments,
        reason = "the arguments of total_stacked and the extra items"
    )]
    pub fn total_with(
        &self,
        target: ModifierTarget,
        key: ModifierKey,
        base: Fx,
        stacking: Stacking,
        target_scope: usize,
        ctx: &Ctx<'_>,
        extra: &[ExtraContribution],
    ) -> Fx {
        if extra.is_empty() {
            return self.total_stacked(target, key, base, stacking, target_scope, ctx);
        }
        let scopes = ctx.bindings_with(target_scope, target.row);
        let ctx = &Ctx::new(ctx.source(), &scopes);
        let list = self
            .entries
            .get(&(target, key))
            .map_or(&[][..], Vec::as_slice);
        let mut items: Vec<ExtraContribution> = list
            .iter()
            .filter_map(|modifier| {
                Some(ExtraContribution {
                    source: modifier.source,
                    layer: modifier.layer,
                    amount: modifier.evaluate(ctx)?,
                })
            })
            .collect();
        let own = items.len();
        items.extend_from_slice(extra);
        items[own..].sort_unstable();
        items.sort_by_key(|item| item.source);
        let mut sums = LayerSums::default();
        for item in &items {
            sums.add(item.layer, item.amount);
        }
        let multipliers = items
            .iter()
            .filter(|item| item.layer == Layer::Multiply)
            .map(|item| item.amount);
        stack(sums, base, multipliers, stacking).capped
    }
}

/// The caps the schema declares for `key`, checked against the table of `target`.
fn declared_stacking(
    schema: &Schema,
    target: ModifierTarget,
    key: ModifierKey,
) -> Result<Stacking, ModifierError> {
    let decl = schema
        .modifier_key_decl(key)
        .ok_or(ModifierError::UnknownKey(key))?;
    if decl.target != target.table {
        return Err(ModifierError::WrongTarget(key));
    }
    Ok(decl.stacking)
}

/// The layers of `sums` and the active `multipliers` (in item order) on `base`,
/// then the caps.
fn stack(
    sums: LayerSums,
    base: Fx,
    multipliers: impl Iterator<Item = Fx>,
    stacking: Stacking,
) -> Stages {
    let layered = sums.apply(base, multipliers);
    Stages {
        flat: layered.flat,
        factor: layered.factor,
        increased: layered.increased,
        multiplied: layered.multiplied,
        capped: stacking.clamp(layered.multiplied),
    }
}

/// A contribution from outside a [`ModifierSet`], one the state holds, stacked
/// with the set's own by [`ModifierSet::total_with`] and
/// [`ModifierSet::breakdown_with`]. It is always active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtraContribution {
    /// Where it comes from.
    pub source: ModifierSource,
    /// Which layer of the stacking order it sits in.
    pub layer: Layer,
    /// What it adds or multiplies by.
    pub amount: Fx,
}

impl ExtraContribution {
    /// A row of the `contribution` table as it was at a tick, named as a source
    /// of the game's category `kind` with the row's source tag for an id.
    pub fn from_item(kind: u32, item: &ContributionItem) -> ExtraContribution {
        ExtraContribution {
            source: ModifierSource {
                kind,
                id: item.source,
            },
            layer: item.layer,
            amount: item.amount,
        }
    }
}

/// One line of a [`Breakdown`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contribution {
    /// Where it comes from.
    pub source: ModifierSource,
    /// Which layer of the stacking order it sits in.
    pub layer: Layer,
    /// What it adds (flat), the fraction it adds to the factor (increase) or the
    /// factor it multiplies by (multiplier), when active.
    pub amount: Fx,
    /// Whether its condition held (always true without a condition).
    pub active: bool,
    /// The condition's explanation, if it has one.
    pub condition: Option<ExplainNode>,
    /// The amount's explanation, if it is computed.
    pub amount_explain: Option<ExplainNode>,
}

impl Contribution {
    /// What the contribution amounts to: its amount, or the neutral value of its
    /// layer (zero, or one for a multiplier) when inactive.
    pub fn applied(&self) -> Fx {
        if self.active {
            self.amount
        } else {
            self.layer.neutral()
        }
    }
}

/// The running value after each stacking stage of a [`Breakdown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stages {
    /// Base plus the flat contributions.
    pub flat: Fx,
    /// `1 + sum of the increases`.
    pub factor: Fx,
    /// `flat * factor`.
    pub increased: Fx,
    /// `increased` through every multiplier in turn.
    pub multiplied: Fx,
    /// `multiplied` clamped into the caps: the total.
    pub capped: Fx,
}

/// The value of one key on one row, itemised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakdown {
    /// The key.
    pub key: ModifierKey,
    /// The row.
    pub target: ModifierTarget,
    /// Value before any modifier.
    pub base: Fx,
    /// Every contribution, active or not, in deterministic order.
    pub items: Vec<Contribution>,
    /// The caps the total was clamped into.
    pub stacking: Stacking,
    /// The result of stacking `base` and the active items.
    pub total: Fx,
}

impl Breakdown {
    /// Sum of what the flat items applied, accumulated in item order
    /// (saturating). With flat items only, `total == base + items_sum()` unless
    /// caps cut it.
    pub fn items_sum(&self) -> Fx {
        self.items
            .iter()
            .filter(|item| item.layer == Layer::Flat)
            .fold(Fx::ZERO, |sum, item| sum + item.applied())
    }

    /// The running value after each stacking stage, recomputed from the base,
    /// the items and the caps.
    pub fn stages(&self) -> Stages {
        let active = || self.items.iter().filter(|item| item.active);
        let mut sums = LayerSums::default();
        for item in active() {
            sums.add(item.layer, item.amount);
        }
        let multipliers = active()
            .filter(|item| item.layer == Layer::Multiply)
            .map(|item| item.amount);
        stack(sums, self.base, multipliers, self.stacking)
    }

    /// Whether the itemisation accounts for the total: the total is what
    /// [`stages`](Breakdown::stages) recomputes from the base and the items.
    pub fn is_consistent(&self) -> bool {
        self.total == self.stages().capped
    }

    /// Whether the breakdown is plain: flat items only and no caps. Its explain
    /// tree is then just the base and the items.
    fn is_plain(&self) -> bool {
        self.stacking.is_unbounded() && self.items.iter().all(|item| item.layer == Layer::Flat)
    }

    /// The breakdown as an explain tree: the total, with the base, one child per
    /// contribution (carrying its condition and amount explanations) and, when
    /// layers or caps are involved, one [`ExplainKind::Stage`] child per stacking
    /// stage with the running value.
    pub fn explain(&self) -> ExplainNode {
        let mut children = Vec::with_capacity(self.items.len() + 5);
        children.push(ExplainNode {
            kind: ExplainKind::Base,
            text: "base".to_string(),
            value: Value::Fx(self.base),
            children: Vec::new(),
            conjunction: false,
        });
        for item in &self.items {
            let mut label = format!("source {}:{}", item.source.kind, item.source.id);
            if item.layer != Layer::Flat {
                label.push_str(&format!(" ({})", item.layer.name()));
            }
            let (kind, text) = if item.active {
                (ExplainKind::Contribution(item.source), label)
            } else {
                (
                    ExplainKind::Inactive(item.source),
                    format!("{label} (condition false)"),
                )
            };
            let mut nested = Vec::new();
            nested.extend(item.condition.iter().cloned());
            nested.extend(item.amount_explain.iter().cloned());
            children.push(ExplainNode {
                kind,
                text,
                value: Value::Fx(item.applied()),
                children: nested,
                conjunction: false,
            });
        }
        if !self.is_plain() {
            self.push_stages(&mut children);
        }
        ExplainNode {
            kind: ExplainKind::Total,
            text: format!(
                "key {} on {}#{}",
                self.key.0, self.target.table, self.target.row
            ),
            value: Value::Fx(self.total),
            children,
            conjunction: false,
        }
    }

    fn push_stages(&self, children: &mut Vec<ExplainNode>) {
        let stages = self.stages();
        let stage = |text: String, value: Fx| ExplainNode {
            kind: ExplainKind::Stage,
            text,
            value: Value::Fx(value),
            children: Vec::new(),
            conjunction: false,
        };
        let has = |layer: Layer| {
            self.items
                .iter()
                .any(|item| item.active && item.layer == layer)
        };
        children.push(stage("after flat".to_string(), stages.flat));
        if has(Layer::Increase) {
            children.push(stage(
                format!("after increases (x{})", stages.factor),
                stages.increased,
            ));
        }
        if has(Layer::Multiply) {
            children.push(stage("after multipliers".to_string(), stages.multiplied));
        }
        if !self.stacking.is_unbounded() {
            let bound = |cap: Option<Fx>| cap.map_or_else(|| "-".to_string(), |v| v.to_string());
            children.push(stage(
                format!(
                    "capped to [{}, {}]",
                    bound(self.stacking.min),
                    bound(self.stacking.max)
                ),
                stages.capped,
            ));
        }
    }
}
