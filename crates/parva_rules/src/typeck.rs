//! Type checker: resolves paths against a [`Schema`] and rejects ill-typed
//! expressions before anything is evaluated. Every error carries the position
//! of the offending operand.

use parva_det::Fx;

use crate::ast::{BinOp, Expr, ExprKind, Segment, Span, UnOp};
use crate::schema::{ColumnRef, Schema, Ty};
use crate::{Error, ErrorKind};

/// Arithmetic operators of the typed tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithOp {
    /// Saturating addition.
    Add,
    /// Saturating subtraction.
    Sub,
    /// Saturating multiplication.
    Mul,
    /// Saturating division (division by zero is defined by `Fx`).
    Div,
}

/// Comparison operators of the typed tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Type-checked expression. Every node knows its type and source range.
#[derive(Clone, Debug, PartialEq)]
pub struct TExpr {
    /// What the node is.
    pub kind: TKind,
    /// Type of the node's value.
    pub ty: Ty,
    /// Source range of the node.
    pub span: Span,
}

/// Shape of a [`TExpr`].
#[derive(Clone, Debug, PartialEq)]
pub enum TKind {
    /// Number literal.
    Num(Fx),
    /// Boolean literal.
    Bool(bool),
    /// A scope: the row bound to it by the evaluation context.
    Scope(usize),
    /// Read of a column of the row `base` evaluates to.
    Column {
        /// Row-typed expression the column is read from.
        base: Box<TExpr>,
        /// The column read.
        column: ColumnRef,
    },
    /// Arithmetic negation of an `Fx`.
    Neg(Box<TExpr>),
    /// Logical negation of a `Bool`.
    Not(Box<TExpr>),
    /// `Fx` arithmetic.
    Arith(ArithOp, Box<TExpr>, Box<TExpr>),
    /// Comparison; the `Ty` is the operand type.
    Cmp(CmpOp, Ty, Box<TExpr>, Box<TExpr>),
    /// Short-circuit conjunction.
    And(Box<TExpr>, Box<TExpr>),
    /// Short-circuit disjunction.
    Or(Box<TExpr>, Box<TExpr>),
}

fn type_error(message: String, span: Span) -> Error {
    Error::new(ErrorKind::Type, message, span)
}

fn expect(found: &TExpr, wanted: Ty, context: &str, schema: &Schema) -> Result<(), Error> {
    if found.ty == wanted {
        Ok(())
    } else {
        Err(type_error(
            format!(
                "{context} expects {}, found {}",
                schema.ty_name(wanted),
                schema.ty_name(found.ty)
            ),
            found.span,
        ))
    }
}

/// Requires `typed` to have type `expected`. A non-`Bool` expression where a
/// `Bool` is wanted is the dedicated [`ErrorKind::NotCondition`] error.
///
/// # Errors
///
/// Returns an error at the whole expression when the type differs.
pub fn expect_value(typed: &TExpr, expected: Ty, schema: &Schema) -> Result<(), Error> {
    if typed.ty == expected {
        return Ok(());
    }
    let (kind, wanted) = if expected == Ty::Bool {
        (
            ErrorKind::NotCondition,
            "a condition must be Bool".to_string(),
        )
    } else {
        (
            ErrorKind::Type,
            format!("expected {}", schema.ty_name(expected)),
        )
    };
    Err(Error::new(
        kind,
        format!("{wanted}, found {}", schema.ty_name(typed.ty)),
        typed.span,
    ))
}

fn check_path(segments: &[Segment], schema: &Schema) -> Result<TExpr, Error> {
    let first = &segments[0];
    let Some(scope) = schema.scope_index(&first.name) else {
        let known: Vec<&str> = schema.scope_names().collect();
        return Err(Error::new(
            ErrorKind::UnknownScope,
            format!(
                "unknown scope `{}`; available: {}",
                first.name,
                known.join(", ")
            ),
            first.span,
        ));
    };
    let table = schema.scope_table(scope).unwrap_or_default();
    let mut current = TExpr {
        kind: TKind::Scope(scope),
        ty: Ty::Row(table),
        span: first.span,
    };
    for (index, segment) in segments.iter().enumerate().skip(1) {
        let prefix = segments[..=index]
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(".");
        let Ty::Row(table) = current.ty else {
            let before = &prefix[..prefix.len() - segment.name.len() - 1];
            return Err(type_error(
                format!(
                    "cannot read `.{}`: `{before}` is {}, which has no fields",
                    segment.name,
                    schema.ty_name(current.ty)
                ),
                segment.span,
            ));
        };
        let Some((meta, ty)) = schema.column(table, &segment.name) else {
            let table_name = schema.table(table).map_or("?", |meta| meta.name);
            return Err(Error::new(
                ErrorKind::UnknownField,
                format!(
                    "unknown field `{prefix}`; table `{table_name}` has: {}",
                    schema.column_names(table).join(", ")
                ),
                segment.span,
            ));
        };
        let table_name = schema.table(table).map_or("?", |meta| meta.name);
        let Some(ty) = ty else {
            return Err(type_error(
                format!(
                    "column `{table_name}.{}` has type `{}`, which rules cannot read",
                    meta.name, meta.ty
                ),
                segment.span,
            ));
        };
        let span = first.span.to(segment.span);
        current = TExpr {
            kind: TKind::Column {
                base: Box::new(current),
                column: ColumnRef {
                    table: schema.table(table).map_or("?", |meta| meta.name),
                    column: meta.name,
                },
            },
            ty,
            span,
        };
    }
    Ok(current)
}

/// Type-checks `expr` against `schema`.
///
/// # Errors
///
/// Returns the first type error (unknown scope or field, wrong operand type)
/// with the position of the offending operand.
pub fn check(expr: &Expr, schema: &Schema) -> Result<TExpr, Error> {
    let span = expr.span;
    let typed = |kind, ty| TExpr { kind, ty, span };
    match &expr.kind {
        ExprKind::Num(value) => Ok(typed(TKind::Num(*value), Ty::Fx)),
        ExprKind::Bool(value) => Ok(typed(TKind::Bool(*value), Ty::Bool)),
        ExprKind::Path(segments) => {
            let mut path = check_path(segments, schema)?;
            // Keep the parentheses of `(a.b)` inside the span.
            path.span = span;
            Ok(path)
        }
        ExprKind::Unary(op, inner) => {
            let inner = check(inner, schema)?;
            match op {
                UnOp::Neg => {
                    expect(&inner, Ty::Fx, "unary `-`", schema)?;
                    Ok(typed(TKind::Neg(Box::new(inner)), Ty::Fx))
                }
                UnOp::Not => {
                    expect(&inner, Ty::Bool, "`not`", schema)?;
                    Ok(typed(TKind::Not(Box::new(inner)), Ty::Bool))
                }
            }
        }
        ExprKind::Binary(op, lhs, rhs) => {
            let lhs = check(lhs, schema)?;
            let rhs = check(rhs, schema)?;
            let context = format!("operator `{}`", op.symbol());
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                    expect(&lhs, Ty::Fx, &context, schema)?;
                    expect(&rhs, Ty::Fx, &context, schema)?;
                    let arith = match op {
                        BinOp::Add => ArithOp::Add,
                        BinOp::Sub => ArithOp::Sub,
                        BinOp::Mul => ArithOp::Mul,
                        _ => ArithOp::Div,
                    };
                    Ok(typed(
                        TKind::Arith(arith, Box::new(lhs), Box::new(rhs)),
                        Ty::Fx,
                    ))
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    expect(&lhs, Ty::Fx, &context, schema)?;
                    expect(&rhs, Ty::Fx, &context, schema)?;
                    let cmp = match op {
                        BinOp::Lt => CmpOp::Lt,
                        BinOp::Le => CmpOp::Le,
                        BinOp::Gt => CmpOp::Gt,
                        _ => CmpOp::Ge,
                    };
                    Ok(typed(
                        TKind::Cmp(cmp, Ty::Fx, Box::new(lhs), Box::new(rhs)),
                        Ty::Bool,
                    ))
                }
                BinOp::Eq | BinOp::Ne => {
                    if lhs.ty != rhs.ty {
                        return Err(type_error(
                            format!(
                                "{context} cannot compare {} with {}",
                                schema.ty_name(lhs.ty),
                                schema.ty_name(rhs.ty)
                            ),
                            span,
                        ));
                    }
                    let cmp = if *op == BinOp::Eq {
                        CmpOp::Eq
                    } else {
                        CmpOp::Ne
                    };
                    let operand = lhs.ty;
                    Ok(typed(
                        TKind::Cmp(cmp, operand, Box::new(lhs), Box::new(rhs)),
                        Ty::Bool,
                    ))
                }
                BinOp::And | BinOp::Or => {
                    expect(&lhs, Ty::Bool, &context, schema)?;
                    expect(&rhs, Ty::Bool, &context, schema)?;
                    let (l, r) = (Box::new(lhs), Box::new(rhs));
                    let kind = if *op == BinOp::And {
                        TKind::And(l, r)
                    } else {
                        TKind::Or(l, r)
                    };
                    Ok(typed(kind, Ty::Bool))
                }
            }
        }
    }
}
