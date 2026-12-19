//! Explanation tree: the value of every sub-expression of an evaluation.
//!
//! Unlike [`Program::eval`], explaining evaluates both sides of `and` / `or`
//! so that every sub-expression has a value to show ("why is this false": the
//! left side was true, the right side was false). The language is pure, so the
//! root value is identical to what `eval` returns. A sub-tree of literals that
//! the compiler folded shows up as one leaf holding the folded value.

use parva_det::Fx;

use crate::eval::{Ctx, Value, apply_arith, compare};
use crate::ir::{Node, NodeId, Program};

/// One sub-expression: its source text, its value and its operands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainNode {
    /// Source text of the sub-expression, verbatim (it may contain line
    /// breaks; [`ExplainNode::render`] puts it on one line).
    pub text: String,
    /// Value it evaluated to.
    pub value: Value,
    /// Operands, in source order.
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
            Node::ConstFx(_) | Node::ConstBool(_) | Node::FieldFx(..) | Node::FieldBool(..) => {
                (self.leaf_value(node, ctx), Vec::new())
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
            text,
            value,
            children,
        }
    }

    fn leaf_value(&self, node: Node, ctx: &Ctx<'_>) -> Value {
        match node {
            Node::ConstFx(value) => Value::Fx(value),
            Node::ConstBool(value) => Value::Bool(value),
            Node::FieldFx(scope, slot) => Value::Fx(ctx.record(scope).get(slot)),
            Node::FieldBool(scope, slot) => Value::Bool(ctx.record(scope).get(slot) != Fx::ZERO),
            _ => Value::Bool(false),
        }
    }
}
