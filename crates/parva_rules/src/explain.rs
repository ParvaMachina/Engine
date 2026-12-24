//! Explanation tree: the value of every sub-expression of an evaluation, and
//! the shared tree type modifier breakdowns render into (ADR-021).
//!
//! Unlike [`Program::eval`], explaining evaluates both sides of `and` / `or`
//! and both branches of `if` so that every sub-expression has a value to show
//! ("why is this false": the left side was true, the right side was false; "why
//! this branch": the branch taken is shown first-class, the other one is marked
//! [`ExplainKind::NotTaken`]). The language is pure, so the root value is
//! identical to what `eval` returns. A sub-tree of literals that the compiler
//! folded shows up as one leaf holding the folded value, and a path such as
//! `province.owner.stability` is one leaf holding the value read.
//!
//! Explanations are never stored: they are recomputed from the state of the
//! tick in question (design decision CL-A), which is exact because evaluation
//! is a pure function of that state. The same tree type carries the
//! explanations of triggers ([`Trigger::explain`](crate::Trigger::explain)),
//! effects ([`EffectProgram::explain`](crate::EffectProgram::explain)), modifier
//! breakdowns and derived attributes.

use crate::eval::{Ctx, Value, apply_arith, apply_math, compare, compare_rows};
use crate::ir::{Node, NodeId, Program};
use crate::modifier::ModifierSource;
use crate::temporal::within_window;

/// Most scanned rows an explanation lists; the rest are summarised in one
/// [`ExplainKind::Fact`] node, so the size of an explanation does not follow the
/// size of a table.
pub const MAX_EXPLAIN_ROWS: usize = 64;

/// The structural nodes of a trigger or effect explanation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    /// `all`: holds when every child holds.
    All,
    /// `any`: holds when some child holds.
    Any,
    /// `not`: holds when its child does not.
    Not,
    /// A scope switch: first child the row expression, last child the body.
    Switch,
    /// A scope scan: one child per visited row.
    Scan,
    /// A scanned row the filter accepted: the filter (if any), then the body.
    Row,
    /// A scanned row the filter rejected: the filter's explanation.
    Rejected,
    /// A list of effects.
    Effects,
    /// One write: its value expression is the child.
    Write,
    /// A conditional effect block: the condition, the branch taken, the other.
    Branch,
}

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
    /// A running value after one stacking stage of a modifier breakdown.
    Stage,
    /// The root of a `Bool` condition inside a trigger.
    Condition,
    /// A structural node of a trigger or effect explanation.
    Block(BlockKind),
    /// The branch of an `if` (or of a conditional effect) that was not taken. It is
    /// shown with its own values so the alternative can be read too.
    NotTaken,
    /// A fact the engine looked up, such as how long ago an event fired.
    Fact,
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
    /// Whether the node is an `and` expression: every child has to hold, so
    /// [`ExplainNode::unmet`] can name the ones that did not.
    pub conjunction: bool,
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

    /// Builds a node (for the explanations of the other modules).
    pub(crate) fn node(
        kind: ExplainKind,
        text: impl Into<String>,
        value: Value,
        children: Vec<ExplainNode>,
    ) -> ExplainNode {
        ExplainNode {
            kind,
            text: text.into(),
            value,
            children,
            conjunction: false,
        }
    }

    /// For a trigger explanation whose root is `false`: the nodes that made it
    /// so, each with its own value. These are the [`ExplainKind::Condition`]
    /// leaves that were false where a false value mattered (every child of an
    /// `any`, the false children of an `all`, the counter-example row of an `all`
    /// scan), a `not` whose child held, a switch to no row, and a scan that found
    /// no deciding row. Nodes below a `not` are not looked into: they held. A
    /// condition written `a and b` gives the operands that were false, not the
    /// whole expression; one written `a or b` is given as it is.
    pub fn unmet(&self) -> Vec<&ExplainNode> {
        let mut out = Vec::new();
        self.collect_unmet(&mut out);
        out
    }

    fn collect_unmet<'a>(&'a self, out: &mut Vec<&'a ExplainNode>) {
        if self.value != Value::Bool(false) {
            return;
        }
        match self.kind {
            ExplainKind::Condition => self.collect_false_operands(out),
            ExplainKind::Block(BlockKind::All | BlockKind::Any) => {
                for child in &self.children {
                    child.collect_unmet(out);
                }
            }
            ExplainKind::Block(BlockKind::Not) => out.push(self),
            ExplainKind::Block(BlockKind::Switch) => {
                let found_row = self
                    .children
                    .first()
                    .is_some_and(|from| from.value.row().is_some());
                match self.children.last() {
                    Some(body) if found_row => body.collect_unmet(out),
                    _ => out.push(self),
                }
            }
            ExplainKind::Block(BlockKind::Scan) => {
                let before = out.len();
                for row in &self.children {
                    row.collect_unmet(out);
                }
                if out.len() == before {
                    out.push(self);
                }
            }
            ExplainKind::Block(BlockKind::Row) => {
                if let Some(body) = self.children.last() {
                    body.collect_unmet(out);
                }
            }
            _ => {}
        }
    }

    /// The false node itself, or for an `and` the false operands of it.
    fn collect_false_operands<'a>(&'a self, out: &mut Vec<&'a ExplainNode>) {
        if !self.conjunction {
            out.push(self);
            return;
        }
        for child in &self.children {
            if child.value == Value::Bool(false) {
                child.collect_false_operands(out);
            }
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
        let conjunction = matches!(node, Node::And(..));
        let (value, children) = match node {
            // Leaves: literals, scopes and whole path reads.
            Node::ConstFx(_)
            | Node::ConstBool(_)
            | Node::Scope(_)
            | Node::ReadFx(..)
            | Node::ReadBool(..)
            | Node::ReadRow(..) => (self.eval_node(id, ctx), Vec::new()),
            // The clock reading is the whole story of `year()` and friends.
            Node::Clock(_) => (self.eval_node(id, ctx), Vec::new()),
            Node::Math(function, inner) => {
                let inner = child(inner);
                (
                    Value::Fx(apply_math(function, inner.value.fx())),
                    vec![inner],
                )
            }
            Node::If(condition, then, otherwise) => {
                let condition = child(condition);
                let (mut then, mut otherwise) = (child(then), child(otherwise));
                let taken = condition.value.bool();
                let value = if taken { then.value } else { otherwise.value };
                if taken {
                    otherwise.kind = ExplainKind::NotTaken;
                } else {
                    then.kind = ExplainKind::NotTaken;
                }
                (value, vec![condition, then, otherwise])
            }
            Node::HadEvent(index, table, days) => {
                let days = child(days);
                let id = self.event_id(index);
                let (hit, fact) = match ctx.scope(0) {
                    None => (
                        false,
                        ExplainNode::node(
                            ExplainKind::Fact,
                            "no row is bound to the primary scope",
                            Value::Bool(false),
                            Vec::new(),
                        ),
                    ),
                    Some(row) => match ctx.source().event_age(id, table, row) {
                        None => (
                            false,
                            ExplainNode::node(
                                ExplainKind::Fact,
                                format!("`{id}` never fired for {table}#{row}"),
                                Value::Bool(false),
                                Vec::new(),
                            ),
                        ),
                        Some(age) => (
                            within_window(age, days.value.fx()),
                            ExplainNode::node(
                                ExplainKind::Fact,
                                format!("days since `{id}` fired for {table}#{row}"),
                                Value::Fx(parva_det::Fx::from_int(
                                    i64::try_from(age).unwrap_or(i64::MAX),
                                )),
                                Vec::new(),
                            ),
                        ),
                    },
                };
                (Value::Bool(hit), vec![days, fact])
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
            conjunction,
        }
    }
}
