//! Lexer and recursive-descent parser.
//!
//! Grammar (lowest to highest precedence):
//!
//! ```text
//! or      := and ("or" and)*
//! and     := not ("and" not)*
//! not     := "not" not | cmp
//! cmp     := add (("==" | "!=" | "<" | "<=" | ">" | ">=") add)?   -- not chainable
//! add     := mul (("+" | "-") mul)*
//! mul     := unary (("*" | "/") unary)*
//! unary   := "-" unary | primary
//! primary := number | "true" | "false" | "(" or ")" | ident "." ident
//! ```

use parva_det::Fx;
use parva_det::fx::SCALE;

use crate::{Error, MAX_NESTING, Span};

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

/// Untyped syntax tree node.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    /// What the node is.
    pub kind: ExprKind,
    /// Source range, parentheses included.
    pub span: Span,
}

/// Shape of an [`Expr`].
#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// Number literal.
    Num(Fx),
    /// `true` / `false`.
    Bool(bool),
    /// `scope.name`; the scope is validated by the type checker.
    Field {
        /// Scope identifier as written.
        scope: String,
        /// Where the scope identifier sits.
        scope_span: Span,
        /// Field identifier as written.
        name: String,
    },
    /// Unary operation.
    Unary(UnOp, Box<Expr>),
    /// Binary operation.
    Binary(BinOp, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Fx),
    Ident(String),
    True,
    False,
    And,
    Or,
    Not,
    Dot,
    LParen,
    RParen,
    Plus,
    Minus,
    Star,
    Slash,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Eof,
}

impl Tok {
    fn describe(&self) -> String {
        match self {
            Tok::Num(_) => "a number".to_string(),
            Tok::Ident(name) => format!("identifier `{name}`"),
            Tok::True => "`true`".to_string(),
            Tok::False => "`false`".to_string(),
            Tok::And => "`and`".to_string(),
            Tok::Or => "`or`".to_string(),
            Tok::Not => "`not`".to_string(),
            Tok::Dot => "`.`".to_string(),
            Tok::LParen => "`(`".to_string(),
            Tok::RParen => "`)`".to_string(),
            Tok::Plus => "`+`".to_string(),
            Tok::Minus => "`-`".to_string(),
            Tok::Star => "`*`".to_string(),
            Tok::Slash => "`/`".to_string(),
            Tok::EqEq => "`==`".to_string(),
            Tok::Ne => "`!=`".to_string(),
            Tok::Lt => "`<`".to_string(),
            Tok::Le => "`<=`".to_string(),
            Tok::Gt => "`>`".to_string(),
            Tok::Ge => "`>=`".to_string(),
            Tok::Eof => "end of expression".to_string(),
        }
    }
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    span: Span,
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn lex_number(src: &str, start: usize) -> Result<(Fx, usize), Error> {
    let bytes = src.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let whole_end = i;
    let mut frac_raw: i64 = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == frac_start {
            return Err(Error::new(
                "expected digits after the decimal point",
                Span {
                    start,
                    end: frac_start,
                },
            ));
        }
        let digits = j - frac_start;
        if digits > 4 {
            return Err(Error::new(
                "a number has at most 4 decimal places",
                Span { start, end: j },
            ));
        }
        let mut scale = SCALE;
        for byte in &bytes[frac_start..j] {
            scale /= 10;
            frac_raw += i64::from(byte - b'0') * scale;
        }
        i = j;
    }
    if i < bytes.len() && is_ident_start(bytes[i]) {
        return Err(Error::new(
            "invalid number literal",
            Span { start, end: i + 1 },
        ));
    }
    let too_large = || Error::new("number is too large", Span { start, end: i });
    let whole: i64 = src[start..whole_end].parse().map_err(|_| too_large())?;
    let raw = whole
        .checked_mul(SCALE)
        .and_then(|scaled| scaled.checked_add(frac_raw))
        .ok_or_else(too_large)?;
    Ok((Fx::from_raw(raw), i))
}

fn lex(src: &str) -> Result<Vec<Token>, Error> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let two = |next: u8| bytes.get(i + 1) == Some(&next);
        let (tok, len) = match byte {
            b'0'..=b'9' => {
                let (value, end) = lex_number(src, i)?;
                tokens.push(Token {
                    tok: Tok::Num(value),
                    span: Span { start, end },
                });
                i = end;
                continue;
            }
            b'.' => (Tok::Dot, 1),
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'+' => (Tok::Plus, 1),
            b'-' => (Tok::Minus, 1),
            b'*' => (Tok::Star, 1),
            b'/' => (Tok::Slash, 1),
            b'=' if two(b'=') => (Tok::EqEq, 2),
            b'=' => {
                return Err(Error::new(
                    "unexpected `=`; equality is written `==`",
                    Span {
                        start,
                        end: start + 1,
                    },
                ));
            }
            b'!' if two(b'=') => (Tok::Ne, 2),
            b'!' => {
                return Err(Error::new(
                    "unexpected `!`; negation is written `not`",
                    Span {
                        start,
                        end: start + 1,
                    },
                ));
            }
            b'<' if two(b'=') => (Tok::Le, 2),
            b'<' => (Tok::Lt, 1),
            b'>' if two(b'=') => (Tok::Ge, 2),
            b'>' => (Tok::Gt, 1),
            b if is_ident_start(b) => {
                let mut end = i;
                while end < bytes.len() && is_ident_part(bytes[end]) {
                    end += 1;
                }
                let tok = match &src[start..end] {
                    "and" => Tok::And,
                    "or" => Tok::Or,
                    "not" => Tok::Not,
                    "true" => Tok::True,
                    "false" => Tok::False,
                    word => Tok::Ident(word.to_string()),
                };
                tokens.push(Token {
                    tok,
                    span: Span { start, end },
                });
                i = end;
                continue;
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                return Err(Error::new(
                    format!("unexpected character `{ch}`"),
                    Span {
                        start,
                        end: start + ch.len_utf8(),
                    },
                ));
            }
        };
        tokens.push(Token {
            tok,
            span: Span {
                start,
                end: start + len,
            },
        });
        i += len;
    }
    tokens.push(Token {
        tok: Tok::Eof,
        span: Span {
            start: src.len(),
            end: src.len(),
        },
    });
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        // The token list always ends with `Eof` and `advance` never moves past it.
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Token {
        let token = self.peek().clone();
        if token.tok != Tok::Eof {
            self.pos += 1;
        }
        token
    }

    fn enter(&mut self) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(Error::new(
                format!("expression is nested deeper than {MAX_NESTING} levels"),
                self.peek().span,
            ));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn unexpected(&self, expected: &str) -> Error {
        let token = self.peek();
        Error::new(
            format!("unexpected {}, expected {expected}", token.tok.describe()),
            token.span,
        )
    }

    fn binary(op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
        let span = lhs.span.to(rhs.span);
        Expr {
            kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
            span,
        }
    }

    fn parse_or(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_and()?;
        while self.peek().tok == Tok::Or {
            self.advance();
            let rhs = self.parse_and()?;
            lhs = Self::binary(BinOp::Or, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_not()?;
        while self.peek().tok == Tok::And {
            self.advance();
            let rhs = self.parse_not()?;
            lhs = Self::binary(BinOp::And, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_not(&mut self) -> Result<Expr, Error> {
        if self.peek().tok != Tok::Not {
            return self.parse_cmp();
        }
        let start = self.advance().span;
        self.enter()?;
        let inner = self.parse_not()?;
        self.leave();
        let span = start.to(inner.span);
        Ok(Expr {
            kind: ExprKind::Unary(UnOp::Not, Box::new(inner)),
            span,
        })
    }

    fn cmp_op(tok: &Tok) -> Option<BinOp> {
        match tok {
            Tok::EqEq => Some(BinOp::Eq),
            Tok::Ne => Some(BinOp::Ne),
            Tok::Lt => Some(BinOp::Lt),
            Tok::Le => Some(BinOp::Le),
            Tok::Gt => Some(BinOp::Gt),
            Tok::Ge => Some(BinOp::Ge),
            _ => None,
        }
    }

    fn parse_cmp(&mut self) -> Result<Expr, Error> {
        let lhs = self.parse_add()?;
        let Some(op) = Self::cmp_op(&self.peek().tok) else {
            return Ok(lhs);
        };
        self.advance();
        let rhs = self.parse_add()?;
        if Self::cmp_op(&self.peek().tok).is_some() {
            return Err(Error::new(
                "comparison operators cannot be chained; combine them with `and`",
                self.peek().span,
            ));
        }
        Ok(Self::binary(op, lhs, rhs))
    }

    fn parse_add(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek().tok {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.parse_mul()?;
            lhs = Self::binary(op, lhs, rhs);
        }
    }

    fn parse_mul(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek().tok {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.parse_unary()?;
            lhs = Self::binary(op, lhs, rhs);
        }
    }

    fn parse_unary(&mut self) -> Result<Expr, Error> {
        if self.peek().tok != Tok::Minus {
            return self.parse_primary();
        }
        let start = self.advance().span;
        self.enter()?;
        let inner = self.parse_unary()?;
        self.leave();
        let span = start.to(inner.span);
        Ok(Expr {
            kind: ExprKind::Unary(UnOp::Neg, Box::new(inner)),
            span,
        })
    }

    fn parse_primary(&mut self) -> Result<Expr, Error> {
        let token = self.peek().clone();
        match token.tok {
            Tok::Num(value) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Num(value),
                    span: token.span,
                })
            }
            Tok::True | Tok::False => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Bool(token.tok == Tok::True),
                    span: token.span,
                })
            }
            Tok::LParen => {
                self.advance();
                self.enter()?;
                let mut inner = self.parse_or()?;
                self.leave();
                if self.peek().tok != Tok::RParen {
                    return Err(self.unexpected("`)`"));
                }
                let close = self.advance().span;
                inner.span = token.span.to(close);
                Ok(inner)
            }
            Tok::Ident(scope) => {
                self.advance();
                if self.peek().tok != Tok::Dot {
                    return Err(Error::new(
                        format!(
                            "bare identifier `{scope}`; fields are written `actor.<field>` or `target.<field>`"
                        ),
                        token.span,
                    ));
                }
                self.advance();
                let name_token = self.peek().clone();
                let Tok::Ident(name) = name_token.tok else {
                    return Err(self.unexpected("a field name"));
                };
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Field {
                        scope,
                        scope_span: token.span,
                        name,
                    },
                    span: token.span.to(name_token.span),
                })
            }
            _ => Err(self.unexpected("an expression")),
        }
    }
}

/// Parses `source` into an untyped syntax tree.
///
/// # Errors
///
/// Returns the first lexical or syntax error with its position.
pub fn parse(source: &str) -> Result<Expr, Error> {
    let tokens = lex(source)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_or()?;
    if parser.peek().tok != Tok::Eof {
        return Err(parser.unexpected("end of expression"));
    }
    Ok(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_exact_fixed_point() {
        let expr = parse("12.3401").unwrap();
        assert_eq!(expr.kind, ExprKind::Num(Fx::from_raw(123_401)));
        let expr = parse("0.05").unwrap();
        assert_eq!(expr.kind, ExprKind::Num(Fx::from_raw(500)));
    }

    #[test]
    fn precedence_and_spans() {
        let expr = parse("1 + 2 * 3").unwrap();
        let ExprKind::Binary(BinOp::Add, _, rhs) = expr.kind else {
            panic!("expected addition at the root");
        };
        assert!(matches!(rhs.kind, ExprKind::Binary(BinOp::Mul, _, _)));
        assert_eq!(expr.span, Span { start: 0, end: 9 });
    }

    #[test]
    fn rejects_bad_numbers() {
        assert!(parse("1.").is_err());
        assert!(parse("1.23456").is_err());
        assert!(parse("5x").is_err());
        assert!(parse("99999999999999999999").is_err());
        assert!(parse("922337203685478").is_err());
    }

    #[test]
    fn deep_nesting_is_rejected_not_overflowed() {
        let deep = format!("{}1{}", "(".repeat(10_000), ")".repeat(10_000));
        assert!(parse(&deep).is_err());
        let nots = format!("{}true", "not ".repeat(10_000));
        assert!(parse(&nots).is_err());
    }
}
