//! Triggers: structured, pure conditions built from expressions (ADR-016).
//!
//! A trigger answers one yes-or-no question about the world: "may this event
//! fire", "is this option available". Its leaves are `Bool` expressions
//! ([`TriggerSpec::Condition`]); blocks combine them (`all`, `any`, `not`) and
//! change what names refer to ([`scope`](crate::scope) switches and scans). Like
//! the expressions underneath it a trigger is pure and total: it never writes,
//! never fails at run time and always terminates.
//!
//! [`compile_trigger`] checks a [`TriggerSpec`] against a [`Schema`] and yields a
//! [`Trigger`] that knows what it depends on statically: the columns it reads
//! ([`Trigger::read_set`]), the tables whose row set it scans
//! ([`Trigger::scanned_tables`]), whether it reads the clock and which event
//! ids it asks about. [`Trigger::evaluate`] runs it and says whether the answer
//! is exact or was cut short by the scan budget ([`TriggerOutcome`]).
//!
//! Compilation enforces ceilings on a hostile spec: nesting
//! ([`MAX_TRIGGER_NESTING`]), size ([`MAX_TRIGGER_NODES`]) and scope depth
//! ([`MAX_SCOPE_DEPTH`]), all reported as [`ErrorKind::Limit`] (`rules.limit`).

use std::collections::BTreeSet;

use std::cell::RefCell;

use crate::cache::HoistMemo;
use crate::eval::{Ctx, NoMemo, NodeMemo, Value};
use crate::explain::{BlockKind, ExplainKind, ExplainNode, MAX_EXPLAIN_ROWS};
use crate::ir::{Program, scope_bit};
use crate::limits::{MAX_SCOPE_DEPTH, MAX_TRIGGER_NESTING, MAX_TRIGGER_NODES};
use crate::schema::{ColumnRef, Schema};
use crate::scope::{
    Budget, Quantifier, ScanField, ScopeScan, ScopeScanSpec, ScopeSwitch, ScopeSwitchSpec,
    SwitchField,
};
use crate::{Error, ErrorKind, LocatedError, Span, compile_condition};

/// Surface form of a trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerSpec {
    /// A `Bool` expression.
    Condition(String),
    /// Every nested trigger holds; an empty list holds.
    All(Vec<TriggerSpec>),
    /// At least one nested trigger holds; an empty list does not.
    Any(Vec<TriggerSpec>),
    /// The nested trigger does not hold.
    Not(Box<TriggerSpec>),
    /// Rebinds a scope, then evaluates the nested trigger there.
    Switch {
        /// Which scope to rebind and to which row.
        switch: ScopeSwitchSpec,
        /// Evaluated with the scope rebound.
        then: Box<TriggerSpec>,
    },
    /// Rebinds a scope to each row of its table in turn and asks a quantifier.
    Scan {
        /// Which scope to scan, with its row filter and quantifier.
        scan: ScopeScanSpec,
        /// Evaluated once per accepted row.
        then: Box<TriggerSpec>,
    },
}

impl TriggerSpec {
    /// Shorthand for a leaf condition.
    pub fn condition(source: impl Into<String>) -> TriggerSpec {
        TriggerSpec::Condition(source.into())
    }
}

/// A node of the compiled tree. Every expression has a *slot*, its position in
/// compile order, which names it to the evaluation memo.
#[derive(Clone, Debug)]
enum TriggerNode {
    Condition(Program, u32),
    All(Vec<TriggerNode>),
    Any(Vec<TriggerNode>),
    Not(Box<TriggerNode>),
    Switch(ScopeSwitch, u32, Box<TriggerNode>),
    Scan(ScopeScan, u32, Box<TriggerNode>),
}

/// A compiled trigger with its static dependencies.
#[derive(Clone, Debug)]
pub struct Trigger {
    root: TriggerNode,
    reads: BTreeSet<ColumnRef>,
    scans: BTreeSet<&'static str>,
    events: BTreeSet<String>,
    uses_clock: bool,
    nodes: usize,
    scopes: u64,
}

/// The result of evaluating a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerOutcome {
    /// Whether the trigger holds.
    pub holds: bool,
    /// Whether a scan was cut short by a row ceiling, so that `holds` was
    /// computed from a prefix of the rows. Always the same for the same world.
    pub truncated: bool,
}

struct Compiler<'a> {
    schema: &'a Schema,
    reads: BTreeSet<ColumnRef>,
    scans: BTreeSet<&'static str>,
    events: BTreeSet<String>,
    uses_clock: bool,
    nodes: usize,
    slots: u32,
    scopes: u64,
}

fn limit_error(message: String) -> Error {
    Error::new(ErrorKind::Limit, message, Span { start: 0, end: 0 })
}

fn at(location: &str, field: &str) -> String {
    if location.is_empty() {
        field.to_string()
    } else {
        format!("{location}.{field}")
    }
}

impl Compiler<'_> {
    fn slot(&mut self) -> u32 {
        self.slots += 1;
        self.slots - 1
    }

    fn expression(&mut self, program: &Program) {
        self.scopes |= program.root_scope_mask();
        self.reads.extend(program.read_set().iter().copied());
        self.events
            .extend(program.event_ids().into_iter().map(str::to_string));
        self.uses_clock |= program.uses_clock();
    }

    fn node(
        &mut self,
        spec: &TriggerSpec,
        location: &str,
        depth: usize,
        scope_depth: usize,
    ) -> Result<TriggerNode, LocatedError> {
        let fail = |location: &str, error: Error| LocatedError {
            location: location.to_string(),
            error,
        };
        if depth > MAX_TRIGGER_NESTING {
            return Err(fail(
                location,
                limit_error(format!(
                    "triggers are nested deeper than {MAX_TRIGGER_NESTING} levels"
                )),
            ));
        }
        self.nodes += 1;
        if self.nodes > MAX_TRIGGER_NODES {
            return Err(fail(
                location,
                limit_error(format!(
                    "a trigger has more than {MAX_TRIGGER_NODES} conditions and blocks"
                )),
            ));
        }
        match spec {
            TriggerSpec::Condition(source) => {
                let location = at(location, "condition");
                let program = compile_condition(source, self.schema)
                    .map_err(|error| fail(&location, error))?;
                self.expression(&program);
                let slot = self.slot();
                Ok(TriggerNode::Condition(program, slot))
            }
            TriggerSpec::All(list) | TriggerSpec::Any(list) => {
                let name = if matches!(spec, TriggerSpec::All(_)) {
                    "all"
                } else {
                    "any"
                };
                let mut nodes = Vec::with_capacity(list.len().min(MAX_TRIGGER_NODES));
                for (index, item) in list.iter().enumerate() {
                    let child = format!("{}[{index}]", at(location, name));
                    nodes.push(self.node(item, &child, depth + 1, scope_depth)?);
                }
                Ok(if name == "all" {
                    TriggerNode::All(nodes)
                } else {
                    TriggerNode::Any(nodes)
                })
            }
            TriggerSpec::Not(inner) => {
                let child = at(location, "not");
                Ok(TriggerNode::Not(Box::new(self.node(
                    inner,
                    &child,
                    depth + 1,
                    scope_depth,
                )?)))
            }
            TriggerSpec::Switch { switch, then } => {
                let here = at(location, "switch");
                self.enter_scope(&here, scope_depth)?;
                let compiled =
                    ScopeSwitch::compile(switch, self.schema).map_err(|(field, error)| {
                        let field = match field {
                            SwitchField::Scope => "scope",
                            SwitchField::From => "from",
                        };
                        fail(&at(&here, field), error)
                    })?;
                self.expression(compiled.from());
                self.scopes |= scope_bit(compiled.scope());
                let slot = self.slot();
                let body = self.node(then, &at(&here, "then"), depth + 1, scope_depth + 1)?;
                Ok(TriggerNode::Switch(compiled, slot, Box::new(body)))
            }
            TriggerSpec::Scan { scan, then } => {
                let here = at(location, "scan");
                self.enter_scope(&here, scope_depth)?;
                let compiled =
                    ScopeScan::compile(scan, self.schema).map_err(|(field, error)| {
                        let field = match field {
                            ScanField::Scope => "scope",
                            ScanField::Filter => "filter",
                        };
                        fail(&at(&here, field), error)
                    })?;
                if let Some(filter) = compiled.filter() {
                    self.expression(filter);
                }
                self.scans.insert(compiled.table());
                self.scopes |= scope_bit(compiled.scope());
                let slot = self.slot();
                let body = self.node(then, &at(&here, "then"), depth + 1, scope_depth + 1)?;
                Ok(TriggerNode::Scan(compiled, slot, Box::new(body)))
            }
        }
    }

    fn enter_scope(&self, location: &str, scope_depth: usize) -> Result<(), LocatedError> {
        if scope_depth >= MAX_SCOPE_DEPTH {
            return Err(LocatedError {
                location: location.to_string(),
                error: limit_error(format!(
                    "scope switches and scans are nested deeper than {MAX_SCOPE_DEPTH} levels"
                )),
            });
        }
        Ok(())
    }
}

/// Type-checks `spec` against `schema` and compiles it.
///
/// # Errors
///
/// Returns the first error with the path of the offending part of the spec
/// (e.g. `all[1].scan.filter`); the error's span refers to the text of that
/// part. Exceeding a ceiling of [`limits`](crate::limits) is
/// [`ErrorKind::Limit`].
pub fn compile_trigger(spec: &TriggerSpec, schema: &Schema) -> Result<Trigger, LocatedError> {
    let mut compiler = Compiler {
        schema,
        reads: BTreeSet::new(),
        scans: BTreeSet::new(),
        events: BTreeSet::new(),
        uses_clock: false,
        nodes: 0,
        slots: 0,
        scopes: 0,
    };
    let root = compiler.node(spec, "", 1, 0)?;
    Ok(Trigger {
        root,
        reads: compiler.reads,
        scans: compiler.scans,
        events: compiler.events,
        uses_clock: compiler.uses_clock,
        nodes: compiler.nodes,
        scopes: compiler.scopes,
    })
}

fn run<M: NodeMemo>(node: &TriggerNode, ctx: &Ctx<'_>, budget: &mut Budget, memo: &mut M) -> bool {
    match node {
        TriggerNode::Condition(program, slot) => {
            memo.enter(*slot);
            program.eval_bool_in(ctx, memo)
        }
        TriggerNode::All(list) => list.iter().all(|item| run(item, ctx, budget, memo)),
        TriggerNode::Any(list) => list.iter().any(|item| run(item, ctx, budget, memo)),
        TriggerNode::Not(inner) => !run(inner, ctx, budget, memo),
        TriggerNode::Switch(switch, slot, body) => {
            switch.enter_in(ctx, memo, *slot, |inner, memo| {
                run(body, inner, budget, memo)
            })
        }
        TriggerNode::Scan(scan, slot, body) => scan.run_in(
            ctx,
            budget,
            memo,
            *slot,
            |inner, budget, memo| run(body, inner, budget, memo),
            |_, _| {},
        ),
    }
}

fn quantifier_name(quantifier: Quantifier) -> String {
    match quantifier {
        Quantifier::Any => "any".to_string(),
        Quantifier::All => "all".to_string(),
        Quantifier::AtLeast(wanted) => format!("at least {wanted}"),
    }
}

fn block(
    kind: BlockKind,
    text: impl Into<String>,
    holds: bool,
    children: Vec<ExplainNode>,
) -> ExplainNode {
    ExplainNode::node(ExplainKind::Block(kind), text, Value::Bool(holds), children)
}

/// Explains the children of an `all` / `any` in order, stopping the *decisive*
/// part where evaluation stops; the rest is shown as not taken, explained with a
/// copy of the budget so it cannot change the answer.
fn explain_list(
    list: &[TriggerNode],
    decisive: bool,
    ctx: &Ctx<'_>,
    budget: &mut Budget,
) -> (bool, Vec<ExplainNode>) {
    let mut children = Vec::with_capacity(list.len());
    let mut decided = false;
    for item in list {
        if decided {
            let mut spare = *budget;
            let mut node = explain_in(item, ctx, &mut spare);
            node.kind = ExplainKind::NotTaken;
            children.push(node);
            continue;
        }
        let node = explain_in(item, ctx, budget);
        decided = node.value.bool() == decisive;
        children.push(node);
    }
    (decided, children)
}

fn explain_in(node: &TriggerNode, ctx: &Ctx<'_>, budget: &mut Budget) -> ExplainNode {
    match node {
        TriggerNode::Condition(program, _) => {
            let mut tree = program.explain(ctx);
            tree.kind = ExplainKind::Condition;
            tree
        }
        TriggerNode::All(list) => {
            // `all` stops at the first child that does not hold.
            let (stopped, children) = explain_list(list, false, ctx, budget);
            block(BlockKind::All, "all", !stopped, children)
        }
        TriggerNode::Any(list) => {
            // `any` stops at the first child that holds.
            let (stopped, children) = explain_list(list, true, ctx, budget);
            block(BlockKind::Any, "any", stopped, children)
        }
        TriggerNode::Not(inner) => {
            let inner = explain_in(inner, ctx, budget);
            block(BlockKind::Not, "not", !inner.value.bool(), vec![inner])
        }
        TriggerNode::Switch(switch, _, body) => {
            let text = format!(
                "switch {} := {}",
                switch.scope_name(),
                crate::single_line(switch.from().source())
            );
            let from = switch.from().explain(ctx);
            let Some(row) = from.value.row() else {
                return block(BlockKind::Switch, text, false, vec![from]);
            };
            let scopes = ctx.bindings_with(switch.scope(), row);
            let inner = Ctx::new(ctx.source(), &scopes);
            let body = explain_in(body, &inner, budget);
            block(BlockKind::Switch, text, body.value.bool(), vec![from, body])
        }
        TriggerNode::Scan(scan, slot, body) => {
            let text = format!(
                "scan {} ({})",
                scan.scope_name(),
                quantifier_name(scan.quantifier())
            );
            let rows = RefCell::new(Vec::new());
            let skipped = RefCell::new(0usize);
            let push = |node: ExplainNode| {
                let mut rows = rows.borrow_mut();
                if rows.len() < MAX_EXPLAIN_ROWS {
                    rows.push(node);
                } else {
                    *skipped.borrow_mut() += 1;
                }
            };
            let label = |inner: &Ctx<'_>| match inner.scope(scan.scope()) {
                Some(row) => format!("{} #{row}", scan.scope_name()),
                None => scan.scope_name().to_string(),
            };
            let was_truncated = budget.truncated();
            let holds = scan.run_in(
                ctx,
                budget,
                &mut NoMemo,
                *slot,
                |inner, budget, _| {
                    let mut children = Vec::new();
                    if let Some(filter) = scan.filter() {
                        let mut tree = filter.explain(inner);
                        tree.kind = ExplainKind::Condition;
                        children.push(tree);
                    }
                    let body = explain_in(body, inner, budget);
                    let holds = body.value.bool();
                    children.push(body);
                    push(block(BlockKind::Row, label(inner), holds, children));
                    holds
                },
                |_, inner| {
                    let Some(filter) = scan.filter() else {
                        return;
                    };
                    let mut tree = filter.explain(inner);
                    tree.kind = ExplainKind::Condition;
                    push(block(BlockKind::Rejected, label(inner), false, vec![tree]));
                },
            );
            let mut children = rows.into_inner();
            let skipped = skipped.into_inner();
            if skipped > 0 {
                children.push(ExplainNode::node(
                    ExplainKind::Fact,
                    format!("{skipped} more rows not shown"),
                    Value::Fx(parva_det::Fx::from_int(
                        i64::try_from(skipped).unwrap_or(i64::MAX),
                    )),
                    Vec::new(),
                ));
            }
            if budget.truncated() && !was_truncated {
                children.push(ExplainNode::node(
                    ExplainKind::Fact,
                    "scan cut short: the answer comes from a prefix of the rows",
                    Value::Bool(true),
                    Vec::new(),
                ));
            }
            block(BlockKind::Scan, text, holds, children)
        }
    }
}

impl Trigger {
    /// Evaluates the trigger.
    pub fn evaluate(&self, ctx: &Ctx<'_>) -> TriggerOutcome {
        let mut budget = Budget::new();
        let holds = run(&self.root, ctx, &mut budget, &mut NoMemo);
        TriggerOutcome {
            holds,
            truncated: budget.truncated(),
        }
    }

    /// Evaluates the trigger remembering the value of every sub-expression for the
    /// rows it read: an expression that does not depend on the row a scan is
    /// visiting (`actor.treasury` inside a scan over provinces) is computed once
    /// per pass instead of once per row. The outcome is always equal to
    /// [`evaluate`](Trigger::evaluate)'s; only the number of reads differs.
    pub fn evaluate_hoisted(&self, ctx: &Ctx<'_>) -> TriggerOutcome {
        let mut budget = Budget::new();
        let mut memo = HoistMemo::new();
        let holds = run(&self.root, ctx, &mut budget, &mut memo);
        TriggerOutcome {
            holds,
            truncated: budget.truncated(),
        }
    }

    /// Explains the answer: the tree of blocks and conditions with the value of
    /// each, following the evaluation order (what evaluation did not need to look
    /// at is shown as [`ExplainKind::NotTaken`]). The root value equals
    /// [`evaluate`](Trigger::evaluate)'s `holds`; for a trigger that did not fire,
    /// [`ExplainNode::unmet`] lists the conditions that did not hold, with their
    /// values.
    pub fn explain(&self, ctx: &Ctx<'_>) -> ExplainNode {
        let mut budget = Budget::new();
        explain_in(&self.root, ctx, &mut budget)
    }

    /// The scopes any expression of the trigger reads (and any switch or scan
    /// rebinds), ascending. Scopes from index 63 on are not listed.
    pub fn scopes_used(&self) -> Vec<usize> {
        (0..63)
            .filter(|index| self.scopes & (1u64 << index) != 0)
            .collect()
    }

    /// The scope mask (see [`Program::scopes_used`]); bit 63 marks scopes of index 63 or more.
    pub(crate) fn scope_mask(&self) -> u64 {
        self.scopes
    }

    /// Whether the trigger holds (see [`evaluate`](Trigger::evaluate) for the
    /// truncation flag).
    pub fn eval(&self, ctx: &Ctx<'_>) -> bool {
        self.evaluate(ctx).holds
    }

    /// Every column any part of the trigger can read, sorted. Like
    /// [`Program::read_set`] it counts branches that short-circuiting may skip.
    pub fn read_set(&self) -> &BTreeSet<ColumnRef> {
        &self.reads
    }

    /// Names of the tables whose set of rows a scan enumerates. A scheduler
    /// treats these like reads of "which rows exist".
    pub fn scanned_tables(&self) -> &BTreeSet<&'static str> {
        &self.scans
    }

    /// Ids of the events `had_event` asks about, sorted.
    pub fn event_ids(&self) -> Vec<&str> {
        self.events.iter().map(String::as_str).collect()
    }

    /// Whether any part reads the date or tick.
    pub fn uses_clock(&self) -> bool {
        self.uses_clock
    }

    /// Number of conditions and blocks.
    pub fn node_count(&self) -> usize {
        self.nodes
    }
}
