//! The rich-text tag language of translations.
//!
//! Translators style text with a small closed set of tags; the grammar lives here so that the
//! UI, the tools and `validate` read it the same way.
//!
//! ```text
//! [b]bold[/b]   [i]italic[/i]   [c=bad]-1[/c]   [link=concept.stability]stability[/link]
//! [icon=gold]   (a void tag: an inline icon, no closing tag)
//! \[  \]  \\    (a literal bracket or backslash)
//! ```
//!
//! * `b`, `i` take no argument; `c` takes a colour token, `link` a target, `icon` an icon name.
//!   Arguments are made of ASCII letters, digits and `_ . : -`.
//! * Tags must nest properly and every opened tag must be closed.
//! * A `[` starts a tag only when a lowercase letter or `/` follows; any other `[` (`[1]`) is
//!   plain text. An unknown tag name is an error.
//! * Placeable values are not markup. [`escape`] makes arbitrary text safe to splice into a
//!   markup string, and `Localization::format_markup` does it for every text parameter.
//!
//! [`parse`] is strict. [`parse_or_plain`] is what a renderer should call: on any error it
//! returns the text without styling (recognised tags removed, unknown ones kept) and the first
//! diagnostic, so a bad translation never breaks a frame.

use std::fmt;
use std::ops::Range;

/// The character an inline icon occupies in [`Marked::text`]. Text shaping places an inline box
/// at this character.
pub const ICON_CHAR: char = '\u{FFFC}';

/// What a styled span of text looks like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpanKind {
    /// `[b]`.
    Bold,
    /// `[i]`.
    Italic,
    /// `[c=token]`: the colour token to resolve against the theme.
    Color(String),
    /// `[link=target]`: a concept key, or `action:<name>`.
    Link(String),
}

/// A styled byte range of [`Marked::text`]. Spans may nest and overlap-free nesting is
/// guaranteed by the grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Byte range into [`Marked::text`], on character boundaries.
    pub range: Range<usize>,
    /// The style.
    pub kind: SpanKind,
}

/// An inline icon (`[icon=name]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineIcon {
    /// Byte offset of the [`ICON_CHAR`] in [`Marked::text`].
    pub offset: usize,
    /// The icon name.
    pub name: String,
}

/// Parsed markup: the visible text plus the styling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marked {
    /// The visible text, tags removed and escapes resolved. Every inline icon is one
    /// [`ICON_CHAR`].
    pub text: String,
    /// Styled ranges, outermost first, then in text order. Empty ranges are dropped.
    pub spans: Vec<Span>,
    /// Inline icons in text order.
    pub icons: Vec<InlineIcon>,
}

impl Marked {
    /// Text without any styling.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            spans: Vec::new(),
            icons: Vec::new(),
        }
    }

    /// Whether there is no styling and no icon.
    pub fn is_plain(&self) -> bool {
        self.spans.is_empty() && self.icons.is_empty()
    }
}

/// A markup error with its position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkupDiag {
    /// Byte offset into the parsed string.
    pub offset: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for MarkupDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "markup at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for MarkupDiag {}

/// Escapes `text` so that [`parse`] reads it back as literal text.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Parses markup, failing on the first error.
///
/// # Errors
///
/// The first [`MarkupDiag`] found: an unknown or malformed tag, a tag closed out of order, or a
/// tag left open.
pub fn parse(input: &str) -> Result<Marked, MarkupDiag> {
    let (marked, mut diags) = analyze(input);
    if diags.is_empty() {
        Ok(marked)
    } else {
        Err(diags.swap_remove(0))
    }
}

/// Parses markup for display: on an error the text is returned unstyled, with the first
/// diagnostic alongside.
pub fn parse_or_plain(input: &str) -> (Marked, Option<MarkupDiag>) {
    match parse(input) {
        Ok(marked) => (marked, None),
        Err(diag) => (Marked::plain(strip(input)), Some(diag)),
    }
}

/// Every error in `input`, in text order. Empty when the markup is valid.
pub fn validate(input: &str) -> Vec<MarkupDiag> {
    analyze(input).1
}

/// The text with recognised tags removed and escapes resolved; malformed and unknown tags stay.
fn strip(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for token in tokenize(input) {
        match token.kind {
            TokenKind::Text(text) => out.push_str(&text),
            TokenKind::Bad { raw, .. } => out.push_str(raw),
            TokenKind::Open { .. } | TokenKind::Close { .. } | TokenKind::Void { .. } => {}
        }
    }
    out
}

/// The tag names and what each takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    Bold,
    Italic,
    Color,
    Link,
    Icon,
}

impl Tag {
    fn from_name(name: &str) -> Option<Tag> {
        Some(match name {
            "b" => Tag::Bold,
            "i" => Tag::Italic,
            "c" => Tag::Color,
            "link" => Tag::Link,
            "icon" => Tag::Icon,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Tag::Bold => "b",
            Tag::Italic => "i",
            Tag::Color => "c",
            Tag::Link => "link",
            Tag::Icon => "icon",
        }
    }

    fn needs_argument(self) -> bool {
        matches!(self, Tag::Color | Tag::Link | Tag::Icon)
    }

    fn is_void(self) -> bool {
        self == Tag::Icon
    }
}

enum TokenKind<'a> {
    Text(String),
    Open { tag: Tag, arg: Option<&'a str> },
    Close { tag: Tag },
    Void { arg: &'a str },
    Bad { raw: &'a str, message: String },
}

struct Token<'a> {
    offset: usize,
    kind: TokenKind<'a>,
}

fn is_argument_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
}

/// Splits `input` into text, tags and malformed tags.
fn tokenize(input: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut text = String::new();
    let mut text_start = 0;
    let bytes = input.as_bytes();
    let mut i = 0;
    let flush = |tokens: &mut Vec<Token<'_>>, text: &mut String, start: usize| {
        if !text.is_empty() {
            tokens.push(Token {
                offset: start,
                kind: TokenKind::Text(std::mem::take(text)),
            });
        }
    };
    while i < bytes.len() {
        let rest = &input[i..];
        let c = rest.chars().next().unwrap_or('\0');
        if c == '\\' {
            // Only `\[`, `\]` and `\\` are escapes; any other backslash is itself.
            if let Some(next) = rest[1..]
                .chars()
                .next()
                .filter(|n| matches!(n, '[' | ']' | '\\'))
            {
                if text.is_empty() {
                    text_start = i;
                }
                text.push(next);
                i += 1 + next.len_utf8();
                continue;
            }
        }
        let starts_tag = c == '['
            && rest[1..]
                .chars()
                .next()
                .is_some_and(|n| n == '/' || n.is_ascii_lowercase());
        if !starts_tag {
            if text.is_empty() {
                text_start = i;
            }
            text.push(c);
            i += c.len_utf8();
            continue;
        }
        flush(&mut tokens, &mut text, text_start);
        let Some(close) = rest.find(']') else {
            tokens.push(Token {
                offset: i,
                kind: TokenKind::Bad {
                    raw: rest,
                    message: "unterminated tag, missing `]`".to_owned(),
                },
            });
            i = input.len();
            continue;
        };
        let raw = &rest[..=close];
        let inner = &raw[1..raw.len() - 1];
        tokens.push(Token {
            offset: i,
            kind: classify_tag(raw, inner),
        });
        i += raw.len();
    }
    flush(&mut tokens, &mut text, text_start);
    tokens
}

fn classify_tag<'a>(raw: &'a str, inner: &'a str) -> TokenKind<'a> {
    let bad = |message: String| TokenKind::Bad { raw, message };
    let (closing, body) = match inner.strip_prefix('/') {
        Some(body) => (true, body),
        None => (false, inner),
    };
    let (name, arg) = match body.split_once('=') {
        Some((name, arg)) => (name, Some(arg)),
        None => (body, None),
    };
    let well_formed_name = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if !well_formed_name {
        return bad(format!("malformed tag `{raw}`"));
    }
    let Some(tag) = Tag::from_name(name) else {
        return bad(format!(
            "unknown tag `{name}` (known tags: b, i, c, icon, link)"
        ));
    };
    if closing {
        if arg.is_some() {
            return bad(format!("closing tag `{raw}` takes no argument"));
        }
        if tag.is_void() {
            return bad(format!("`{name}` is a void tag and has no closing tag"));
        }
        return TokenKind::Close { tag };
    }
    match (tag.needs_argument(), arg) {
        (true, None) => bad(format!("tag `{name}` needs an argument: `[{name}=...]`")),
        (false, Some(_)) => bad(format!("tag `{name}` takes no argument")),
        (true, Some(arg)) if arg.is_empty() || !arg.chars().all(is_argument_char) => bad(format!(
            "argument of `{name}` must be letters, digits and `_ . : -`, got `{arg}`"
        )),
        (_, arg) if tag.is_void() => TokenKind::Void {
            arg: arg.unwrap_or_default(),
        },
        (_, arg) => TokenKind::Open { tag, arg },
    }
}

struct Open {
    tag: Tag,
    kind: Option<SpanKind>,
    start: usize,
    offset: usize,
}

/// Parses everything and keeps going after errors; returns what could be built.
fn analyze(input: &str) -> (Marked, Vec<MarkupDiag>) {
    let mut marked = Marked::default();
    let mut diags = Vec::new();
    let mut stack: Vec<Open> = Vec::new();
    for token in tokenize(input) {
        let offset = token.offset;
        match token.kind {
            TokenKind::Text(text) => marked.text.push_str(&text),
            TokenKind::Bad { message, .. } => diags.push(MarkupDiag { offset, message }),
            TokenKind::Void { arg } => {
                marked.icons.push(InlineIcon {
                    offset: marked.text.len(),
                    name: arg.to_owned(),
                });
                marked.text.push(ICON_CHAR);
            }
            TokenKind::Open { tag, arg } => {
                let kind = match (tag, arg) {
                    (Tag::Bold, _) => Some(SpanKind::Bold),
                    (Tag::Italic, _) => Some(SpanKind::Italic),
                    (Tag::Color, Some(arg)) => Some(SpanKind::Color(arg.to_owned())),
                    (Tag::Link, Some(arg)) => Some(SpanKind::Link(arg.to_owned())),
                    _ => None,
                };
                stack.push(Open {
                    tag,
                    kind,
                    start: marked.text.len(),
                    offset,
                });
            }
            TokenKind::Close { tag } => match stack.pop() {
                Some(open) if open.tag == tag => {
                    let range = open.start..marked.text.len();
                    if let (Some(kind), false) = (open.kind, range.is_empty()) {
                        marked.spans.push(Span { range, kind });
                    }
                }
                Some(open) => {
                    diags.push(MarkupDiag {
                        offset,
                        message: format!(
                            "found `[/{}]` but `[{}]` (byte {}) is still open",
                            tag.name(),
                            open.tag.name(),
                            open.offset
                        ),
                    });
                    // Resynchronise: the closer is dropped, the opener stays open.
                    stack.push(open);
                }
                None => diags.push(MarkupDiag {
                    offset,
                    message: format!("`[/{}]` closes a tag that was never opened", tag.name()),
                }),
            },
        }
    }
    for open in stack {
        diags.push(MarkupDiag {
            offset: open.offset,
            message: format!("`[{}]` is never closed", open.tag.name()),
        });
    }
    diags.sort_by_key(|d| d.offset);
    // Outermost first, then text order.
    marked.spans.sort_by(|a, b| {
        (a.range.start, std::cmp::Reverse(a.range.end))
            .cmp(&(b.range.start, std::cmp::Reverse(b.range.end)))
    });
    (marked, diags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_passes_through() {
        let marked = parse("hello [1] world").unwrap();
        assert_eq!(marked, Marked::plain("hello [1] world"));
        assert!(marked.is_plain());
    }

    #[test]
    fn styles_nest_and_report_ranges() {
        let marked = parse("a [b]bold [i]both[/i][/b] [c=bad]red[/c]").unwrap();
        assert_eq!(marked.text, "a bold both red");
        assert_eq!(
            marked.spans,
            vec![
                Span {
                    range: 2..11,
                    kind: SpanKind::Bold
                },
                Span {
                    range: 7..11,
                    kind: SpanKind::Italic
                },
                Span {
                    range: 12..15,
                    kind: SpanKind::Color("bad".to_owned())
                },
            ]
        );
    }

    #[test]
    fn icons_take_one_placeholder_character() {
        let marked = parse("[icon=gold]5").unwrap();
        assert_eq!(marked.text, "\u{FFFC}5");
        assert_eq!(
            marked.icons,
            vec![InlineIcon {
                offset: 0,
                name: "gold".to_owned()
            }]
        );
    }

    #[test]
    fn links_carry_their_target() {
        let marked = parse("see [link=action:open_map]the map[/link]").unwrap();
        assert_eq!(
            marked.spans,
            vec![Span {
                range: 4..11,
                kind: SpanKind::Link("action:open_map".to_owned())
            }]
        );
    }

    #[test]
    fn escape_round_trips() {
        let nasty = r"a [b] \ [/b] \[";
        let marked = parse(&escape(nasty)).unwrap();
        assert_eq!(marked, Marked::plain(nasty));
    }

    #[test]
    fn errors_are_reported_with_offsets() {
        let cases = [
            ("[b]open", 0, "never closed"),
            ("close[/b]", 5, "never opened"),
            ("[b][i]x[/b][/i]", 7, "still open"),
            ("[zzz]x[/zzz]", 0, "unknown tag"),
            ("[c]x[/c]", 0, "needs an argument"),
            ("[b=1]x[/b]", 0, "takes no argument"),
            ("[c=a b]x[/c]", 0, "must be letters"),
            ("[icon=x][/icon]", 8, "void tag"),
            ("text [b", 5, "unterminated"),
            ("[b c]x", 0, "malformed"),
        ];
        for (input, offset, needle) in cases {
            let diags = validate(input);
            assert!(!diags.is_empty(), "{input}: no diagnostic");
            let found = diags.iter().find(|d| d.message.contains(needle));
            let found = found.unwrap_or_else(|| panic!("{input}: no `{needle}` in {diags:?}"));
            assert_eq!(found.offset, offset, "{input}: {found}");
            assert!(parse(input).is_err());
        }
    }

    #[test]
    fn a_bad_translation_degrades_to_plain_text() {
        let (marked, diag) = parse_or_plain("[b]Rome[/b] [zzz]fell [i]today");
        assert!(diag.is_some());
        assert_eq!(marked, Marked::plain("Rome [zzz]fell today"));
        let (marked, diag) = parse_or_plain("[b]Rome[/b] fell");
        assert!(diag.is_none());
        assert_eq!(marked.text, "Rome fell");
    }

    #[test]
    fn empty_spans_are_dropped() {
        let marked = parse("[b][/b]x").unwrap();
        assert_eq!(marked, Marked::plain("x"));
    }

    #[test]
    fn multibyte_text_keeps_character_boundaries() {
        let marked = parse("İstanbul [b]düştü[/b]").unwrap();
        assert_eq!(&marked.text[marked.spans[0].range.clone()], "düştü");
    }
}
