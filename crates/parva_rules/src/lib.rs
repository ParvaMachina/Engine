//! Rule engine: expression language, effect IR, modifier aggregation and the explain tree (layer 1).
//!
//! The rule language is small on purpose (ADR-016): pure, total and typed.
//!
//! - **Pure and total.** No side effects, no loops, no recursion. `Fx` arithmetic
//!   saturates, division by zero is defined, and reading through a missing
//!   relation yields the type's default value, so evaluation terminates and never
//!   panics.
//! - **Typed from the tables.** Names resolve against the [`Reflect`] metadata of
//!   the simulation tables ([`Schema`]): `province.owner.stability` follows the
//!   `owner` relation of `province` into the `country` table and reads its
//!   `stability` column. Numbers, `bool` and row ids are the three [`Ty`]s.
//!   Conditions must be `Bool`: [`compile_condition`] rejects anything else at the
//!   position of the offending expression.
//! - **Analysable.** Compilation yields an IR [`Program`] with its static *read
//!   set* (every column the source mentions, even in a branch that short-circuiting
//!   may skip). Effects ([`effect`]) additionally yield a *write set*.
//! - **Rich enough for rules.** Calls of built-in functions (`min`, `max`,
//!   `clamp`, `abs`, `floor`, `ceil`, `round`, `sqrt`), the conditional
//!   `if(condition, a, b)` and temporal conditions (`tick()`, `year()`,
//!   `month()`, `day()`, `had_event("id", days)`, see [`temporal`]) are part of
//!   the language. Structured conditions ([`trigger`]) combine expressions with
//!   `all` / `any` / `not` and move between rows with scope switches and scans
//!   ([`scope`]); probabilities and weighted choices ([`chance`]) sit on top of
//!   `parva_det::rng` and stay outside the expression language, so rules remain
//!   pure.
//! - **Explainable.** [`Program::explain`] records the value of every
//!   sub-expression ([`ExplainNode`]), including the branch of an `if` that was
//!   not taken; [`Trigger::explain`] and [`EffectProgram::explain`] say why a
//!   trigger held or not and why a write was planned; [`modifier`] stacks
//!   modifier contributions (flat, increase, multiplier, caps) into a
//!   [`Breakdown`] that names the source of every item (ADR-021). Explanations
//!   are recomputed, never stored; a caller that needs only the number takes
//!   [`ModifierSet::total_in`], which builds none.
//! - **Knowing.** A rule an actor decides by reads through [`known::KnownData`],
//!   which has only what the actor knows (ADR-031).
//! - **Declared.** The columns content may write and the modifier keys it may
//!   use are declared on the [`Schema`] ([`Schema::writable`],
//!   [`Schema::modifier_key`]); [`vocabulary`] turns the schema into the rule
//!   dictionary document.
//! - **Derived and cached.** [`derived`] computes derived columns (attributes)
//!   from a base expression and a modifier key; [`cache`] remembers results
//!   reactively, invalidated by the columns they read, and hoists work that does
//!   not depend on the row a scan is visiting.
//!
//! Pipeline: [`parser`] (source to AST, [`ast`]) -> [`typeck`] (AST to typed tree)
//! -> [`ir`] (typed tree to a flat arena IR with constant folding and read-set
//! inference) -> [`eval`] / [`explain`]. Input ceilings live in [`limits`].
//!
//! The crate root enforces the determinism rules of ADR-010.
//!
//! [`Reflect`]: parva_sim::Reflect

#![deny(clippy::float_arithmetic)]

pub mod ast;
pub mod cache;
pub mod chance;
pub mod derived;
pub mod effect;
pub mod eval;
pub mod event;
pub mod explain;
pub mod ir;
pub mod known;
pub mod limits;
pub mod modifier;
pub mod parser;
pub mod schema;
pub mod scope;
pub mod temporal;
pub mod trace;
pub mod trigger;
pub mod typeck;
pub mod vocab;

pub use ast::Span;
pub use cache::{CacheDeps, CacheKey, CacheMismatch, CacheStats, CachedValue, RuleCache};
pub use chance::{Chance, Probability, WeightedChoice, WeightedOptionSpec, compile_weighted, roll};
pub use derived::{
    AttributeError, AttributeErrorKind, AttributeSpec, AttributeSystem, ComputedAttributes,
    MAX_ATTRIBUTE_ROWS, MAX_ATTRIBUTES, compile_attributes,
};
pub use effect::{
    Effect, EffectError, EffectPlan, EffectProgram, EffectSpec, PlannedEvent, PlannedWrite,
    TriggerEvent, TriggeredEvent, WriteOp, compile_effects,
};
pub use eval::{Ctx, DataSource, MemorySource, Value};
pub use explain::{BlockKind, ExplainKind, ExplainNode, MAX_EXPLAIN_ROWS};
pub use ir::{Node, NodeId, Program};
pub use known::KnownData;
pub use limits::{
    MAX_CALL_ARGS, MAX_EFFECT_NESTING, MAX_EFFECTS, MAX_NESTING, MAX_PATH_SEGMENTS,
    MAX_SCOPE_DEPTH, MAX_SCOPE_ROWS, MAX_SCOPE_VISITS, MAX_SOURCE_LEN, MAX_STRING_LEN,
    MAX_TREE_DEPTH, MAX_TRIGGER_NESTING, MAX_TRIGGER_NODES, MAX_WEIGHTED_OPTIONS,
};
pub use modifier::{
    Amount, Breakdown, Contribution, ExtraContribution, Layer, Modifier, ModifierError,
    ModifierKey, ModifierSet, ModifierSource, ModifierTarget, Stacking, Stages,
};
pub use schema::{ColumnRef, ModifierKeyDecl, Schema, SchemaError, TableIx, Ty};
pub use scope::{Quantifier, ScopeScan, ScopeScanSpec, ScopeSwitch, ScopeSwitchSpec};
pub use temporal::{ClockField, Moment};
pub use trace::{
    Cause, Condition, Draw, Dropped, Evaluation, EventTracer, Firing, Standing, Starter,
    StarterKind, StarterRun, Traced, Watch,
};
pub use trigger::{Trigger, TriggerOutcome, TriggerSpec, compile_trigger};
pub use vocab::{Vocabulary, vocabulary};

/// What went wrong. Every kind has a stable [`code`](ErrorKind::code) that
/// content diagnostics can carry (the error catalogue of ADR-022).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorKind {
    /// Source text or tree exceeds a ceiling of [`limits`].
    Limit,
    /// Unreadable character or malformed number.
    Lex,
    /// Token sequence is not an expression.
    Syntax,
    /// First path segment is not a declared scope.
    UnknownScope,
    /// Path segment names no column of the table it is read from.
    UnknownField,
    /// Operand or value of the wrong type.
    Type,
    /// A condition position holds an expression that is not `Bool`.
    NotCondition,
    /// Effect target that cannot be written.
    NotWritable,
}

impl ErrorKind {
    /// Stable machine-readable code, never renamed once published.
    pub fn code(self) -> &'static str {
        match self {
            ErrorKind::Limit => "rules.limit",
            ErrorKind::Lex => "rules.lex",
            ErrorKind::Syntax => "rules.syntax",
            ErrorKind::UnknownScope => "rules.unknown_scope",
            ErrorKind::UnknownField => "rules.unknown_field",
            ErrorKind::Type => "rules.type",
            ErrorKind::NotCondition => "rules.not_condition",
            ErrorKind::NotWritable => "rules.not_writable",
        }
    }
}

/// A compile error with the position it refers to.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message} (bytes {}..{})", .span.start, .span.end)]
pub struct Error {
    /// Category, with a stable code.
    pub kind: ErrorKind,
    /// Human readable message.
    pub message: String,
    /// Offending part of the source.
    pub span: Span,
}

impl Error {
    /// Builds an error.
    pub fn new(kind: ErrorKind, message: impl Into<String>, span: Span) -> Error {
        Error {
            kind,
            message: message.into(),
            span,
        }
    }

    /// 1-based `(line, column)` where the error starts; columns count characters.
    pub fn position(&self, source: &str) -> (usize, usize) {
        let head = source.get(..self.span.start).unwrap_or(source);
        let line = head.matches('\n').count() + 1;
        let line_start = head.rfind('\n').map_or(0, |index| index + 1);
        let column = head
            .get(line_start..)
            .map_or(0, |text| text.chars().count())
            + 1;
        (line, column)
    }

    /// 1-based column (in characters) where the error starts, on its line.
    pub fn column(&self, source: &str) -> usize {
        self.position(source).1
    }

    /// Multi-line rendering: message, position and the offending source line
    /// with a caret line under the span.
    pub fn render(&self, source: &str) -> String {
        let (line_no, column) = self.position(source);
        let line = source.lines().nth(line_no - 1).unwrap_or_default();
        let line_start = source
            .get(..self.span.start)
            .and_then(|head| head.rfind('\n'))
            .map_or(0, |index| index + 1);
        let line_end = line_start + line.len();
        let span_end = self.span.end.min(line_end).max(self.span.start);
        let width = source
            .get(self.span.start..span_end)
            .map_or(1, |text| text.chars().count())
            .max(1);
        format!(
            "error[{}]: {}\n --> line {line_no}, column {column}\n  | {}\n  | {}{}",
            self.kind.code(),
            self.message,
            single_line(line),
            " ".repeat(column - 1),
            "^".repeat(width)
        )
    }
}

/// A compile error in a structured spec (a trigger, a weighted choice), with
/// the path of the offending part of the spec.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{location}: {error}")]
pub struct LocatedError {
    /// Path into the spec, e.g. `all[1].scan.filter` or `[2].weight`; empty
    /// when the spec as a whole is at fault.
    pub location: String,
    /// The error inside that part (its span refers to that part's text).
    #[source]
    pub error: Error,
}

/// Replaces tabs and other whitespace by single spaces, one per character, so
/// caret columns keep lining up.
pub(crate) fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

/// Compiles `source` against `schema`: parse, type-check, lower to IR. The
/// expression may have any type; see [`Program::ty`].
///
/// # Errors
///
/// Returns the first lexical, syntax or type error with its source position.
pub fn compile(source: &str, schema: &Schema) -> Result<Program, Error> {
    compile_expecting(source, schema, None)
}

/// Compiles `source` as a condition: the expression must be `Bool`. A number
/// or row id in condition position is an error at the whole expression.
///
/// # Errors
///
/// As [`compile`], plus [`ErrorKind::NotCondition`] when the type is not `Bool`.
pub fn compile_condition(source: &str, schema: &Schema) -> Result<Program, Error> {
    compile_expecting(source, schema, Some(Ty::Bool))
}

/// Compiles `source` as a value of type `expected`.
///
/// # Errors
///
/// As [`compile`], plus [`ErrorKind::Type`] (or [`ErrorKind::NotCondition`] for
/// `Bool`) when the type differs.
pub fn compile_as(source: &str, schema: &Schema, expected: Ty) -> Result<Program, Error> {
    compile_expecting(source, schema, Some(expected))
}

fn compile_expecting(
    source: &str,
    schema: &Schema,
    expected: Option<Ty>,
) -> Result<Program, Error> {
    let ast = parser::parse(source)?;
    let typed = typeck::check(&ast, schema)?;
    if let Some(expected) = expected {
        typeck::expect_value(&typed, expected, schema)?;
    }
    Ok(ir::lower(source, &typed))
}
