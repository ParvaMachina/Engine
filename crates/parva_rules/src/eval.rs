//! Evaluator and the runtime data it reads.
//!
//! Evaluation is a recursive walk over the arena IR with `and` / `or`
//! short-circuiting. The language is total: `Fx` arithmetic saturates, division
//! by zero is defined, there are no loops, and a read that cannot be satisfied
//! (unbound scope, `none` relation, row or cell the data source does not have)
//! yields the default of the column type (`0`, `false`, no row). Evaluation
//! therefore terminates and never panics.
//!
//! "No row" never equals anything, not even another "no row": `a == b` on rows
//! is false when either side is none, and `a != b` is its negation. A rule such
//! as `province.owner == actor` therefore cannot pass for an ownerless province
//! or an unbound scope.
//!
//! Data comes through the [`DataSource`] trait so this crate does not depend on
//! how the host stores rows; [`MemorySource`] is the in-memory implementation
//! used by tests and tools.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;
use parva_det::fx::SCALE;

use crate::ir::{Node, NodeId, Program};
use crate::schema::{ColumnRef, Ty};
use crate::temporal::{Moment, within_window};
use crate::typeck::{ArithOp, CmpOp, MathFn};

/// A runtime value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    /// Fixed-point number.
    Fx(Fx),
    /// Boolean.
    Bool(bool),
    /// A row of some table, by slot index; `None` is "no row".
    Row(Option<u32>),
}

impl Value {
    /// The number, or zero for any other kind (unreachable for well-typed programs).
    pub fn fx(self) -> Fx {
        match self {
            Value::Fx(value) => value,
            _ => Fx::ZERO,
        }
    }

    /// The boolean, or `false` for any other kind (unreachable for well-typed programs).
    pub fn bool(self) -> bool {
        match self {
            Value::Bool(value) => value,
            _ => false,
        }
    }

    /// The row slot, or `None` for any other kind (unreachable for well-typed programs).
    pub fn row(self) -> Option<u32> {
        match self {
            Value::Row(row) => row,
            _ => None,
        }
    }

    /// The value a read yields when nothing can be read: `0`, `false`, no row.
    pub fn default_of(ty: Ty) -> Value {
        match ty {
            Ty::Fx => Value::Fx(Fx::ZERO),
            Ty::Bool => Value::Bool(false),
            Ty::Row(_) => Value::Row(None),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Fx(value) => write!(f, "{value}"),
            Value::Bool(value) => write!(f, "{value}"),
            Value::Row(Some(index)) => write!(f, "#{index}"),
            Value::Row(None) => f.write_str("none"),
        }
    }
}

/// Where cell values come from at run time. The host implements it over its
/// tables (and a test over a [`MemorySource`]).
pub trait DataSource {
    /// Value of `column` in the live row with slot index `row`: a [`Value::Fx`]
    /// for number columns (integers converted), [`Value::Bool`] for booleans and
    /// [`Value::Row`] for relation columns, where a dangling id (the target row
    /// was removed) is `Row(None)`. `None` means the row does not exist.
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value>;

    /// The date and tick of the world being read. A source without a clock
    /// reports the all-zero [`Moment`].
    fn moment(&self) -> Moment {
        Moment::default()
    }

    /// Days since the event `id` last fired for `row` of `table` (`0` = today),
    /// or `None` when it never did. Backs `had_event`; a source without an event
    /// history answers `None`.
    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        let _ = (id, table, row);
        None
    }

    /// Up to `limit` live row slots of `table`, in ascending slot order. Backs
    /// scope iteration ([`crate::scope`]); a source that cannot enumerate rows
    /// answers an empty list, so an iteration over it visits nothing.
    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        let _ = (table, limit);
        Vec::new()
    }
}

/// What a program reads while it runs: a data source and the rows bound to the
/// scopes of the schema (by [`Schema::scope_index`](crate::Schema::scope_index)).
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    source: &'a dyn DataSource,
    scopes: &'a [Option<u32>],
}

impl<'a> Ctx<'a> {
    /// Builds a context. `scopes[i]` is the row bound to scope `i`; a scope
    /// beyond the slice or bound to `None` reads as "no row".
    pub fn new(source: &'a dyn DataSource, scopes: &'a [Option<u32>]) -> Ctx<'a> {
        Ctx { source, scopes }
    }

    /// A copy of the scope bindings with scope `index` bound to `row`.
    pub(crate) fn bindings_with(&self, index: usize, row: u32) -> Vec<Option<u32>> {
        let mut scopes = self.scopes.to_vec();
        if scopes.len() <= index {
            scopes.resize(index + 1, None);
        }
        scopes[index] = Some(row);
        scopes
    }

    pub(crate) fn source(&self) -> &'a dyn DataSource {
        self.source
    }

    /// The scope bindings as given.
    pub(crate) fn bindings(&self) -> &'a [Option<u32>] {
        self.scopes
    }

    pub(crate) fn scope(&self, index: usize) -> Option<u32> {
        self.scopes.get(index).copied().flatten()
    }

    pub(crate) fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        self.source.read(column, row)
    }
}

/// In-memory [`DataSource`]: a sparse map of cells.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    cells: BTreeMap<(ColumnRef, u32), Value>,
    rows: BTreeSet<(&'static str, u32)>,
    moment: Moment,
    events: BTreeMap<(String, &'static str, u32), u64>,
}

impl MemorySource {
    /// An empty source.
    pub fn new() -> MemorySource {
        MemorySource::default()
    }

    /// Sets one cell.
    pub fn set(&mut self, table: &'static str, column: &'static str, row: u32, value: Value) {
        self.cells.insert((ColumnRef { table, column }, row), value);
    }

    /// Sets a number cell.
    pub fn set_fx(&mut self, table: &'static str, column: &'static str, row: u32, value: Fx) {
        self.set(table, column, row, Value::Fx(value));
    }

    /// Sets a boolean cell.
    pub fn set_bool(&mut self, table: &'static str, column: &'static str, row: u32, value: bool) {
        self.set(table, column, row, Value::Bool(value));
    }

    /// Sets a relation cell.
    pub fn set_row(
        &mut self,
        table: &'static str,
        column: &'static str,
        row: u32,
        target: Option<u32>,
    ) {
        self.set(table, column, row, Value::Row(target));
    }
}

impl MemorySource {
    /// Declares that `row` of `table` exists even if no cell of it is set; rows
    /// that have a cell exist already. Scope iteration enumerates these rows.
    pub fn add_row(&mut self, table: &'static str, row: u32) {
        self.rows.insert((table, row));
    }

    /// Sets the date and tick the source reports.
    pub fn set_moment(&mut self, moment: Moment) {
        self.moment = moment;
    }

    /// Forgets that event `id` ever fired for `row` of `table`.
    pub fn clear_event(&mut self, id: &str, table: &'static str, row: u32) {
        self.events.remove(&(id.to_string(), table, row));
    }

    /// Records that event `id` last fired `age_days` days ago for `row` of `table`.
    pub fn set_event_age(&mut self, id: &str, table: &'static str, row: u32, age_days: u64) {
        self.events.insert((id.to_string(), table, row), age_days);
    }
}

impl DataSource for MemorySource {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        self.cells.get(&(column, row)).copied()
    }

    fn moment(&self) -> Moment {
        self.moment
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.events.get(&(id.to_string(), table, row)).copied()
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        let mut all: BTreeSet<u32> = self
            .rows
            .iter()
            .filter(|(name, _)| *name == table)
            .map(|(_, row)| *row)
            .collect();
        all.extend(
            self.cells
                .keys()
                .filter(|(column, _)| column.table == table)
                .map(|(_, row)| *row),
        );
        all.into_iter().take(limit).collect()
    }
}

/// `Fx` arithmetic shared by folding, evaluation and explanation.
pub(crate) fn apply_arith(op: ArithOp, a: Fx, b: Fx) -> Fx {
    match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => a / b,
        ArithOp::Min => a.min(b),
        ArithOp::Max => a.max(b),
    }
}

/// One-argument number functions shared by folding, evaluation and explanation.
///
/// All of them are total: `floor`, `ceil` and `round` saturate at the ends of
/// the range, `abs` of the smallest value is the largest, `sqrt` of a negative
/// number is zero.
pub(crate) fn apply_math(function: MathFn, value: Fx) -> Fx {
    let raw = value.raw();
    match function {
        MathFn::Abs => value.saturating_abs(),
        MathFn::Sqrt => value.sqrt(),
        MathFn::Floor => Fx::from_raw(raw.div_euclid(SCALE).saturating_mul(SCALE)),
        MathFn::Ceil => {
            let floor = raw.div_euclid(SCALE).saturating_mul(SCALE);
            if raw.rem_euclid(SCALE) == 0 {
                Fx::from_raw(floor)
            } else {
                Fx::from_raw(floor.saturating_add(SCALE))
            }
        }
        MathFn::Round => {
            let shifted = raw.saturating_add(SCALE / 2);
            Fx::from_raw(shifted.div_euclid(SCALE).saturating_mul(SCALE))
        }
    }
}

/// Comparison shared by folding, evaluation and explanation.
pub(crate) fn compare<T: Ord>(op: CmpOp, a: T, b: T) -> bool {
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
    }
}

/// Row comparison. "No row" is unknown, like SQL `NULL`: it is never equal to
/// anything, itself included, so `province.owner == actor` is false for an
/// ownerless province and for an unbound `actor`. `!=` is the exact negation of
/// `==`. Only `Eq` and `Ne` exist for rows (the type checker rejects the rest).
pub(crate) fn compare_rows(op: CmpOp, a: Option<u32>, b: Option<u32>) -> bool {
    let equal = a.is_some() && a == b;
    match op {
        CmpOp::Ne => !equal,
        _ => equal,
    }
}

/// Remembers node values during one evaluation pass, so that a sub-expression
/// that reads the same rows is computed once (hoisting, see [`crate::cache`]).
/// Only valid while the data does not change.
pub(crate) trait NodeMemo {
    /// Whether the memo remembers anything. `false` lets the compiler drop the
    /// bookkeeping from the plain evaluator.
    const ENABLED: bool;

    /// Tells the memo which program of the structure being evaluated (a trigger)
    /// the following nodes belong to.
    fn enter(&mut self, slot: u32);

    /// The remembered value of `node` under the scope bindings of `ctx`.
    fn get(&mut self, program: &Program, node: NodeId, mask: u64, ctx: &Ctx<'_>) -> Option<Value>;

    /// Remembers the value of `node`.
    fn put(&mut self, program: &Program, node: NodeId, mask: u64, ctx: &Ctx<'_>, value: Value);
}

/// The memo that remembers nothing: plain evaluation.
pub(crate) struct NoMemo;

impl NodeMemo for NoMemo {
    const ENABLED: bool = false;

    fn enter(&mut self, _slot: u32) {}

    fn get(&mut self, _: &Program, _: NodeId, _: u64, _: &Ctx<'_>) -> Option<Value> {
        None
    }

    fn put(&mut self, _: &Program, _: NodeId, _: u64, _: &Ctx<'_>, _: Value) {}
}

impl Program {
    /// Evaluates the program.
    pub fn eval(&self, ctx: &Ctx<'_>) -> Value {
        self.eval_node(self.root, ctx)
    }

    /// Evaluates a `Bool` program; returns `false` for any other type.
    pub fn eval_bool(&self, ctx: &Ctx<'_>) -> bool {
        self.ty == Ty::Bool && self.eval(ctx).bool()
    }

    /// Evaluates a number program; returns zero for any other type.
    pub fn eval_fx(&self, ctx: &Ctx<'_>) -> Fx {
        if self.ty == Ty::Fx {
            self.eval(ctx).fx()
        } else {
            Fx::ZERO
        }
    }

    /// Evaluates a row program; returns `None` for any other type.
    pub fn eval_row(&self, ctx: &Ctx<'_>) -> Option<u32> {
        match self.ty {
            Ty::Row(_) => self.eval(ctx).row(),
            _ => None,
        }
    }

    /// [`eval_bool`](Program::eval_bool) through a memo.
    pub(crate) fn eval_bool_in<M: NodeMemo>(&self, ctx: &Ctx<'_>, memo: &mut M) -> bool {
        self.ty == Ty::Bool && self.eval_node_in(self.root, ctx, memo).bool()
    }

    /// [`eval_row`](Program::eval_row) through a memo.
    pub(crate) fn eval_row_in<M: NodeMemo>(&self, ctx: &Ctx<'_>, memo: &mut M) -> Option<u32> {
        match self.ty {
            Ty::Row(_) => self.eval_node_in(self.root, ctx, memo).row(),
            _ => None,
        }
    }

    /// Value of a cell read through the row `base` evaluates to.
    fn read_cell<M: NodeMemo>(
        &self,
        base: NodeId,
        column: ColumnRef,
        ctx: &Ctx<'_>,
        memo: &mut M,
    ) -> Option<Value> {
        let row = self.operand(base, ctx, memo).row()?;
        ctx.read(column, row)
    }

    /// The value of an operand. A constant and a scope, which most operands are,
    /// are had without going down into them; neither is ever memoised.
    #[inline]
    fn operand<M: NodeMemo>(&self, id: NodeId, ctx: &Ctx<'_>, memo: &mut M) -> Value {
        match self.nodes[id as usize] {
            Node::ConstFx(value) => Value::Fx(value),
            Node::Scope(index) => Value::Row(ctx.scope(index)),
            _ => self.eval_node_in(id, ctx, memo),
        }
    }

    pub(crate) fn eval_node(&self, id: NodeId, ctx: &Ctx<'_>) -> Value {
        self.eval_node_in(id, ctx, &mut NoMemo)
    }

    pub(crate) fn eval_node_in<M: NodeMemo>(
        &self,
        id: NodeId,
        ctx: &Ctx<'_>,
        memo: &mut M,
    ) -> Value {
        if !M::ENABLED {
            return self.compute_node(id, ctx, memo);
        }
        let Some(mask) = self.memo_mask(id) else {
            return self.compute_node(id, ctx, memo);
        };
        if let Some(value) = memo.get(self, id, mask, ctx) {
            return value;
        }
        let value = self.compute_node(id, ctx, memo);
        memo.put(self, id, mask, ctx, value);
        value
    }

    fn compute_node<M: NodeMemo>(&self, id: NodeId, ctx: &Ctx<'_>, memo: &mut M) -> Value {
        match self.nodes[id as usize] {
            Node::ConstFx(value) => Value::Fx(value),
            Node::ConstBool(value) => Value::Bool(value),
            Node::Scope(index) => Value::Row(ctx.scope(index)),
            Node::ReadFx(base, column) => Value::Fx(
                self.read_cell(base, column, ctx, memo)
                    .map_or(Fx::ZERO, Value::fx),
            ),
            Node::ReadBool(base, column) => Value::Bool(
                self.read_cell(base, column, ctx, memo)
                    .is_some_and(Value::bool),
            ),
            Node::ReadRow(base, column) => {
                Value::Row(self.read_cell(base, column, ctx, memo).and_then(Value::row))
            }
            Node::Neg(inner) => Value::Fx(-self.eval_node_in(inner, ctx, memo).fx()),
            Node::Not(inner) => Value::Bool(!self.eval_node_in(inner, ctx, memo).bool()),
            Node::Arith(op, lhs, rhs) => Value::Fx(apply_arith(
                op,
                self.operand(lhs, ctx, memo).fx(),
                self.operand(rhs, ctx, memo).fx(),
            )),
            Node::CmpFx(op, lhs, rhs) => Value::Bool(compare(
                op,
                self.eval_node_in(lhs, ctx, memo).fx(),
                self.eval_node_in(rhs, ctx, memo).fx(),
            )),
            Node::CmpBool(op, lhs, rhs) => Value::Bool(compare(
                op,
                self.eval_node_in(lhs, ctx, memo).bool(),
                self.eval_node_in(rhs, ctx, memo).bool(),
            )),
            Node::CmpRow(op, lhs, rhs) => Value::Bool(compare_rows(
                op,
                self.operand(lhs, ctx, memo).row(),
                self.operand(rhs, ctx, memo).row(),
            )),
            Node::Math(function, inner) => Value::Fx(apply_math(
                function,
                self.eval_node_in(inner, ctx, memo).fx(),
            )),
            Node::If(condition, then, otherwise) => {
                if self.eval_node_in(condition, ctx, memo).bool() {
                    self.eval_node_in(then, ctx, memo)
                } else {
                    self.eval_node_in(otherwise, ctx, memo)
                }
            }
            Node::Clock(field) => Value::Fx(ctx.source().moment().field(field)),
            Node::HadEvent(index, table, days) => {
                let window = self.eval_node_in(days, ctx, memo).fx();
                let hit = ctx.scope(0).is_some_and(|row| {
                    ctx.source()
                        .event_age(self.event_id(index), table, row)
                        .is_some_and(|age| within_window(age, window))
                });
                Value::Bool(hit)
            }
            Node::And(lhs, rhs) => Value::Bool(
                self.eval_node_in(lhs, ctx, memo).bool()
                    && self.eval_node_in(rhs, ctx, memo).bool(),
            ),
            Node::Or(lhs, rhs) => Value::Bool(
                self.eval_node_in(lhs, ctx, memo).bool()
                    || self.eval_node_in(rhs, ctx, memo).bool(),
            ),
        }
    }
}
