//! Modifier aggregation with provenance (ADR-021).
//!
//! A modifier is a contribution `(source, target, key, amount, condition)`: some
//! source (a trait, a building, a law) adds an amount to the value of a key on
//! one row. [`ModifierSet`] holds them; [`ModifierSet::breakdown`] computes the
//! value of one key on one row as a [`Breakdown`]: the base value plus the list
//! of contributions, every one naming its source, with the contributions whose
//! condition was false listed as inactive so "why not" can be answered too.
//!
//! In M1 contributions are purely additive. Stacking rules (caps, multiplicative
//! layers, exclusive groups) are M2 and extend [`Breakdown`] without changing the
//! invariant checked by [`Breakdown::is_consistent`]: the total is the base plus
//! the sum of the applied items.
//!
//! Order is deterministic and independent of how contributions were added: items
//! sort by source `(kind, id)`, then by the order they were added for the same
//! source.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;

use crate::eval::{Ctx, Value};
use crate::explain::{ExplainKind, ExplainNode};
use crate::ir::Program;
use crate::schema::{ColumnRef, Ty};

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

/// Why a modifier could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModifierError {
    /// A computed amount must be a number expression.
    #[error("a computed modifier amount must be Fx")]
    AmountNotNumber,
    /// A condition must be a `Bool` expression.
    #[error("a modifier condition must be Bool")]
    ConditionNotBool,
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
}

impl Modifier {
    /// An unconditional, constant contribution.
    pub fn fixed(source: ModifierSource, amount: Fx) -> Modifier {
        Modifier {
            source,
            amount: Amount::Fixed(amount),
            condition: None,
        }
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

    /// Computes the value of `key` on `target`: `base` plus every contribution
    /// whose condition holds, with provenance for each.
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
            total: base,
        };
        breakdown.total = base + breakdown.items_sum();
        breakdown
    }
}

/// One line of a [`Breakdown`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contribution {
    /// Where it comes from.
    pub source: ModifierSource,
    /// What it adds when active.
    pub amount: Fx,
    /// Whether its condition held (always true without a condition).
    pub active: bool,
    /// The condition's explanation, if it has one.
    pub condition: Option<ExplainNode>,
    /// The amount's explanation, if it is computed.
    pub amount_explain: Option<ExplainNode>,
}

impl Contribution {
    /// What the contribution actually added: its amount, or zero when inactive.
    pub fn applied(&self) -> Fx {
        if self.active { self.amount } else { Fx::ZERO }
    }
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
    /// `base` plus the sum of the applied items.
    pub total: Fx,
}

impl Breakdown {
    /// Sum of what the items applied, accumulated in item order (saturating).
    pub fn items_sum(&self) -> Fx {
        self.items
            .iter()
            .fold(Fx::ZERO, |sum, item| sum + item.applied())
    }

    /// Whether the itemisation accounts for the total: `total == base + sum(items)`.
    pub fn is_consistent(&self) -> bool {
        self.total == self.base + self.items_sum()
    }

    /// The breakdown as an explain tree: the total, with the base and then one
    /// child per contribution (carrying its condition and amount explanations).
    pub fn explain(&self) -> ExplainNode {
        let mut children = Vec::with_capacity(self.items.len() + 1);
        children.push(ExplainNode {
            kind: ExplainKind::Base,
            text: "base".to_string(),
            value: Value::Fx(self.base),
            children: Vec::new(),
        });
        for item in &self.items {
            let label = format!("source {}:{}", item.source.kind, item.source.id);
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
            });
        }
        ExplainNode {
            kind: ExplainKind::Total,
            text: format!(
                "key {} on {}#{}",
                self.key.0, self.target.table, self.target.row
            ),
            value: Value::Fx(self.total),
            children,
        }
    }
}
