//! Type checker: resolves fields against a [`Schema`] and rejects ill-typed
//! expressions before anything is evaluated.

use core::fmt;

use parva_det::Fx;

use crate::parser::{BinOp, Expr, ExprKind, UnOp};
use crate::{Error, Span};

/// The two value types of the language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ty {
    /// Decimal fixed-point number.
    Fx,
    /// Boolean.
    Bool,
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Ty::Fx => "Fx",
            Ty::Bool => "Bool",
        })
    }
}

/// The two entities an expression can read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// The entity the rule is evaluated for.
    Actor,
    /// The entity the rule is evaluated against.
    Target,
}

impl Scope {
    /// Name as written in source.
    pub fn name(self) -> &'static str {
        match self {
            Scope::Actor => "actor",
            Scope::Target => "target",
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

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

/// Field layout of both scopes: name and type per slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    actor: Vec<(String, Ty)>,
    target: Vec<(String, Ty)>,
}

impl Schema {
    /// Builds a schema; slot numbers are the positions in the given lists.
    pub fn new(actor: &[(&str, Ty)], target: &[(&str, Ty)]) -> Schema {
        let own = |fields: &[(&str, Ty)]| {
            fields
                .iter()
                .map(|(name, ty)| ((*name).to_string(), *ty))
                .collect()
        };
        Schema {
            actor: own(actor),
            target: own(target),
        }
    }

    /// The schema used by the CLI, the benchmark and the tests.
    pub fn sample() -> Schema {
        Schema::new(
            &[
                ("stability", Ty::Fx),
                ("wealth", Ty::Fx),
                ("age", Ty::Fx),
                ("is_ruler", Ty::Bool),
            ],
            &[
                ("stability", Ty::Fx),
                ("wealth", Ty::Fx),
                ("hostile", Ty::Bool),
            ],
        )
    }

    /// Fields of one scope in slot order.
    pub fn fields(&self, scope: Scope) -> &[(String, Ty)] {
        match scope {
            Scope::Actor => &self.actor,
            Scope::Target => &self.target,
        }
    }

    /// Slot and type of a field, if it exists.
    pub fn lookup(&self, scope: Scope, name: &str) -> Option<(usize, Ty)> {
        self.fields(scope)
            .iter()
            .position(|(field, _)| field == name)
            .map(|slot| (slot, self.fields(scope)[slot].1))
    }

    /// Name of a slot, if it exists.
    pub fn field_name(&self, scope: Scope, slot: usize) -> Option<&str> {
        self.fields(scope).get(slot).map(|(name, _)| name.as_str())
    }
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
    /// Resolved field read.
    Field {
        /// Scope read from.
        scope: Scope,
        /// Slot in the scope's record.
        slot: usize,
    },
    /// Arithmetic negation of an `Fx`.
    Neg(Box<TExpr>),
    /// Logical negation of a `Bool`.
    Not(Box<TExpr>),
    /// `Fx` arithmetic.
    Arith(ArithOp, Box<TExpr>, Box<TExpr>),
    /// Comparison; the first `Ty` is the operand type.
    Cmp(CmpOp, Ty, Box<TExpr>, Box<TExpr>),
    /// Short-circuit conjunction.
    And(Box<TExpr>, Box<TExpr>),
    /// Short-circuit disjunction.
    Or(Box<TExpr>, Box<TExpr>),
}

fn expect(found: &TExpr, wanted: Ty, context: &str) -> Result<(), Error> {
    if found.ty == wanted {
        Ok(())
    } else {
        Err(Error::new(
            format!("{context} expects {wanted}, found {}", found.ty),
            found.span,
        ))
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
        ExprKind::Field {
            scope,
            scope_span,
            name,
        } => {
            let scope = match scope.as_str() {
                "actor" => Scope::Actor,
                "target" => Scope::Target,
                other => {
                    return Err(Error::new(
                        format!("unknown scope `{other}`; expected `actor` or `target`"),
                        *scope_span,
                    ));
                }
            };
            let Some((slot, ty)) = schema.lookup(scope, name) else {
                let known: Vec<&str> = schema
                    .fields(scope)
                    .iter()
                    .map(|(field, _)| field.as_str())
                    .collect();
                return Err(Error::new(
                    format!(
                        "unknown field `{scope}.{name}`; available: {}",
                        known.join(", ")
                    ),
                    span,
                ));
            };
            Ok(typed(TKind::Field { scope, slot }, ty))
        }
        ExprKind::Unary(op, inner) => {
            let inner = check(inner, schema)?;
            match op {
                UnOp::Neg => {
                    expect(&inner, Ty::Fx, "unary `-`")?;
                    Ok(typed(TKind::Neg(Box::new(inner)), Ty::Fx))
                }
                UnOp::Not => {
                    expect(&inner, Ty::Bool, "`not`")?;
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
                    expect(&lhs, Ty::Fx, &context)?;
                    expect(&rhs, Ty::Fx, &context)?;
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
                    expect(&lhs, Ty::Fx, &context)?;
                    expect(&rhs, Ty::Fx, &context)?;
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
                        return Err(Error::new(
                            format!("{context} cannot compare {} with {}", lhs.ty, rhs.ty),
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
                    expect(&lhs, Ty::Bool, &context)?;
                    expect(&rhs, Ty::Bool, &context)?;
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
