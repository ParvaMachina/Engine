//! Flat arena IR, constant folding and read-set inference.
//!
//! Lowering walks the typed tree once. A sub-tree made only of literals is
//! folded into a single constant (using the same operator functions the
//! evaluator uses, so folding cannot change a result). Nothing that mentions a
//! column is ever dropped, so the inferred read set is exactly the set of
//! columns the source mentions, whichever branch of an `and` / `or` is taken at
//! run time: a conservative, static answer, which is what a scheduler needs.

use std::collections::BTreeSet;

use parva_det::Fx;

use crate::ast::Span;
use crate::eval::{Value, apply_arith, apply_math, compare, compare_rows};
use crate::schema::{ColumnRef, Ty};
use crate::temporal::ClockField;
use crate::typeck::{ArithOp, CmpOp, MathFn, TExpr, TKind};

/// Index of a node in a [`Program`].
pub type NodeId = u32;

/// One IR instruction. Children always have smaller ids than their parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    /// `Fx` constant.
    ConstFx(Fx),
    /// `Bool` constant.
    ConstBool(bool),
    /// The row an evaluation context binds to the scope with this index.
    Scope(usize),
    /// Read of a number column of the row the first operand evaluates to.
    ReadFx(NodeId, ColumnRef),
    /// Read of a boolean column.
    ReadBool(NodeId, ColumnRef),
    /// Read of a relation column (yields a row).
    ReadRow(NodeId, ColumnRef),
    /// Arithmetic negation.
    Neg(NodeId),
    /// Logical negation.
    Not(NodeId),
    /// `Fx` arithmetic.
    Arith(ArithOp, NodeId, NodeId),
    /// Comparison of two `Fx` values.
    CmpFx(CmpOp, NodeId, NodeId),
    /// Comparison of two `Bool` values.
    CmpBool(CmpOp, NodeId, NodeId),
    /// Equality of two rows (`Eq` / `Ne` only).
    CmpRow(CmpOp, NodeId, NodeId),
    /// Short-circuit conjunction.
    And(NodeId, NodeId),
    /// Short-circuit disjunction.
    Or(NodeId, NodeId),
    /// Number function of one operand.
    Math(MathFn, NodeId),
    /// `if(condition, then, otherwise)`: only the chosen branch runs.
    If(NodeId, NodeId, NodeId),
    /// A part of the date and tick the data source reports.
    Clock(ClockField),
    /// `had_event`: event id (an index into [`Program::event_ids`] order of first
    /// use, see [`Program::event_id`]), table of the primary scope, and the
    /// window in days.
    HadEvent(u32, &'static str, NodeId),
}

/// A compiled expression.
#[derive(Clone, Debug)]
pub struct Program {
    pub(crate) source: String,
    pub(crate) nodes: Vec<Node>,
    pub(crate) spans: Vec<Span>,
    pub(crate) root: NodeId,
    pub(crate) ty: Ty,
    pub(crate) reads: BTreeSet<ColumnRef>,
    pub(crate) events: Vec<String>,
    pub(crate) uses_clock: bool,
}

impl Program {
    /// Type of the expression's value.
    pub fn ty(&self) -> Ty {
        self.ty
    }

    /// The text the program was compiled from.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Number of IR nodes after folding.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The IR, children before parents; the last node is the root.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Every column the expression can read, in a stable (sorted) order. Relation
    /// columns followed on the way count: `province.owner.stability` reads both
    /// `province.owner` and `country.stability`.
    pub fn read_set(&self) -> &BTreeSet<ColumnRef> {
        &self.reads
    }

    /// The read set as sorted `table.column` names.
    pub fn read_names(&self) -> Vec<String> {
        self.reads.iter().map(ToString::to_string).collect()
    }

    /// Whether the expression reads the date or tick (`tick()`, `year()`, ...).
    /// A rule that does is not a pure function of the tables.
    pub fn uses_clock(&self) -> bool {
        self.uses_clock
    }

    /// Ids of the events the expression asks about with `had_event`, sorted and
    /// without duplicates. These are references into the event history, which
    /// content loading can resolve.
    pub fn event_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.events.iter().map(String::as_str).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The event id a [`Node::HadEvent`] refers to.
    pub fn event_id(&self, index: u32) -> &str {
        self.events.get(index as usize).map_or("", String::as_str)
    }
}

enum Lowered {
    Const(Value, Span),
    Node(NodeId),
}

#[derive(Default)]
struct Lowerer {
    nodes: Vec<Node>,
    spans: Vec<Span>,
    reads: BTreeSet<ColumnRef>,
    events: Vec<String>,
    uses_clock: bool,
}

impl Lowerer {
    fn emit(&mut self, node: Node, span: Span) -> NodeId {
        self.nodes.push(node);
        self.spans.push(span);
        // Node ids are u32; the source length ceiling keeps trees far below it.
        (self.nodes.len() - 1) as NodeId
    }

    fn materialize(&mut self, lowered: Lowered) -> NodeId {
        match lowered {
            Lowered::Node(id) => id,
            Lowered::Const(Value::Bool(value), span) => self.emit(Node::ConstBool(value), span),
            // Only `Fx` and `Bool` constants exist: rows are never literals.
            Lowered::Const(value, span) => self.emit(Node::ConstFx(value.fx()), span),
        }
    }

    fn unary(
        &mut self,
        operand: Lowered,
        span: Span,
        fold: impl Fn(Value) -> Value,
        build: impl Fn(NodeId) -> Node,
    ) -> Lowered {
        match operand {
            Lowered::Const(value, _) => Lowered::Const(fold(value), span),
            other => {
                let id = self.materialize(other);
                Lowered::Node(self.emit(build(id), span))
            }
        }
    }

    fn binary(
        &mut self,
        lhs: Lowered,
        rhs: Lowered,
        span: Span,
        fold: impl Fn(Value, Value) -> Value,
        build: impl Fn(NodeId, NodeId) -> Node,
    ) -> Lowered {
        if let (Lowered::Const(a, _), Lowered::Const(b, _)) = (&lhs, &rhs) {
            return Lowered::Const(fold(*a, *b), span);
        }
        let l = self.materialize(lhs);
        let r = self.materialize(rhs);
        Lowered::Node(self.emit(build(l, r), span))
    }

    fn lower(&mut self, expr: &TExpr) -> Lowered {
        let span = expr.span;
        match &expr.kind {
            TKind::Num(value) => Lowered::Const(Value::Fx(*value), span),
            TKind::Bool(value) => Lowered::Const(Value::Bool(*value), span),
            TKind::Scope(index) => Lowered::Node(self.emit(Node::Scope(*index), span)),
            TKind::Column { base, column } => {
                let base = self.lower(base);
                let base = self.materialize(base);
                self.reads.insert(*column);
                let node = match expr.ty {
                    Ty::Fx => Node::ReadFx(base, *column),
                    Ty::Bool => Node::ReadBool(base, *column),
                    Ty::Row(_) => Node::ReadRow(base, *column),
                };
                Lowered::Node(self.emit(node, span))
            }
            TKind::Neg(inner) => {
                let inner = self.lower(inner);
                self.unary(inner, span, |v| Value::Fx(-v.fx()), Node::Neg)
            }
            TKind::Not(inner) => {
                let inner = self.lower(inner);
                self.unary(inner, span, |v| Value::Bool(!v.bool()), Node::Not)
            }
            TKind::Arith(op, lhs, rhs) => {
                let (lhs, rhs) = (self.lower(lhs), self.lower(rhs));
                let op = *op;
                self.binary(
                    lhs,
                    rhs,
                    span,
                    move |a, b| Value::Fx(apply_arith(op, a.fx(), b.fx())),
                    move |l, r| Node::Arith(op, l, r),
                )
            }
            TKind::Cmp(op, operand, lhs, rhs) => {
                let (lhs, rhs) = (self.lower(lhs), self.lower(rhs));
                let op = *op;
                match operand {
                    Ty::Fx => self.binary(
                        lhs,
                        rhs,
                        span,
                        move |a, b| Value::Bool(compare(op, a.fx(), b.fx())),
                        move |l, r| Node::CmpFx(op, l, r),
                    ),
                    Ty::Bool => self.binary(
                        lhs,
                        rhs,
                        span,
                        move |a, b| Value::Bool(compare(op, a.bool(), b.bool())),
                        move |l, r| Node::CmpBool(op, l, r),
                    ),
                    // Rows are never constants, so this never folds.
                    Ty::Row(_) => self.binary(
                        lhs,
                        rhs,
                        span,
                        move |a, b| Value::Bool(compare_rows(op, a.row(), b.row())),
                        move |l, r| Node::CmpRow(op, l, r),
                    ),
                }
            }
            TKind::And(lhs, rhs) => {
                let (lhs, rhs) = (self.lower(lhs), self.lower(rhs));
                self.binary(
                    lhs,
                    rhs,
                    span,
                    |a, b| Value::Bool(a.bool() && b.bool()),
                    Node::And,
                )
            }
            TKind::Math(function, inner) => {
                let inner = self.lower(inner);
                let function = *function;
                self.unary(
                    inner,
                    span,
                    move |v| Value::Fx(apply_math(function, v.fx())),
                    move |id| Node::Math(function, id),
                )
            }
            TKind::If(condition, then, otherwise) => {
                let condition = self.lower(condition);
                let then = self.lower(then);
                let otherwise = self.lower(otherwise);
                // Folded only when nothing is left to evaluate; a constant condition over
                // column reads keeps the node, so the root stays the last node of the arena.
                if let (
                    Lowered::Const(condition, _),
                    Lowered::Const(then, _),
                    Lowered::Const(otherwise, _),
                ) = (&condition, &then, &otherwise)
                {
                    let chosen = if condition.bool() { *then } else { *otherwise };
                    return Lowered::Const(chosen, span);
                }
                let condition = self.materialize(condition);
                let then = self.materialize(then);
                let otherwise = self.materialize(otherwise);
                Lowered::Node(self.emit(Node::If(condition, then, otherwise), span))
            }
            TKind::Clock(field) => {
                self.uses_clock = true;
                Lowered::Node(self.emit(Node::Clock(*field), span))
            }
            TKind::HadEvent { id, table, days } => {
                let days = self.lower(days);
                let days = self.materialize(days);
                let index = match self.events.iter().position(|known| known == id) {
                    Some(index) => index,
                    None => {
                        self.events.push(id.clone());
                        self.events.len() - 1
                    }
                };
                // Event ids are bounded by the source length ceiling.
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                Lowered::Node(self.emit(Node::HadEvent(index, table, days), span))
            }
            TKind::Or(lhs, rhs) => {
                let (lhs, rhs) = (self.lower(lhs), self.lower(rhs));
                self.binary(
                    lhs,
                    rhs,
                    span,
                    |a, b| Value::Bool(a.bool() || b.bool()),
                    Node::Or,
                )
            }
        }
    }
}

/// Lowers a type-checked expression into a [`Program`].
pub fn lower(source: &str, expr: &TExpr) -> Program {
    let mut lowerer = Lowerer::default();
    let lowered = lowerer.lower(expr);
    let root = lowerer.materialize(lowered);
    Program {
        source: source.to_string(),
        nodes: lowerer.nodes,
        spans: lowerer.spans,
        root,
        ty: expr.ty,
        reads: lowerer.reads,
        events: lowerer.events,
        uses_clock: lowerer.uses_clock,
    }
}
