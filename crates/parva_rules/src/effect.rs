//! Structural effect IR and write-set inference (ADR-016).
//!
//! Effects are not scripts: they are a small, finite tree of writes and
//! conditionals whose targets are statically known columns. That is what makes
//! the *write set* computable at compile time, next to the read set, so a
//! scheduler can tell which rules may run in parallel.
//!
//! An [`EffectSpec`] is the surface form (what content files deserialise into;
//! every expression is source text). [`compile_effects`] type-checks it against a
//! [`Schema`] and produces an [`EffectProgram`] with its read and write sets.
//! [`EffectProgram::plan`] evaluates it against a [`Ctx`] into the concrete
//! writes it asks for; applying them to the tables is the host's job. All
//! effects of one list read the same state: they do not see each other's writes.
//!
//! Only canonical columns are writable: derived and `#[save(skip)]` columns are
//! rejected with [`ErrorKind::NotWritable`]. When the schema declares its
//! writable columns ([`Schema::writable`]) only those are accepted; a target
//! outside the declaration is rejected at compile time with the same error kind.
//!
//! A third effect starts an event: `trigger_event` ([`EffectSpec::TriggerEvent`])
//! names an event definition, a delay in days and the row it fires for. It is
//! not a write, so [`EffectProgram::plan`] leaves it out and
//! [`EffectProgram::plan_full`] returns it as a [`PlannedEvent`], next to the
//! writes; the program lists the events it can start
//! ([`EffectProgram::triggered_events`]), which is how a set of events checks
//! that its chains lead somewhere.
//!
//! [`EffectProgram::explain`] answers "why this write": it shows which branch of
//! each conditional ran and what every write's value came from.

use std::collections::BTreeSet;

use crate::eval::{Ctx, Value};
use crate::explain::{BlockKind, ExplainKind, ExplainNode};
use crate::ir::{self, Program};
use crate::limits::{MAX_EFFECT_NESTING, MAX_EFFECTS, MAX_STRING_LEN};
use crate::parser;
use crate::schema::{ColumnRef, Schema, Ty};
use crate::trace::Condition;
use crate::typeck::{self, TKind};
use crate::{Error, ErrorKind, Span, compile, compile_as, compile_condition};

/// How a write combines with the current cell value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOp {
    /// Replace the cell.
    Set,
    /// Add to the cell (number columns only, saturating).
    Add,
}

/// Surface form of an effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectSpec {
    /// `target := value`.
    Set {
        /// Path to the column written, e.g. `province.owner.treasury`.
        target: String,
        /// Expression for the new value; its type must be the column's type.
        value: String,
    },
    /// `target += value` for a number column.
    Add {
        /// Path to the column written.
        target: String,
        /// Number expression.
        value: String,
    },
    /// Starts the event definition `id` after `delay_days`.
    TriggerEvent {
        /// Id of the event definition.
        id: String,
        /// Days to wait before the event fires (`0`: when the queue is next drained).
        delay_days: u32,
        /// Expression for the row the event fires for (its type must be a row);
        /// `None` is the schema's primary scope, the first one declared.
        scope: Option<String>,
    },
    /// Conditional block.
    If {
        /// `Bool` expression.
        condition: String,
        /// Effects run when the condition holds.
        then: Vec<EffectSpec>,
        /// Effects run when it does not.
        otherwise: Vec<EffectSpec>,
    },
}

/// A compile error in an effect list, with where in the list it happened.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{location}: {error}")]
pub struct EffectError {
    /// Path into the list, e.g. `[1].then[0].value`.
    pub location: String,
    /// The error inside that expression (its span refers to that expression's text).
    #[source]
    pub error: Error,
}

/// One compiled write.
#[derive(Clone, Debug)]
pub struct Write {
    target: String,
    base: Program,
    column: ColumnRef,
    op: WriteOp,
    value: Program,
}

impl Write {
    /// The column written.
    pub fn column(&self) -> ColumnRef {
        self.column
    }

    /// The target path as written, e.g. `province.owner.treasury`.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// How the value combines with the cell.
    pub fn op(&self) -> WriteOp {
        self.op
    }
}

/// A compiled `trigger_event`.
#[derive(Clone, Debug)]
pub struct TriggerEvent {
    id: String,
    delay_days: u32,
    table: &'static str,
    scope: Program,
}

impl TriggerEvent {
    /// Id of the event definition started.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Days before it fires.
    pub fn delay_days(&self) -> u32 {
        self.delay_days
    }

    /// The table of the row the event fires for.
    pub fn table(&self) -> &'static str {
        self.table
    }
}

/// An event an effect list asks to start, as [`EffectProgram::triggered_events`]
/// lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggeredEvent {
    /// Id of the event definition.
    pub id: String,
    /// Days before it fires.
    pub delay_days: u32,
    /// The table of the row it fires for.
    pub table: &'static str,
}

/// An event an evaluation asks to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedEvent {
    /// Id of the event definition.
    pub id: String,
    /// Days to wait before it fires.
    pub delay_days: u32,
    /// The table of the row it fires for.
    pub table: &'static str,
    /// Slot index of that row.
    pub row: u32,
}

/// A `trigger_event` effect of a list, with the way there: what a
/// [tracer](crate::trace) reads.
pub(crate) struct EventPath {
    /// Id of the event it starts.
    pub(crate) id: String,
    /// The row it would start it for; `None` when the scope reads as "no row".
    pub(crate) row: Option<u32>,
    /// The conditions of the `if`s around it, outermost first.
    pub(crate) conditions: Vec<Condition>,
    /// Whether the list asks for it: every condition holds and there is a row.
    pub(crate) taken: bool,
}

/// What an effect list asks for: the writes and the events, each in source order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectPlan {
    /// The writes ([`EffectProgram::plan`] returns only these).
    pub writes: Vec<PlannedWrite>,
    /// The events to start; one whose scope reads as "no row" is dropped.
    pub events: Vec<PlannedEvent>,
}

/// A compiled effect.
#[derive(Clone, Debug)]
pub enum Effect {
    /// A write.
    Write(Write),
    /// An event to start.
    TriggerEvent(TriggerEvent),
    /// A conditional block.
    If {
        /// `Bool` program.
        condition: Program,
        /// Run when true.
        then: Vec<Effect>,
        /// Run when false.
        otherwise: Vec<Effect>,
    },
}

/// A write an evaluation asks for. The row is a slot index of `column.table`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedWrite {
    /// Column to write.
    pub column: ColumnRef,
    /// Row slot index.
    pub row: u32,
    /// Set or add.
    pub op: WriteOp,
    /// The value to set or add.
    pub value: Value,
}

/// A compiled effect list with its static read and write sets.
#[derive(Clone, Debug)]
pub struct EffectProgram {
    effects: Vec<Effect>,
    reads: BTreeSet<ColumnRef>,
    writes: BTreeSet<ColumnRef>,
    triggered: Vec<TriggeredEvent>,
}

impl EffectProgram {
    /// The compiled effects, in source order.
    pub fn effects(&self) -> &[Effect] {
        &self.effects
    }

    /// Every column any condition, value or target path reads. Conservative:
    /// both branches of an `if` count.
    pub fn read_set(&self) -> &BTreeSet<ColumnRef> {
        &self.reads
    }

    /// Every column any write can touch. Conservative: both branches count.
    pub fn write_set(&self) -> &BTreeSet<ColumnRef> {
        &self.writes
    }

    /// Every event the list can start, in source order. Conservative: both
    /// branches of an `if` count.
    pub fn triggered_events(&self) -> &[TriggeredEvent] {
        &self.triggered
    }

    /// Explains the effects against `ctx`: one node per effect, in order. A write
    /// shows the row its target path leads to and the value expression; a
    /// conditional shows its condition, the branch that ran and the one that did
    /// not ([`ExplainKind::NotTaken`]). The root value is the number of writes
    /// [`plan`](EffectProgram::plan) returns.
    pub fn explain(&self, ctx: &Ctx<'_>) -> ExplainNode {
        let planned = i64::try_from(self.plan(ctx).len()).unwrap_or(i64::MAX);
        ExplainNode::node(
            ExplainKind::Block(BlockKind::Effects),
            "effects",
            Value::Fx(parva_det::Fx::from_int(planned)),
            explain_list(&self.effects, ctx),
        )
    }

    /// Every `trigger_event` effect of the list, both branches of every `if`
    /// included, in source order. The taken ones are the events of
    /// [`plan_full`](EffectProgram::plan_full), in its order.
    pub(crate) fn event_paths(&self, ctx: &Ctx<'_>) -> Vec<EventPath> {
        let mut out = Vec::new();
        paths_list(&self.effects, ctx, &mut Vec::new(), &mut out);
        out
    }

    /// Evaluates the effects against `ctx` and returns the writes they ask for,
    /// in source order. A write whose target path ends in "no row" (an unbound
    /// scope or a `none` relation) is dropped.
    pub fn plan(&self, ctx: &Ctx<'_>) -> Vec<PlannedWrite> {
        self.plan_full(ctx).writes
    }

    /// Like [`plan`](EffectProgram::plan), and the events the list starts too.
    pub fn plan_full(&self, ctx: &Ctx<'_>) -> EffectPlan {
        let mut out = EffectPlan::default();
        plan_list(&self.effects, ctx, &mut out);
        out
    }
}

fn op_name(op: WriteOp) -> &'static str {
    match op {
        WriteOp::Set => "set",
        WriteOp::Add => "add",
    }
}

fn explain_list(effects: &[Effect], ctx: &Ctx<'_>) -> Vec<ExplainNode> {
    let mut nodes = Vec::with_capacity(effects.len());
    for effect in effects {
        match effect {
            Effect::Write(write) => {
                let row = write.base.explain(ctx);
                let value = write.value.explain(ctx);
                let dropped = row.value.row().is_none();
                let text = format!(
                    "{} {}{}",
                    op_name(write.op),
                    write.target,
                    if dropped { " (dropped: no row)" } else { "" }
                );
                nodes.push(ExplainNode::node(
                    ExplainKind::Block(BlockKind::Write),
                    text,
                    value.value,
                    vec![row, value],
                ));
            }
            Effect::TriggerEvent(event) => {
                let row = event.scope.explain(ctx);
                let dropped = row.value.row().is_none();
                let text = format!(
                    "trigger_event {} (+{} days){}",
                    event.id,
                    event.delay_days,
                    if dropped { " (dropped: no row)" } else { "" }
                );
                nodes.push(ExplainNode::node(
                    ExplainKind::Block(BlockKind::Write),
                    text,
                    row.value,
                    vec![row],
                ));
            }
            Effect::If {
                condition,
                then,
                otherwise,
            } => {
                let mut tree = condition.explain(ctx);
                tree.kind = ExplainKind::Condition;
                let holds = tree.value.bool();
                let list = |label: &str, effects: &[Effect], taken: bool| {
                    let mut node = ExplainNode::node(
                        ExplainKind::Block(BlockKind::Effects),
                        label,
                        Value::Bool(taken),
                        explain_list(effects, ctx),
                    );
                    if !taken {
                        node.kind = ExplainKind::NotTaken;
                    }
                    node
                };
                let text = format!("if {}", crate::single_line(condition.source()));
                nodes.push(ExplainNode::node(
                    ExplainKind::Block(BlockKind::Branch),
                    text,
                    Value::Bool(holds),
                    vec![
                        tree,
                        list("then", then, holds),
                        list("otherwise", otherwise, !holds),
                    ],
                ));
            }
        }
    }
    nodes
}

fn paths_list(
    effects: &[Effect],
    ctx: &Ctx<'_>,
    way: &mut Vec<Condition>,
    out: &mut Vec<EventPath>,
) {
    for effect in effects {
        match effect {
            Effect::Write(_) => {}
            Effect::TriggerEvent(event) => {
                let row = event.scope.eval_row(ctx);
                out.push(EventPath {
                    id: event.id.clone(),
                    row,
                    conditions: way.clone(),
                    taken: row.is_some() && way.iter().all(Condition::met),
                });
            }
            Effect::If {
                condition,
                then,
                otherwise,
            } => {
                let mut tree = condition.explain(ctx);
                tree.kind = ExplainKind::Condition;
                for (expected, branch) in [(true, then), (false, otherwise)] {
                    way.push(Condition {
                        expected,
                        tree: tree.clone(),
                    });
                    paths_list(branch, ctx, way, out);
                    way.pop();
                }
            }
        }
    }
}

fn plan_list(effects: &[Effect], ctx: &Ctx<'_>, out: &mut EffectPlan) {
    for effect in effects {
        match effect {
            Effect::TriggerEvent(event) => {
                if let Some(row) = event.scope.eval_row(ctx) {
                    out.events.push(PlannedEvent {
                        id: event.id.clone(),
                        delay_days: event.delay_days,
                        table: event.table,
                        row,
                    });
                }
            }
            Effect::Write(write) => {
                let Some(row) = write.base.eval_row(ctx) else {
                    continue;
                };
                out.writes.push(PlannedWrite {
                    column: write.column,
                    row,
                    op: write.op,
                    value: write.value.eval(ctx),
                });
            }
            Effect::If {
                condition,
                then,
                otherwise,
            } => {
                let branch = if condition.eval_bool(ctx) {
                    then
                } else {
                    otherwise
                };
                plan_list(branch, ctx, out);
            }
        }
    }
}

struct Compiler<'a> {
    schema: &'a Schema,
    reads: BTreeSet<ColumnRef>,
    writes: BTreeSet<ColumnRef>,
    triggered: Vec<TriggeredEvent>,
    count: usize,
}

fn at(location: &str, part: &str, error: Error) -> EffectError {
    EffectError {
        location: format!("{location}{part}"),
        error,
    }
}

impl Compiler<'_> {
    fn list(
        &mut self,
        specs: &[EffectSpec],
        location: &str,
        depth: usize,
    ) -> Result<Vec<Effect>, EffectError> {
        let mut effects = Vec::with_capacity(specs.len());
        for (index, spec) in specs.iter().enumerate() {
            let here = format!("{location}[{index}]");
            self.count += 1;
            if self.count > MAX_EFFECTS {
                return Err(at(
                    &here,
                    "",
                    Error::new(
                        ErrorKind::Limit,
                        format!("an effect list has at most {MAX_EFFECTS} effects"),
                        Span { start: 0, end: 0 },
                    ),
                ));
            }
            effects.push(self.effect(spec, &here, depth)?);
        }
        Ok(effects)
    }

    fn effect(
        &mut self,
        spec: &EffectSpec,
        location: &str,
        depth: usize,
    ) -> Result<Effect, EffectError> {
        match spec {
            EffectSpec::Set { target, value } => self.write(WriteOp::Set, target, value, location),
            EffectSpec::Add { target, value } => self.write(WriteOp::Add, target, value, location),
            EffectSpec::TriggerEvent {
                id,
                delay_days,
                scope,
            } => self.trigger_event(id, *delay_days, scope.as_deref(), location),
            EffectSpec::If {
                condition,
                then,
                otherwise,
            } => {
                if depth >= MAX_EFFECT_NESTING {
                    return Err(at(
                        location,
                        "",
                        Error::new(
                            ErrorKind::Limit,
                            format!("`if` blocks nest at most {MAX_EFFECT_NESTING} deep"),
                            Span { start: 0, end: 0 },
                        ),
                    ));
                }
                let program = compile_condition(condition, self.schema)
                    .map_err(|error| at(location, ".condition", error))?;
                self.reads.extend(program.read_set().iter().copied());
                let then = self.list(then, &format!("{location}.then"), depth + 1)?;
                let otherwise =
                    self.list(otherwise, &format!("{location}.otherwise"), depth + 1)?;
                Ok(Effect::If {
                    condition: program,
                    then,
                    otherwise,
                })
            }
        }
    }

    fn trigger_event(
        &mut self,
        id: &str,
        delay_days: u32,
        scope: Option<&str>,
        location: &str,
    ) -> Result<Effect, EffectError> {
        if id.is_empty() || id.len() > MAX_STRING_LEN {
            return Err(at(
                location,
                ".id",
                Error::new(
                    ErrorKind::Limit,
                    format!("an event id is between 1 and {MAX_STRING_LEN} bytes"),
                    Span {
                        start: 0,
                        end: id.len(),
                    },
                ),
            ));
        }
        let source = match scope {
            Some(source) => source,
            None => self.schema.scope_name(0).ok_or_else(|| {
                at(
                    location,
                    ".scope",
                    Error::new(
                        ErrorKind::UnknownScope,
                        "the schema declares no scope, so `trigger_event` needs a `scope` expression",
                        Span { start: 0, end: 0 },
                    ),
                )
            })?,
        };
        let program =
            compile(source, self.schema).map_err(|error| at(location, ".scope", error))?;
        let Ty::Row(table) = program.ty() else {
            return Err(at(
                location,
                ".scope",
                Error::new(
                    ErrorKind::Type,
                    format!(
                        "the scope of `trigger_event` must be a row, but `{source}` is {}",
                        self.schema.ty_name(program.ty())
                    ),
                    Span {
                        start: 0,
                        end: source.len(),
                    },
                ),
            ));
        };
        let name = self.schema.table(table).map_or("", |meta| meta.name);
        self.reads.extend(program.read_set().iter().copied());
        self.triggered.push(TriggeredEvent {
            id: id.to_string(),
            delay_days,
            table: name,
        });
        Ok(Effect::TriggerEvent(TriggerEvent {
            id: id.to_string(),
            delay_days,
            table: name,
            scope: program,
        }))
    }

    fn write(
        &mut self,
        op: WriteOp,
        target: &str,
        value: &str,
        location: &str,
    ) -> Result<Effect, EffectError> {
        let target_err = |error: Error| at(location, ".target", error);
        let ast = parser::parse(target).map_err(target_err)?;
        let typed = typeck::check(&ast, self.schema).map_err(target_err)?;
        let TKind::Column { base, column } = &typed.kind else {
            return Err(target_err(Error::new(
                ErrorKind::NotWritable,
                "an effect target must name a column, like `scope.column`",
                typed.span,
            )));
        };
        let table = self.schema.table_index(column.table).unwrap_or_default();
        // Effects change canonical state: a derived column is recomputed, and a
        // `#[save(skip)]` column is neither saved nor hashed, so a write to it
        // would vanish on load without any desync showing up (ADR-018).
        if let Some((meta, _)) = self.schema.column(table, column.column) {
            if meta.derived {
                return Err(target_err(Error::new(
                    ErrorKind::NotWritable,
                    format!(
                        "column `{column}` is derived (recomputed from other state); it cannot be written"
                    ),
                    typed.span,
                )));
            }
            if !meta.canonical {
                return Err(target_err(Error::new(
                    ErrorKind::NotWritable,
                    format!(
                        "column `{column}` is not part of the canonical state (`#[save(skip)]`); it cannot be written"
                    ),
                    typed.span,
                )));
            }
        }
        if !self.schema.is_writable(*column) {
            return Err(target_err(Error::new(
                ErrorKind::NotWritable,
                format!(
                    "column `{column}` is not declared writable; declare it with `Schema::writable`"
                ),
                typed.span,
            )));
        }
        if op == WriteOp::Add && typed.ty != Ty::Fx {
            return Err(target_err(Error::new(
                ErrorKind::Type,
                format!(
                    "`add` needs a number column, but `{column}` is {}",
                    self.schema.ty_name(typed.ty)
                ),
                typed.span,
            )));
        }
        let value_program = compile_as(value, self.schema, typed.ty)
            .map_err(|error| at(location, ".value", error))?;
        let base_program = ir::lower(target, base);
        self.reads.extend(base_program.read_set().iter().copied());
        self.reads.extend(value_program.read_set().iter().copied());
        self.writes.insert(*column);
        Ok(Effect::Write(Write {
            target: target.to_string(),
            base: base_program,
            column: *column,
            op,
            value: value_program,
        }))
    }
}

/// Compiles an effect list against `schema`.
///
/// # Errors
///
/// Returns the first error with its location in the list. Targets must be
/// writable columns (not derived), values must have the column's type, `add`
/// needs a number column, conditions must be `Bool`, and the list stays within
/// [`MAX_EFFECTS`] and [`MAX_EFFECT_NESTING`].
pub fn compile_effects(
    specs: &[EffectSpec],
    schema: &Schema,
) -> Result<EffectProgram, EffectError> {
    let mut compiler = Compiler {
        schema,
        reads: BTreeSet::new(),
        writes: BTreeSet::new(),
        triggered: Vec::new(),
        count: 0,
    };
    let effects = compiler.list(specs, "", 0)?;
    Ok(EffectProgram {
        effects,
        reads: compiler.reads,
        writes: compiler.writes,
        triggered: compiler.triggered,
    })
}
