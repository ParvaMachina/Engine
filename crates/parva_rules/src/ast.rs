//! Untyped syntax tree produced by the parser.

use parva_det::Fx;

/// Half-open byte range into the source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

/// Binary operators of the surface syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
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
    /// `and`
    And,
    /// `or`
    Or,
}

impl BinOp {
    /// Source spelling of the operator.
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
        }
    }
}

/// Unary operators of the surface syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    /// Arithmetic negation `-`.
    Neg,
    /// Logical `not`.
    Not,
}

/// One identifier of a path, with its position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The identifier as written.
    pub name: String,
    /// Where it sits in the source.
    pub span: Span,
}

/// Untyped syntax tree node.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    /// What the node is.
    pub kind: ExprKind,
    /// Source range, parentheses included.
    pub span: Span,
    /// Height of the tree rooted here (a leaf has height 1).
    pub height: usize,
}

/// Shape of an [`Expr`].
#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// Number literal.
    Num(Fx),
    /// `true` / `false`.
    Bool(bool),
    /// String literal; only the event id of `had_event` accepts one.
    Str(String),
    /// `scope`, `scope.relation.column`: names are resolved by the type checker.
    Path(Vec<Segment>),
    /// `name(arg, ...)`: a call of a built-in function; the type checker resolves the name.
    Call {
        /// The function name, with its position.
        name: Segment,
        /// The arguments, in order.
        args: Vec<Expr>,
    },
    /// Unary operation.
    Unary(UnOp, Box<Expr>),
    /// Binary operation.
    Binary(BinOp, Box<Expr>, Box<Expr>),
}
