//! A light scanner over FTL source that finds the text of every pattern.
//!
//! `fluent-bundle` does not expose its syntax tree under a name this crate can use, so the
//! markup check reads the source itself. The scanner knows just enough FTL to separate the
//! pieces of text a translator wrote: message values, attributes and the variants of select
//! expressions. Placeables become a placeholder character. It never decides whether the FTL is
//! valid (Fluent does that); on input it does not understand it simply yields less.

use crate::guard::MAX_PLACEABLE_DEPTH;

/// What stands in for a placeable in a pattern's text.
const PLACEHOLDER: char = '\u{FFFC}';

/// One run of translator text.
#[derive(Debug)]
pub(crate) struct ScannedPattern {
    /// The attribute the pattern belongs to, `None` for the message value.
    pub(crate) attribute: Option<String>,
    /// The select variant, `None` outside a select.
    pub(crate) variant: Option<String>,
    /// The text, with placeables replaced by a placeholder and line breaks by spaces.
    pub(crate) text: String,
    /// For each byte of `text`, the index of the source character it came from.
    pub(crate) origins: Vec<usize>,
}

/// A message or term and its patterns.
#[derive(Debug)]
pub(crate) struct ScannedEntry {
    /// The identifier, `-` prefixed for terms.
    pub(crate) id: String,
    /// The index the entry starts at.
    pub(crate) start: usize,
    pub(crate) patterns: Vec<ScannedPattern>,
    /// The index of the `{` at which the entry nests deeper than
    /// [`MAX_PLACEABLE_DEPTH`]; the rest of it was not read.
    pub(crate) too_deep: Option<usize>,
}

/// Maps character indexes of a source to lines and columns.
pub(crate) struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub(crate) fn new(chars: &[char]) -> Self {
        let mut starts = vec![0];
        for (index, c) in chars.iter().enumerate() {
            if *c == '\n' {
                starts.push(index + 1);
            }
        }
        Self { starts }
    }

    /// 1-based line and column of a character index.
    pub(crate) fn position(&self, index: usize) -> (u32, u32) {
        let line = self.starts.partition_point(|start| *start <= index) - 1;
        let col = index - self.starts[line];
        (
            u32::try_from(line + 1).unwrap_or(u32::MAX),
            u32::try_from(col + 1).unwrap_or(u32::MAX),
        )
    }

    /// 1-based line and column of a byte offset into a pattern's text, through its `origins`.
    pub(crate) fn position_of_byte(&self, byte: usize, origins: &[usize]) -> (u32, u32) {
        let index = origins
            .get(byte)
            .or_else(|| origins.last())
            .copied()
            .unwrap_or(0);
        self.position(index)
    }
}

/// Scans a whole FTL source.
pub(crate) fn scan(chars: &[char]) -> Vec<ScannedEntry> {
    let mut entries = Vec::new();
    let mut line_start = 0;
    while line_start < chars.len() {
        let line_end = chars[line_start..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(chars.len(), |p| line_start + p);
        if let Some((id, body_start)) = entry_head(chars, line_start, line_end) {
            // The entry runs to the next line that starts in column 0 with a non-space.
            let mut end = line_end;
            while end < chars.len() {
                let next = end + 1;
                match chars.get(next) {
                    None => {
                        end = chars.len();
                        break;
                    }
                    Some(c) if *c == '\n' || *c == ' ' || *c == '\t' || *c == '\r' => {
                        end = chars[next..]
                            .iter()
                            .position(|c| *c == '\n')
                            .map_or(chars.len(), |p| next + p);
                    }
                    Some(_) => break,
                }
            }
            let mut scanner = Scanner {
                chars,
                pos: body_start,
                end,
                attribute: None,
                patterns: Vec::new(),
                depth: 0,
                too_deep: None,
            };
            scanner.entry();
            entries.push(ScannedEntry {
                id,
                start: line_start,
                patterns: scanner.patterns,
                too_deep: scanner.too_deep,
            });
            line_start = end + 1;
        } else {
            line_start = line_end + 1;
        }
    }
    entries
}

/// `id =` or `-id =` at the start of a line: the identifier and where the body starts.
fn entry_head(chars: &[char], start: usize, end: usize) -> Option<(String, usize)> {
    let mut i = start;
    if chars.get(i) == Some(&'-') {
        i += 1;
    }
    if !chars.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    while i < end && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_') {
        i += 1;
    }
    let id: String = chars[start..i].iter().collect();
    while i < end && chars[i] == ' ' {
        i += 1;
    }
    (i < end && chars[i] == '=').then(|| (id, i + 1))
}

struct Scanner<'a> {
    chars: &'a [char],
    pos: usize,
    end: usize,
    attribute: Option<String>,
    patterns: Vec<ScannedPattern>,
    /// Placeables open around the cursor.
    depth: usize,
    too_deep: Option<usize>,
}

/// Why a pattern ended.
enum Stop {
    Eof,
    /// An attribute line (`.name =`) follows; the cursor is after its `=`.
    Attribute(String),
    /// A variant key, a default-variant marker or the closing `}` follows; the cursor is at it.
    VariantOrClose,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Entry,
    Variant,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<char> {
        (self.pos < self.end).then(|| self.chars[self.pos])
    }

    fn entry(&mut self) {
        loop {
            let stop = self.pattern(Context::Entry, None);
            match stop {
                Stop::Attribute(name) => self.attribute = Some(name),
                Stop::Eof | Stop::VariantOrClose => return,
            }
        }
    }

    /// Reads one pattern and records it (when it has any text).
    fn pattern(&mut self, context: Context, variant: Option<String>) -> Stop {
        let mut text = String::new();
        let mut origins: Vec<usize> = Vec::new();
        let push = |text: &mut String, origins: &mut Vec<usize>, c: char, origin: usize| {
            text.push(c);
            origins.extend(std::iter::repeat_n(origin, c.len_utf8()));
        };
        let stop = loop {
            let Some(c) = self.peek() else {
                break Stop::Eof;
            };
            match c {
                '{' => {
                    let origin = self.pos;
                    self.open_placeable();
                    push(&mut text, &mut origins, PLACEHOLDER, origin);
                }
                '\n' => {
                    let newline = self.pos;
                    // Look at the first non-blank character of the next non-blank line.
                    let mut next = self.pos + 1;
                    let mut line_first = None;
                    while next < self.end {
                        match self.chars[next] {
                            '\n' => {
                                next += 1;
                                line_first = None;
                            }
                            ' ' | '\t' | '\r' => next += 1,
                            _ => {
                                line_first = Some(next);
                                break;
                            }
                        }
                    }
                    let Some(first) = line_first else {
                        self.pos = self.end;
                        break Stop::Eof;
                    };
                    let ch = self.chars[first];
                    if context == Context::Variant
                        && (ch == '['
                            || ch == '}'
                            || (ch == '*' && self.chars.get(first + 1) == Some(&'[')))
                    {
                        self.pos = first;
                        break Stop::VariantOrClose;
                    }
                    if context == Context::Entry
                        && ch == '.'
                        && let Some((name, after)) = self.attribute_head(first)
                    {
                        self.pos = after;
                        break Stop::Attribute(name);
                    }
                    push(&mut text, &mut origins, ' ', newline);
                    self.pos = first;
                }
                '\r' => self.pos += 1,
                c => {
                    push(&mut text, &mut origins, c, self.pos);
                    self.pos += 1;
                }
            }
        };
        if !text.trim().is_empty() {
            self.patterns.push(ScannedPattern {
                attribute: self.attribute.clone(),
                variant,
                text,
                origins,
            });
        }
        stop
    }

    /// `.name =` at `at`: the name and the position after `=`.
    fn attribute_head(&self, at: usize) -> Option<(String, usize)> {
        let mut i = at + 1;
        if !self.chars.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let name_start = i;
        while i < self.end
            && (self.chars[i].is_ascii_alphanumeric() || matches!(self.chars[i], '-' | '_'))
        {
            i += 1;
        }
        let name: String = self.chars[name_start..i].iter().collect();
        while i < self.end && self.chars[i] == ' ' {
            i += 1;
        }
        (i < self.end && self.chars[i] == '=').then(|| (name, i + 1))
    }

    /// Consumes the placeable that starts at the cursor, which is at its `{`. Every level
    /// of recursion passes through here, so it holds the ceiling: past it the rest of the
    /// entry is left unread.
    fn open_placeable(&mut self) {
        if self.depth == MAX_PLACEABLE_DEPTH {
            self.too_deep = Some(self.pos);
            self.pos = self.end;
            return;
        }
        self.depth += 1;
        self.pos += 1;
        self.placeable();
        self.depth -= 1;
    }

    /// Skips a placeable whose `{` was just consumed; records the variants of a select.
    fn placeable(&mut self) {
        while let Some(c) = self.peek() {
            match c {
                '"' => self.string_literal(),
                '{' => self.open_placeable(),
                '}' => {
                    self.pos += 1;
                    return;
                }
                '-' if self.chars.get(self.pos + 1) == Some(&'>') && self.pos + 1 < self.end => {
                    self.pos += 2;
                    self.variants();
                    return;
                }
                _ => self.pos += 1,
            }
        }
    }

    fn string_literal(&mut self) {
        self.pos += 1;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                '\\' => self.pos += 1,
                '"' => return,
                _ => {}
            }
        }
    }

    /// Reads the variants of a select up to and including its closing `}`.
    fn variants(&mut self) {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.pos += 1;
            }
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    return;
                }
                Some('*') => self.pos += 1,
                Some('[') => {
                    self.pos += 1;
                    let key_start = self.pos;
                    while self.peek().is_some_and(|c| c != ']' && c != '\n') {
                        self.pos += 1;
                    }
                    let key: String = self.chars[key_start..self.pos].iter().collect();
                    if self.peek() == Some(']') {
                        self.pos += 1;
                    }
                    let stop = self.pattern(Context::Variant, Some(key.trim().to_owned()));
                    if matches!(stop, Stop::Eof | Stop::Attribute(_)) {
                        return;
                    }
                }
                // Not a variant: give up on this select rather than loop.
                _ => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard rejects such a source before the scanner sees it; the scanner
    /// holds the ceiling on its own too, since it does not stop where Fluent does.
    #[test]
    fn the_scanner_stops_at_the_ceiling() {
        let chars: Vec<char> = format!("a = {}\nb = y\n", "{".repeat(1000))
            .chars()
            .collect();
        let entries = scan(&chars);
        assert_eq!(entries.len(), 2);
        // The first `{` past the ceiling.
        assert_eq!(entries[0].too_deep, Some(4 + MAX_PLACEABLE_DEPTH));
        assert_eq!(entries[1].too_deep, None);
    }
}
