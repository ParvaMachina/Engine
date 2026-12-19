//! Flat arena IR, constant folding and read-set inference.
//!
//! Lowering walks the typed tree once. A sub-tree made only of literals is
//! folded into a single constant (using the same operator functions the
//! evaluator uses, so folding cannot change a result). Nothing that mentions a
//! field is ever dropped, so the inferred read set is exactly the set of
//! fields the source mentions, whichever branch of an `and` / `or` is taken at
//! run time: a conservative, static answer, which is what a scheduler needs.

use std::collections::BTreeSet;

use parva_det::Fx;

use crate::Span;
use crate::eval::{Value, apply_arith, compare};
use crate::typeck::{ArithOp, CmpOp, Schema, Scope, TExpr, TKind, Ty};

/// Index of a node in a [`Program`].
pub type NodeId = u32;

/// One IR instruction. Children always have smaller ids than their parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    /// `Fx` constant.
    ConstFx(Fx),
    /// `Bool` constant.
    ConstBool(bool),
    /// Read of an `Fx` field.
    FieldFx(Scope, u32),
    /// Read of a `Bool` field (stored as 0 / 1).
    FieldBool(Scope, u32),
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
    /// Short-circuit conjunction.
    And(NodeId, NodeId),
    /// Short-circuit disjunction.
    Or(NodeId, NodeId),
}

/// A field an expression reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldRef {
    /// Scope read from.
    pub scope: Scope,
    /// Slot in the scope's record.
    pub slot: u32,
}

/// A compiled expression.
#[derive(Clone, Debug)]
pub struct Program {
    pub(crate) source: String,
    pub(crate) nodes: Vec<Node>,
    pub(crate) spans: Vec<Span>,
    pub(crate) root: NodeId,
    pub(crate) ty: Ty,
    pub(crate) reads: BTreeSet<FieldRef>,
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

    /// Every field the expression can read, in a stable order.
    pub fn read_set(&self) -> &BTreeSet<FieldRef> {
        &self.reads
    }

    /// The read set as sorted `scope.field` names.
    pub fn read_names(&self, schema: &Schema) -> Vec<String> {
        let mut names: Vec<String> = self
            .reads
            .iter()
            .map(|field| {
                let name = schema.field_name(field.scope, field.slot as usize);
                format!("{}.{}", field.scope, name.unwrap_or("?"))
            })
            .collect();
        names.sort();
        names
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
    reads: BTreeSet<FieldRef>,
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
            Lowered::Const(Value::Fx(value), span) => self.emit(Node::ConstFx(value), span),
            Lowered::Const(Value::Bool(value), span) => self.emit(Node::ConstBool(value), span),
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
            TKind::Field { scope, slot } => {
                let slot = *slot as u32;
                self.reads.insert(FieldRef {
                    scope: *scope,
                    slot,
                });
                let node = match expr.ty {
                    Ty::Fx => Node::FieldFx(*scope, slot),
                    Ty::Bool => Node::FieldBool(*scope, slot),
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
    }
}
