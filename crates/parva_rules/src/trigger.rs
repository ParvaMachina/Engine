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

use crate::eval::Ctx;
use crate::ir::Program;
use crate::limits::{MAX_SCOPE_DEPTH, MAX_TRIGGER_NESTING, MAX_TRIGGER_NODES};
use crate::schema::{ColumnRef, Schema};
use crate::scope::{
    Budget, ScanField, ScopeScan, ScopeScanSpec, ScopeSwitch, ScopeSwitchSpec, SwitchField,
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

#[derive(Clone, Debug)]
enum TriggerNode {
    Condition(Program),
    All(Vec<TriggerNode>),
    Any(Vec<TriggerNode>),
    Not(Box<TriggerNode>),
    Switch(ScopeSwitch, Box<TriggerNode>),
    Scan(ScopeScan, Box<TriggerNode>),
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
    fn expression(&mut self, program: &Program) {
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
                Ok(TriggerNode::Condition(program))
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
                let body = self.node(then, &at(&here, "then"), depth + 1, scope_depth + 1)?;
                Ok(TriggerNode::Switch(compiled, Box::new(body)))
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
                let body = self.node(then, &at(&here, "then"), depth + 1, scope_depth + 1)?;
                Ok(TriggerNode::Scan(compiled, Box::new(body)))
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
    };
    let root = compiler.node(spec, "", 1, 0)?;
    Ok(Trigger {
        root,
        reads: compiler.reads,
        scans: compiler.scans,
        events: compiler.events,
        uses_clock: compiler.uses_clock,
        nodes: compiler.nodes,
    })
}

fn run(node: &TriggerNode, ctx: &Ctx<'_>, budget: &mut Budget) -> bool {
    match node {
        TriggerNode::Condition(program) => program.eval_bool(ctx),
        TriggerNode::All(list) => list.iter().all(|item| run(item, ctx, budget)),
        TriggerNode::Any(list) => list.iter().any(|item| run(item, ctx, budget)),
        TriggerNode::Not(inner) => !run(inner, ctx, budget),
        TriggerNode::Switch(switch, body) => switch.enter(ctx, |inner| run(body, inner, budget)),
        TriggerNode::Scan(scan, body) => {
            scan.run(ctx, budget, |inner, budget| run(body, inner, budget))
        }
    }
}

impl Trigger {
    /// Evaluates the trigger.
    pub fn evaluate(&self, ctx: &Ctx<'_>) -> TriggerOutcome {
        let mut budget = Budget::new();
        let holds = run(&self.root, ctx, &mut budget);
        TriggerOutcome {
            holds,
            truncated: budget.truncated(),
        }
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
