//! Evaluator and the runtime data it reads.
//!
//! Evaluation is a recursive walk over the arena IR with `and` / `or`
//! short-circuiting. The language is total: `Fx` arithmetic saturates, division
//! by zero is defined, there are no loops, so evaluation terminates and never
//! panics. A record shorter than the schema reads as zero / `false`.

use core::fmt;

use parva_det::Fx;

use crate::ir::{Node, NodeId, Program};
use crate::typeck::{ArithOp, CmpOp, Schema, Scope, Ty};

/// A runtime value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    /// Fixed-point number.
    Fx(Fx),
    /// Boolean.
    Bool(bool),
}

impl Value {
    /// The number, or zero for a boolean (unreachable for well-typed programs).
    pub fn fx(self) -> Fx {
        match self {
            Value::Fx(value) => value,
            Value::Bool(_) => Fx::ZERO,
        }
    }

    /// The boolean, or `false` for a number (unreachable for well-typed programs).
    pub fn bool(self) -> bool {
        match self {
            Value::Bool(value) => value,
            Value::Fx(_) => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Fx(value) => write!(f, "{value}"),
            Value::Bool(value) => write!(f, "{value}"),
        }
    }
}

/// Field values of one entity, indexed by schema slot. Booleans are stored as
/// `Fx` 0 / 1 so a record is one flat array.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    values: Vec<Fx>,
}

impl Record {
    /// All-zero record laid out for one scope of `schema`.
    pub fn zeroed(schema: &Schema, scope: Scope) -> Record {
        Record {
            values: vec![Fx::ZERO; schema.fields(scope).len()],
        }
    }

    /// Sets a number field by name.
    ///
    /// # Errors
    ///
    /// Fails if the field does not exist or is not an `Fx`.
    pub fn set_fx(
        &mut self,
        schema: &Schema,
        scope: Scope,
        name: &str,
        value: Fx,
    ) -> Result<(), String> {
        self.set(schema, scope, name, Ty::Fx, value)
    }

    /// Sets a boolean field by name.
    ///
    /// # Errors
    ///
    /// Fails if the field does not exist or is not a `Bool`.
    pub fn set_bool(
        &mut self,
        schema: &Schema,
        scope: Scope,
        name: &str,
        value: bool,
    ) -> Result<(), String> {
        let raw = if value { Fx::ONE } else { Fx::ZERO };
        self.set(schema, scope, name, Ty::Bool, raw)
    }

    fn set(
        &mut self,
        schema: &Schema,
        scope: Scope,
        name: &str,
        wanted: Ty,
        value: Fx,
    ) -> Result<(), String> {
        let Some((slot, ty)) = schema.lookup(scope, name) else {
            return Err(format!("unknown field `{scope}.{name}`"));
        };
        if ty != wanted {
            return Err(format!("field `{scope}.{name}` is {ty}, not {wanted}"));
        }
        match self.values.get_mut(slot) {
            Some(cell) => {
                *cell = value;
                Ok(())
            }
            None => Err(format!(
                "record is shorter than the schema: no slot for field `{scope}.{name}`"
            )),
        }
    }

    pub(crate) fn get(&self, slot: u32) -> Fx {
        self.values.get(slot as usize).copied().unwrap_or(Fx::ZERO)
    }
}

/// What a program reads while it runs.
#[derive(Clone, Copy, Debug)]
pub struct Ctx<'a> {
    /// The `actor` entity.
    pub actor: &'a Record,
    /// The `target` entity.
    pub target: &'a Record,
}

impl Ctx<'_> {
    pub(crate) fn record(&self, scope: Scope) -> &Record {
        match scope {
            Scope::Actor => self.actor,
            Scope::Target => self.target,
        }
    }
}

/// `Fx` arithmetic shared by folding, evaluation and explanation.
pub(crate) fn apply_arith(op: ArithOp, a: Fx, b: Fx) -> Fx {
    match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => a / b,
    }
}

/// Comparison shared by folding, evaluation and explanation.
pub(crate) fn compare<T: Ord>(op: CmpOp, a: T, b: T) -> bool {
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
    }
}

impl Program {
    /// Evaluates the program.
    pub fn eval(&self, ctx: &Ctx<'_>) -> Value {
        match self.ty {
            Ty::Fx => Value::Fx(self.eval_fx_node(self.root, ctx)),
            Ty::Bool => Value::Bool(self.eval_bool_node(self.root, ctx)),
        }
    }

    /// Evaluates a `Bool` program; returns `false` for an `Fx` program.
    pub fn eval_bool(&self, ctx: &Ctx<'_>) -> bool {
        self.ty == Ty::Bool && self.eval_bool_node(self.root, ctx)
    }

    fn eval_fx_node(&self, id: NodeId, ctx: &Ctx<'_>) -> Fx {
        match self.nodes[id as usize] {
            Node::ConstFx(value) => value,
            Node::FieldFx(scope, slot) => ctx.record(scope).get(slot),
            Node::Neg(inner) => -self.eval_fx_node(inner, ctx),
            Node::Arith(op, lhs, rhs) => {
                apply_arith(op, self.eval_fx_node(lhs, ctx), self.eval_fx_node(rhs, ctx))
            }
            // Boolean nodes never appear where the type checker wants an `Fx`.
            _ => Fx::ZERO,
        }
    }

    fn eval_bool_node(&self, id: NodeId, ctx: &Ctx<'_>) -> bool {
        match self.nodes[id as usize] {
            Node::ConstBool(value) => value,
            Node::FieldBool(scope, slot) => ctx.record(scope).get(slot) != Fx::ZERO,
            Node::Not(inner) => !self.eval_bool_node(inner, ctx),
            Node::And(lhs, rhs) => self.eval_bool_node(lhs, ctx) && self.eval_bool_node(rhs, ctx),
            Node::Or(lhs, rhs) => self.eval_bool_node(lhs, ctx) || self.eval_bool_node(rhs, ctx),
            Node::CmpFx(op, lhs, rhs) => {
                compare(op, self.eval_fx_node(lhs, ctx), self.eval_fx_node(rhs, ctx))
            }
            Node::CmpBool(op, lhs, rhs) => compare(
                op,
                self.eval_bool_node(lhs, ctx),
                self.eval_bool_node(rhs, ctx),
            ),
            // Number nodes never appear where the type checker wants a `Bool`.
            _ => false,
        }
    }
}
