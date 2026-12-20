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
//! primary := number | string | "true" | "false" | "(" or ")" | call | path
//! call    := ident "(" (or ("," or)*)? ")"
//! path    := ident ("." ident)*
//! ```
//!
//! A string literal is `"..."` without escapes (it holds no quote and no
//! control character); it is only meaningful as an event id argument.
//!
//! The parser only knows syntax; whether a path names a scope, a relation or a
//! column, and whether a call names a function with those arguments, is the
//! type checker's business.

use parva_det::Fx;
use parva_det::fx::SCALE;

use crate::ast::{BinOp, Expr, ExprKind, Segment, Span, UnOp};
use crate::limits::{
    MAX_CALL_ARGS, MAX_NESTING, MAX_PATH_SEGMENTS, MAX_SOURCE_LEN, MAX_STRING_LEN, MAX_TREE_DEPTH,
};
use crate::{Error, ErrorKind};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Fx),
    Str(String),
    Ident(String),
    True,
    False,
    And,
    Or,
    Not,
    Dot,
    Comma,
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
            Tok::Str(_) => "a string".to_string(),
            Tok::Ident(name) => format!("identifier `{name}`"),
            Tok::True => "`true`".to_string(),
            Tok::False => "`false`".to_string(),
            Tok::And => "`and`".to_string(),
            Tok::Or => "`or`".to_string(),
            Tok::Not => "`not`".to_string(),
            Tok::Dot => "`.`".to_string(),
            Tok::Comma => "`,`".to_string(),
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

fn lex_error(message: impl Into<String>, span: Span) -> Error {
    Error::new(ErrorKind::Lex, message, span)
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
            return Err(lex_error(
                "expected digits after the decimal point",
                Span {
                    start,
                    end: frac_start,
                },
            ));
        }
        if j - frac_start > 4 {
            return Err(lex_error(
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
        return Err(lex_error(
            "invalid number literal",
            Span { start, end: i + 1 },
        ));
    }
    let too_large = || lex_error("number is too large", Span { start, end: i });
    let whole: i64 = src[start..whole_end].parse().map_err(|_| too_large())?;
    let raw = whole
        .checked_mul(SCALE)
        .and_then(|scaled| scaled.checked_add(frac_raw))
        .ok_or_else(too_large)?;
    Ok((Fx::from_raw(raw), i))
}

/// Reads the string literal that opens at `start` (the quote); returns its
/// text and the offset just past the closing quote.
fn lex_string(src: &str, start: usize) -> Result<(String, usize), Error> {
    let body = start + 1;
    let mut end = body;
    for ch in src[body..].chars() {
        if ch == '"' {
            let text = &src[body..end];
            if text.len() > MAX_STRING_LEN {
                return Err(Error::new(
                    ErrorKind::Limit,
                    format!("a string literal is longer than {MAX_STRING_LEN} bytes"),
                    Span {
                        start,
                        end: end + 1,
                    },
                ));
            }
            return Ok((text.to_string(), end + 1));
        }
        if ch.is_control() {
            return Err(lex_error(
                "a string literal holds no control characters or line breaks",
                Span {
                    start,
                    end: end + ch.len_utf8(),
                },
            ));
        }
        end += ch.len_utf8();
    }
    Err(lex_error(
        "unterminated string literal",
        Span {
            start,
            end: src.len(),
        },
    ))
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
            b',' => (Tok::Comma, 1),
            b'"' => {
                let (text, end) = lex_string(src, i)?;
                tokens.push(Token {
                    tok: Tok::Str(text),
                    span: Span { start, end },
                });
                i = end;
                continue;
            }
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'+' => (Tok::Plus, 1),
            b'-' => (Tok::Minus, 1),
            b'*' => (Tok::Star, 1),
            b'/' => (Tok::Slash, 1),
            b'=' if two(b'=') => (Tok::EqEq, 2),
            b'=' => {
                return Err(lex_error(
                    "unexpected `=`; equality is written `==`",
                    Span {
                        start,
                        end: start + 1,
                    },
                ));
            }
            b'!' if two(b'=') => (Tok::Ne, 2),
            b'!' => {
                return Err(lex_error(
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
                return Err(lex_error(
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
                ErrorKind::Limit,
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
            ErrorKind::Syntax,
            format!("unexpected {}, expected {expected}", token.tok.describe()),
            token.span,
        )
    }

    fn node(kind: ExprKind, span: Span, height: usize) -> Result<Expr, Error> {
        if height > MAX_TREE_DEPTH {
            return Err(Error::new(
                ErrorKind::Limit,
                format!("expression tree is taller than {MAX_TREE_DEPTH} levels"),
                span,
            ));
        }
        Ok(Expr { kind, span, height })
    }

    fn binary(op: BinOp, lhs: Expr, rhs: Expr) -> Result<Expr, Error> {
        let span = lhs.span.to(rhs.span);
        let height = lhs.height.max(rhs.height) + 1;
        Self::node(
            ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
            span,
            height,
        )
    }

    fn unary(op: UnOp, start: Span, inner: Expr) -> Result<Expr, Error> {
        let span = start.to(inner.span);
        let height = inner.height + 1;
        Self::node(ExprKind::Unary(op, Box::new(inner)), span, height)
    }

    fn parse_or(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_and()?;
        while self.peek().tok == Tok::Or {
            self.advance();
            let rhs = self.parse_and()?;
            lhs = Self::binary(BinOp::Or, lhs, rhs)?;
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, Error> {
        let mut lhs = self.parse_not()?;
        while self.peek().tok == Tok::And {
            self.advance();
            let rhs = self.parse_not()?;
            lhs = Self::binary(BinOp::And, lhs, rhs)?;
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
        Self::unary(UnOp::Not, start, inner)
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
                ErrorKind::Syntax,
                "comparison operators cannot be chained; combine them with `and`",
                self.peek().span,
            ));
        }
        Self::binary(op, lhs, rhs)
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
            lhs = Self::binary(op, lhs, rhs)?;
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
            lhs = Self::binary(op, lhs, rhs)?;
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
        Self::unary(UnOp::Neg, start, inner)
    }

    fn parse_path(&mut self, first: String, first_span: Span) -> Result<Expr, Error> {
        let mut segments = vec![Segment {
            name: first,
            span: first_span,
        }];
        let mut span = first_span;
        while self.peek().tok == Tok::Dot {
            self.advance();
            let token = self.peek().clone();
            let Tok::Ident(name) = token.tok else {
                return Err(self.unexpected("a field name"));
            };
            self.advance();
            if segments.len() >= MAX_PATH_SEGMENTS {
                return Err(Error::new(
                    ErrorKind::Limit,
                    format!("a path has at most {MAX_PATH_SEGMENTS} segments"),
                    token.span,
                ));
            }
            span = span.to(token.span);
            segments.push(Segment {
                name,
                span: token.span,
            });
        }
        Self::node(ExprKind::Path(segments), span, 1)
    }

    fn parse_call(&mut self, name: String, name_span: Span) -> Result<Expr, Error> {
        self.advance(); // `(`
        self.enter()?;
        let mut args: Vec<Expr> = Vec::new();
        if self.peek().tok != Tok::RParen {
            loop {
                if args.len() >= MAX_CALL_ARGS {
                    return Err(Error::new(
                        ErrorKind::Limit,
                        format!("a call takes at most {MAX_CALL_ARGS} arguments"),
                        self.peek().span,
                    ));
                }
                args.push(self.parse_or()?);
                if self.peek().tok == Tok::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.leave();
        if self.peek().tok != Tok::RParen {
            return Err(self.unexpected("`,` or `)`"));
        }
        let close = self.advance().span;
        let height = args.iter().map(|arg| arg.height).max().unwrap_or(0) + 1;
        Self::node(
            ExprKind::Call {
                name: Segment {
                    name,
                    span: name_span,
                },
                args,
            },
            name_span.to(close),
            height,
        )
    }

    fn parse_primary(&mut self) -> Result<Expr, Error> {
        let token = self.peek().clone();
        match token.tok {
            Tok::Num(value) => {
                self.advance();
                Self::node(ExprKind::Num(value), token.span, 1)
            }
            Tok::True | Tok::False => {
                self.advance();
                Self::node(ExprKind::Bool(token.tok == Tok::True), token.span, 1)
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
            Tok::Str(text) => {
                self.advance();
                Self::node(ExprKind::Str(text), token.span, 1)
            }
            Tok::Ident(first) => {
                self.advance();
                if self.peek().tok == Tok::LParen {
                    self.parse_call(first, token.span)
                } else {
                    self.parse_path(first, token.span)
                }
            }
            _ => Err(self.unexpected("an expression")),
        }
    }
}

/// Parses `source` into an untyped syntax tree.
///
/// # Errors
///
/// Returns the first limit, lexical or syntax error with its position.
pub fn parse(source: &str) -> Result<Expr, Error> {
    if source.len() > MAX_SOURCE_LEN {
        let mut start = MAX_SOURCE_LEN;
        while !source.is_char_boundary(start) {
            start -= 1;
        }
        return Err(Error::new(
            ErrorKind::Limit,
            format!("expression is longer than {MAX_SOURCE_LEN} bytes"),
            Span {
                start,
                end: source.len(),
            },
        ));
    }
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
        assert_eq!(expr.height, 3);
    }

    #[test]
    fn paths_keep_every_segment() {
        let expr = parse("province.owner.stability").unwrap();
        let ExprKind::Path(segments) = expr.kind else {
            panic!("expected a path");
        };
        let names: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["province", "owner", "stability"]);
        assert_eq!(segments[1].span, Span { start: 9, end: 14 });
    }

    #[test]
    fn calls_keep_names_arguments_and_spans() {
        let expr = parse("min(1, a.b + 2)").unwrap();
        let ExprKind::Call { name, args } = &expr.kind else {
            panic!("expected a call");
        };
        assert_eq!(name.name, "min");
        assert_eq!(name.span, Span { start: 0, end: 3 });
        assert_eq!(args.len(), 2);
        assert_eq!(args[1].span, Span { start: 7, end: 14 });
        assert_eq!(expr.span, Span { start: 0, end: 15 });
        // The call is one level above its tallest argument.
        assert_eq!(expr.height, 3);

        let expr = parse("tick()").unwrap();
        assert!(matches!(&expr.kind, ExprKind::Call { args, .. } if args.is_empty()));
        assert_eq!(expr.height, 1);
        // A call binds tighter than any operator.
        let expr = parse("-abs(1) * 2").unwrap();
        assert!(matches!(expr.kind, ExprKind::Binary(BinOp::Mul, _, _)));
        assert!(parse("min(1,)").is_err());
        assert!(parse("min(1 2)").is_err());
        assert!(parse("min(1, 2").is_err());
    }

    #[test]
    fn string_literals_are_plain_text() {
        let expr = parse("\"base:plague\"").unwrap();
        assert_eq!(expr.kind, ExprKind::Str("base:plague".to_string()));
        assert_eq!(expr.span, Span { start: 0, end: 13 });
        // No escapes: a backslash is just a character.
        let expr = parse("\"a\\b\"").unwrap();
        assert_eq!(expr.kind, ExprKind::Str("a\\b".to_string()));
        assert_eq!(parse("\"\"").unwrap().kind, ExprKind::Str(String::new()));
        // Multibyte text keeps its byte positions.
        let expr = parse("\"é\"").unwrap();
        assert_eq!(expr.span, Span { start: 0, end: 4 });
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

    #[test]
    fn long_left_leaning_chains_hit_the_tree_ceiling() {
        // 400 terms fit in 1024 bytes but build a tree taller than the ceiling.
        let chain = vec!["1"; 400].join("+");
        assert!(chain.len() <= MAX_SOURCE_LEN);
        let error = parse(&chain).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Limit);
    }
}
