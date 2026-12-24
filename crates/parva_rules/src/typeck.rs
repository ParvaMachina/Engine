//! Type checker: resolves paths against a [`Schema`] and rejects ill-typed
//! expressions before anything is evaluated. Every error carries the position
//! of the offending operand.

use parva_det::Fx;

use crate::ast::{BinOp, Expr, ExprKind, Segment, Span, UnOp};
use crate::schema::{ColumnRef, Schema, Ty};
use crate::temporal::ClockField;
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
    /// The smaller operand (`min(a, b)`).
    Min,
    /// The larger operand (`max(a, b)`).
    Max,
}

/// One-argument number functions of the typed tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathFn {
    /// `abs(x)`: absolute value, saturating.
    Abs,
    /// `floor(x)`: the largest whole number not above `x`.
    Floor,
    /// `ceil(x)`: the smallest whole number not below `x`.
    Ceil,
    /// `round(x)`: nearest whole number, ties toward positive infinity.
    Round,
    /// `sqrt(x)`: square root, zero for negative values.
    Sqrt,
}

impl MathFn {
    /// Source spelling of the function.
    pub fn name(self) -> &'static str {
        match self {
            MathFn::Abs => "abs",
            MathFn::Floor => "floor",
            MathFn::Ceil => "ceil",
            MathFn::Round => "round",
            MathFn::Sqrt => "sqrt",
        }
    }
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
    /// Number function of one argument.
    Math(MathFn, Box<TExpr>),
    /// `if(condition, then, otherwise)`: only the chosen branch is evaluated.
    If(Box<TExpr>, Box<TExpr>, Box<TExpr>),
    /// `tick()`, `year()`, `month()` or `day()`.
    Clock(ClockField),
    /// `had_event("id", days)` for the row bound to the primary scope.
    HadEvent {
        /// The event id as written.
        id: String,
        /// Table of the primary scope (scope 0), whose row the history is asked about.
        table: &'static str,
        /// Number expression for the window in days.
        days: Box<TExpr>,
    },
}

/// Names of the built-in functions, sorted, for "available: ..." messages.
const FUNCTIONS: [&str; 14] = [
    "abs",
    "ceil",
    "clamp",
    "day",
    "floor",
    "had_event",
    "if",
    "max",
    "min",
    "month",
    "round",
    "sqrt",
    "tick",
    "year",
];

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

fn syntax_error(message: String, span: Span) -> Error {
    Error::new(ErrorKind::Syntax, message, span)
}

fn check_arity(name: &Segment, args: &[Expr], arity: usize, span: Span) -> Result<(), Error> {
    if args.len() == arity {
        return Ok(());
    }
    let plural = if arity == 1 { "argument" } else { "arguments" };
    Err(syntax_error(
        format!(
            "`{}` takes {arity} {plural}, found {}",
            name.name,
            args.len()
        ),
        span,
    ))
}

/// Checks argument `index` (zero-based) as an `Fx`.
fn number_arg(
    name: &Segment,
    args: &[Expr],
    index: usize,
    schema: &Schema,
) -> Result<TExpr, Error> {
    let arg = check(&args[index], schema)?;
    let context = format!("argument {} of `{}`", index + 1, name.name);
    expect(&arg, Ty::Fx, &context, schema)?;
    Ok(arg)
}

fn check_call(name: &Segment, args: &[Expr], span: Span, schema: &Schema) -> Result<TExpr, Error> {
    let typed = |kind, ty| TExpr { kind, ty, span };
    match name.name.as_str() {
        "min" | "max" => {
            check_arity(name, args, 2, span)?;
            let lhs = number_arg(name, args, 0, schema)?;
            let rhs = number_arg(name, args, 1, schema)?;
            let op = if name.name == "min" {
                ArithOp::Min
            } else {
                ArithOp::Max
            };
            Ok(typed(
                TKind::Arith(op, Box::new(lhs), Box::new(rhs)),
                Ty::Fx,
            ))
        }
        "clamp" => {
            check_arity(name, args, 3, span)?;
            let value = number_arg(name, args, 0, schema)?;
            let low = number_arg(name, args, 1, schema)?;
            let high = number_arg(name, args, 2, schema)?;
            // `clamp(x, lo, hi)` is `min(max(x, lo), hi)`: with `lo > hi` the upper bound wins.
            // The inner `max` covers only its own operands, so an explanation never shows
            // the text of the whole call twice with two different values.
            let inner_span = value.span.to(low.span);
            let floor = TExpr {
                kind: TKind::Arith(ArithOp::Max, Box::new(value), Box::new(low)),
                ty: Ty::Fx,
                span: inner_span,
            };
            Ok(typed(
                TKind::Arith(ArithOp::Min, Box::new(floor), Box::new(high)),
                Ty::Fx,
            ))
        }
        "abs" | "floor" | "ceil" | "round" | "sqrt" => {
            check_arity(name, args, 1, span)?;
            let operand = number_arg(name, args, 0, schema)?;
            let function = match name.name.as_str() {
                "abs" => MathFn::Abs,
                "floor" => MathFn::Floor,
                "ceil" => MathFn::Ceil,
                "round" => MathFn::Round,
                _ => MathFn::Sqrt,
            };
            Ok(typed(TKind::Math(function, Box::new(operand)), Ty::Fx))
        }
        "if" => {
            check_arity(name, args, 3, span)?;
            let condition = check(&args[0], schema)?;
            expect(&condition, Ty::Bool, "the condition of `if`", schema)?;
            let then = check(&args[1], schema)?;
            let otherwise = check(&args[2], schema)?;
            if then.ty != otherwise.ty {
                return Err(type_error(
                    format!(
                        "the branches of `if` must have the same type, found {} and {}",
                        schema.ty_name(then.ty),
                        schema.ty_name(otherwise.ty)
                    ),
                    otherwise.span,
                ));
            }
            let ty = then.ty;
            Ok(typed(
                TKind::If(Box::new(condition), Box::new(then), Box::new(otherwise)),
                ty,
            ))
        }
        "tick" | "year" | "month" | "day" => {
            check_arity(name, args, 0, span)?;
            let field = match name.name.as_str() {
                "tick" => ClockField::Tick,
                "year" => ClockField::Year,
                "month" => ClockField::Month,
                _ => ClockField::Day,
            };
            Ok(typed(TKind::Clock(field), Ty::Fx))
        }
        "had_event" => {
            check_arity(name, args, 2, span)?;
            let ExprKind::Str(id) = &args[0].kind else {
                return Err(type_error(
                    "argument 1 of `had_event` must be an event id in quotes".to_string(),
                    args[0].span,
                ));
            };
            let Some(table) = schema
                .scope_table(0)
                .and_then(|table| schema.table(table))
                .map(|meta| meta.name)
            else {
                return Err(type_error(
                    "`had_event` needs a primary scope, but the schema declares none".to_string(),
                    name.span,
                ));
            };
            let days = number_arg(name, args, 1, schema)?;
            Ok(typed(
                TKind::HadEvent {
                    id: id.clone(),
                    table,
                    days: Box::new(days),
                },
                Ty::Bool,
            ))
        }
        other => Err(syntax_error(
            format!(
                "unknown function `{other}`; available: {}",
                FUNCTIONS.join(", ")
            ),
            name.span,
        )),
    }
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
        ExprKind::Str(_) => Err(type_error(
            "a string literal is only allowed as the event id of `had_event`".to_string(),
            span,
        )),
        ExprKind::Call { name, args } => check_call(name, args, span, schema),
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
