//! Prototype P4: a small typed, pure, total expression language.
//!
//! Pipeline: [`parser`] (source to AST) -> [`typeck`] (AST to typed tree) ->
//! [`ir`] (typed tree to a flat arena IR with constant folding and read-set
//! inference) -> [`eval`] (evaluator) / [`explain`] (evaluation tree with the
//! value of every sub-expression).
//!
//! The language has `Fx` numbers (decimal fixed point from `parva_det`, no
//! floats anywhere), booleans, comparison, `and` / `or` / `not`, arithmetic and
//! field access (`actor.<field>`, `target.<field>`). It is total: division by
//! zero is defined by `Fx` (saturating), there are no loops, so evaluation
//! always terminates and never panics.
//!
//! This is throwaway prototype code (see the plan); nothing here moves into
//! `crates/` as is.

#![forbid(unsafe_code)]

use core::fmt;

pub mod eval;
pub mod explain;
pub mod ir;
pub mod parser;
pub mod typeck;

pub use eval::{Ctx, Record, Value};
pub use explain::ExplainNode;
pub use ir::{FieldRef, Node, Program};
pub use typeck::{ArithOp, CmpOp, Schema, Scope, Ty};

/// Longest accepted source text, in bytes (untrusted input ceiling, ADR-016).
pub const MAX_SOURCE_LEN: usize = 1024;

/// Deepest accepted nesting of parentheses, `not` and unary `-`.
pub const MAX_NESTING: usize = 64;

/// Half-open byte range into the source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// First byte of the range.
    pub start: usize,
    /// One past the last byte of the range.
    pub end: usize,
}

impl Span {
    /// Smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// A compile error with the position it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Human readable message.
    pub message: String,
    /// Offending part of the source.
    pub span: Span,
}

impl Error {
    /// Builds an error.
    pub fn new(message: impl Into<String>, span: Span) -> Error {
        Error {
            message: message.into(),
            span,
        }
    }

    /// 1-based column (in characters) where the error starts.
    pub fn column(&self, source: &str) -> usize {
        source
            .get(..self.span.start)
            .map_or(source.chars().count(), |head| head.chars().count())
            + 1
    }

    /// Multi-line rendering: message, column and the source with a caret line.
    pub fn render(&self, source: &str) -> String {
        let column = self.column(source);
        let width = source
            .get(self.span.start..self.span.end)
            .map_or(1, |text| text.chars().count())
            .max(1);
        let line = single_line(source);
        format!(
            "error: {}\n --> column {}\n  | {}\n  | {}{}",
            self.message,
            column,
            line,
            " ".repeat(column - 1),
            "^".repeat(width)
        )
    }
}

/// Replaces line breaks and tabs by single spaces, one per character, so text
/// stays on one line and caret columns keep lining up.
pub(crate) fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (bytes {}..{})",
            self.message, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for Error {}

/// Compiles `source` against `schema`: parse, type-check, lower to IR.
///
/// # Errors
///
/// Returns the first lexical, syntax or type error with its source position.
pub fn compile(source: &str, schema: &Schema) -> Result<Program, Error> {
    if source.len() > MAX_SOURCE_LEN {
        return Err(Error::new(
            format!("expression is longer than {MAX_SOURCE_LEN} bytes"),
            Span {
                start: MAX_SOURCE_LEN.min(source.len()),
                end: source.len(),
            },
        ));
    }
    let ast = parser::parse(source)?;
    let typed = typeck::check(&ast, schema)?;
    Ok(ir::lower(source, &typed))
}
