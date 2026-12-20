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
//! rejected with [`ErrorKind::NotWritable`].

use std::collections::BTreeSet;

use crate::eval::{Ctx, Value};
use crate::ir::{self, Program};
use crate::limits::{MAX_EFFECT_NESTING, MAX_EFFECTS};
use crate::parser;
use crate::schema::{ColumnRef, Schema, Ty};
use crate::typeck::{self, TKind};
use crate::{Error, ErrorKind, Span, compile_as, compile_condition};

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

    /// How the value combines with the cell.
    pub fn op(&self) -> WriteOp {
        self.op
    }
}

/// A compiled effect.
#[derive(Clone, Debug)]
pub enum Effect {
    /// A write.
    Write(Write),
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

    /// Evaluates the effects against `ctx` and returns the writes they ask for,
    /// in source order. A write whose target path ends in "no row" (an unbound
    /// scope or a `none` relation) is dropped.
    pub fn plan(&self, ctx: &Ctx<'_>) -> Vec<PlannedWrite> {
        let mut out = Vec::new();
        plan_list(&self.effects, ctx, &mut out);
        out
    }
}

fn plan_list(effects: &[Effect], ctx: &Ctx<'_>, out: &mut Vec<PlannedWrite>) {
    for effect in effects {
        match effect {
            Effect::Write(write) => {
                let Some(row) = write.base.eval_row(ctx) else {
                    continue;
                };
                out.push(PlannedWrite {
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
        count: 0,
    };
    let effects = compiler.list(specs, "", 0)?;
    Ok(EffectProgram {
        effects,
        reads: compiler.reads,
        writes: compiler.writes,
    })
}
