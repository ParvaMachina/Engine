//! Explanation tree: the value of every sub-expression of an evaluation, and
//! the shared tree type modifier breakdowns render into (ADR-021).
//!
//! Unlike [`Program::eval`], explaining evaluates both sides of `and` / `or`
//! so that every sub-expression has a value to show ("why is this false": the
//! left side was true, the right side was false). The language is pure, so the
//! root value is identical to what `eval` returns. A sub-tree of literals that
//! the compiler folded shows up as one leaf holding the folded value, and a
//! path such as `province.owner.stability` is one leaf holding the value read.

use crate::eval::{Ctx, Value, apply_arith, compare, compare_rows};
use crate::ir::{Node, NodeId, Program};
use crate::modifier::ModifierSource;

/// What an [`ExplainNode`] stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplainKind {
    /// A sub-expression of a rule.
    Expr,
    /// The total of a modifier breakdown.
    Total,
    /// The base value of a modifier breakdown.
    Base,
    /// A modifier contribution that applied, with its source.
    Contribution(ModifierSource),
    /// A modifier whose condition was false, with its source; it added nothing.
    Inactive(ModifierSource),
}

/// One node of an explanation: what it is, its value and what it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainNode {
    /// What the node stands for.
    pub kind: ExplainKind,
    /// Source text of the sub-expression, verbatim (it may contain line
    /// breaks; [`ExplainNode::render`] puts it on one line), or a label for
    /// modifier nodes.
    pub text: String,
    /// Value it evaluated to.
    pub value: Value,
    /// Operands (or breakdown items), in order.
    pub children: Vec<ExplainNode>,
}

impl ExplainNode {
    /// Indented text rendering, one `text = value` line per node.
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.render_into(&mut out, 0);
        out
    }

    fn render_into(&self, out: &mut String, depth: usize) {
        for _ in 0..depth {
            out.push_str("  ");
        }
        out.push_str(&crate::single_line(&self.text));
        out.push_str(" = ");
        out.push_str(&self.value.to_string());
        out.push('\n');
        for child in &self.children {
            child.render_into(out, depth + 1);
        }
    }

    /// Every modifier source that applied somewhere in the tree, in order.
    pub fn contributing_sources(&self) -> Vec<ModifierSource> {
        let mut sources = Vec::new();
        self.collect_sources(&mut sources);
        sources
    }

    fn collect_sources(&self, sources: &mut Vec<ModifierSource>) {
        if let ExplainKind::Contribution(source) = self.kind {
            sources.push(source);
        }
        for child in &self.children {
            child.collect_sources(sources);
        }
    }
}

impl Program {
    /// Evaluates the program recording every sub-expression's value.
    pub fn explain(&self, ctx: &Ctx<'_>) -> ExplainNode {
        self.explain_node(self.root, ctx)
    }

    fn explain_node(&self, id: NodeId, ctx: &Ctx<'_>) -> ExplainNode {
        let node = self.nodes[id as usize];
        let span = self.spans[id as usize];
        let text = self
            .source
            .get(span.start..span.end)
            .unwrap_or_default()
            .to_string();
        let child = |id: NodeId| self.explain_node(id, ctx);
        let (value, children) = match node {
            // Leaves: literals, scopes and whole path reads.
            Node::ConstFx(_)
            | Node::ConstBool(_)
            | Node::Scope(_)
            | Node::ReadFx(..)
            | Node::ReadBool(..)
            | Node::ReadRow(..) => (self.eval_node(id, ctx), Vec::new()),
            // Calls, `if`, clock and event reads: one leaf holding the value. Showing their
            // operands and the branch not taken is the full explain tree of Phase 08.
            Node::Math(..) | Node::If(..) | Node::Clock(_) | Node::HadEvent(..) => {
                (self.eval_node(id, ctx), Vec::new())
            }
            Node::Neg(inner) => {
                let inner = child(inner);
                (Value::Fx(-inner.value.fx()), vec![inner])
            }
            Node::Not(inner) => {
                let inner = child(inner);
                (Value::Bool(!inner.value.bool()), vec![inner])
            }
            Node::Arith(op, lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                let value = apply_arith(op, lhs.value.fx(), rhs.value.fx());
                (Value::Fx(value), vec![lhs, rhs])
            }
            Node::CmpFx(op, lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                let value = compare(op, lhs.value.fx(), rhs.value.fx());
                (Value::Bool(value), vec![lhs, rhs])
            }
            Node::CmpBool(op, lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                let value = compare(op, lhs.value.bool(), rhs.value.bool());
                (Value::Bool(value), vec![lhs, rhs])
            }
            Node::CmpRow(op, lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                let value = compare_rows(op, lhs.value.row(), rhs.value.row());
                (Value::Bool(value), vec![lhs, rhs])
            }
            Node::And(lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                (
                    Value::Bool(lhs.value.bool() && rhs.value.bool()),
                    vec![lhs, rhs],
                )
            }
            Node::Or(lhs, rhs) => {
                let (lhs, rhs) = (child(lhs), child(rhs));
                (
                    Value::Bool(lhs.value.bool() || rhs.value.bool()),
                    vec![lhs, rhs],
                )
            }
        };
        ExplainNode {
            kind: ExplainKind::Expr,
            text,
            value,
            children,
        }
    }
}
