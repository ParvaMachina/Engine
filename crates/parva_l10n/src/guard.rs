//! What a translation source must not hand to Fluent, found before Fluent reads it.
//!
//! Four things in a source end the process, and none can be caught where it happens:
//!
//! * The parser descends once for every `{` and for every `(` of a call, and a stack
//!   overflow aborts.
//! * Past its ceiling of 100 placeables, Fluent goes back up through the placeables it
//!   is in and names each. It has no name for a placeable directly in a placeable
//!   (`{{ x }}`) or for a select on a literal (`{ 1 -> … }`), and panics
//!   (`unreachable!`, fluent-bundle 0.16).
//! * Plural selection scales a number by ten to its count of decimals in a `u64`.
//! * The parser (fluent-syntax 0.12) panics while describing a `\u` or `\U` escape
//!   that is cut short by a character of more than one byte.
//!
//! [`inspect`] walks the source once with a stack on the heap. The two forms of the
//! second point have other spellings that mean the same, so
//! [`Findings::fluent_source`] rewrites them and the message formats as before. The
//! last two have no use in a translation: their entry is left out as a [`Fault`].
//!
//! Memory is the fifth. Fluent resolves every argument of a call before the call and
//! counts none of them against its ceiling, so one entry could ask for its longest
//! message times its count of arguments. [`MAX_ENTRY_BYTES`] and
//! [`MAX_CALL_ARGUMENTS`] bound what one link of a chain of references holds, and the
//! ceiling bounds the chain: some 100 × 32 × 16 KiB, about 50 MB. That holds only
//! while no argument can carry a string built from other messages into a term, where
//! `$name` copies it freely. Fluent's parser takes a reference or a call as the value
//! of a named argument, which its syntax does not allow: such an entry is left out too.
//!
//! The walk follows only what decides these, that is which characters are text and which
//! are part of an expression. That is enough to be exact as far as Fluent accepts the
//! source, and Fluent only descends while it does: after a syntax error it unwinds and
//! reads nothing until a line that starts an entry (`id =` or `-id =` in the first
//! column). No valid expression or pattern holds such a line, so the reading here starts
//! over at each of them too.

use std::ops::Range;

/// Most levels of placeables and calls one message may nest. Translations use a handful.
///
/// It is small because formatting recurses as well, once per level of every message on a
/// chain of references, and Fluent follows up to 100 of them. At this depth such a chain
/// fits the one megabyte main thread of Windows in a release build.
pub const MAX_PLACEABLE_DEPTH: usize = 8;

/// Most bytes of one entry (a message or a term with its attributes), from its
/// identifier to its last character that is not blank. Comments are not part of it.
pub const MAX_ENTRY_BYTES: usize = 16 * 1024;

/// Most arguments of one call, **counting those of the calls written inside it**:
/// `F(a, G(b, c))` has four. Counted for each call alone, calls inside each other
/// would hold this many at every level of [`MAX_PLACEABLE_DEPTH`].
pub const MAX_CALL_ARGUMENTS: usize = 32;

/// Most decimals a number literal or a digit option of `NUMBER()` may ask for: ten to
/// this power fits the `u64` the plural operands are held in.
pub(crate) const MAX_DECIMALS: usize = 18;

/// The function that returns its argument, which literal selectors are rewritten to call.
pub(crate) const LITERAL_FUNCTION: &str = "PARVA_LITERAL";

/// Why an entry cannot be given to Fluent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// A number literal with more than [`MAX_DECIMALS`] decimals.
    LongNumber,
    /// A `\u` or `\U` escape cut short by a character of more than one byte.
    CutEscape,
    /// More than [`MAX_ENTRY_BYTES`].
    LargeEntry,
    /// A call with more than [`MAX_CALL_ARGUMENTS`].
    ManyArguments,
    /// A named argument whose value is a reference or a call.
    NamedReference,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LongNumber => write!(f, "a number has more than {MAX_DECIMALS} decimals"),
            Self::CutEscape => f.write_str("a `\\u` or `\\U` escape lacks hexadecimal digits"),
            Self::LargeEntry => {
                write!(f, "the entry is longer than {} KiB", MAX_ENTRY_BYTES / 1024)
            }
            Self::ManyArguments => write!(
                f,
                "a call has more than {MAX_CALL_ARGUMENTS} arguments, counting those of the \
                 calls inside it"
            ),
            Self::NamedReference => f.write_str(
                "the value of a named argument is a string or a number, not a reference or a call",
            ),
        }
    }
}

/// What formatting one pattern can ask of Fluent, as far as the text tells. All of it
/// is an upper bound: variants that are not chosen are counted too.
#[derive(Clone, Debug, Default)]
pub(crate) struct PatternCost {
    /// The bytes of its lines.
    pub(crate) bytes: usize,
    pub(crate) placeables: usize,
    pub(crate) variables: usize,
    /// The messages and terms it refers to, once for each time.
    pub(crate) references: Vec<String>,
}

impl PatternCost {
    /// Takes in what `other` may ask for on top.
    pub(crate) fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.placeables += other.placeables;
        self.variables += other.variables;
        self.references.extend(other.references);
    }
}

/// A value or an attribute of an entry.
#[derive(Clone, Debug, Default)]
pub(crate) struct PatternFacts {
    /// Where the entry starts.
    pub(crate) entry: usize,
    /// `id`, `-id`, or either with `.attribute`.
    pub(crate) name: String,
    pub(crate) cost: PatternCost,
}

/// What [`inspect`] found in a source that does not nest too deeply. Positions are
/// character indexes.
#[derive(Debug, Default)]
pub(crate) struct Findings {
    /// The braces of placeables that sit directly in another one.
    spare_braces: Vec<usize>,
    /// Selects on a literal: where the literal starts and where its `->` does.
    literal_selectors: Vec<(usize, usize)>,
    /// Where an entry holds something that takes it out: the first such place of each.
    pub(crate) faults: Vec<(usize, Fault)>,
    /// Where each line that starts an entry or a comment starts.
    entries: Vec<usize>,
    /// Every value and attribute.
    pub(crate) patterns: Vec<PatternFacts>,
    /// The bytes of the longest string literal inside a placeable.
    pub(crate) longest_literal: usize,
}

impl Findings {
    /// Takes out, without moving anything, the entries of the faults that `which`
    /// picks. Line breaks stay.
    pub(crate) fn blank_faulted(&self, chars: &mut [char], which: impl Fn(Fault) -> bool) {
        for &(at, fault) in &self.faults {
            if which(fault) {
                blank(chars, entry_around(&self.entries, chars.len(), at));
            }
        }
    }

    /// Whether what Fluent accepts of the source can be formatted as it is.
    pub(crate) fn nothing_to_change(&self) -> bool {
        self.faults.is_empty() && self.spare_braces.is_empty() && self.literal_selectors.is_empty()
    }

    /// The text Fluent formats from: `chars`, whose broken and faulted entries are
    /// already blank, with the spare braces taken out (`{{ x }}` is `{ x }`) and every
    /// literal selector sent through [`LITERAL_FUNCTION`], which selects the same
    /// variant. Only for text Fluent accepted: it would hide an error in a brace.
    pub(crate) fn fluent_source(&self, chars: &[char]) -> String {
        let mut chars = chars.to_vec();
        for &at in &self.spare_braces {
            chars[at] = ' ';
        }
        let mut cuts = Vec::new();
        for &(start, arrow) in &self.literal_selectors {
            // Not in an entry that was taken out.
            if chars[start] != ' ' {
                cuts.push((start, format!("{LITERAL_FUNCTION}(")));
                cuts.push((arrow, ")".to_owned()));
            }
        }
        cuts.sort_by_key(|(at, _)| *at);

        let mut text = String::with_capacity(chars.len());
        let mut copied = 0;
        for (at, cut) in cuts {
            text.extend(&chars[copied..at]);
            copied = at;
            text.push_str(&cut);
        }
        text.extend(&chars[copied..]);
        text
    }
}

/// Makes `range` blank. At the end of a source the last character becomes a line break:
/// Fluent reads spaces with nothing after them as a broken entry.
pub(crate) fn blank(chars: &mut [char], range: Range<usize>) {
    let end = range.end;
    for c in &mut chars[range.clone()] {
        if *c != '\n' {
            *c = ' ';
        }
    }
    if end == chars.len() && !range.is_empty() {
        chars[end - 1] = '\n';
    }
}

/// The entry or comment that holds `at`, of the lines that start one.
fn entry_around(entries: &[usize], end: usize, at: usize) -> Range<usize> {
    let next = entries.partition_point(|start| *start <= at);
    let start = next.checked_sub(1).map_or(0, |at| entries[at]);
    start..entries.get(next).copied().unwrap_or(end)
}

/// What a placeable holds, as far as read.
#[derive(Clone, Copy)]
enum Head {
    /// Nothing but blanks.
    Empty,
    /// A literal from `start` to `end`, both included, and blanks after it.
    Literal { start: usize, end: usize },
    /// Another placeable and blanks; the braces of that one once it has closed.
    Doubled(Option<(usize, usize)>),
    /// Anything else.
    Other,
}

/// One open level.
#[derive(Clone, Copy)]
enum Frame {
    /// After the `{` at `open`: an expression.
    Placeable { open: usize, head: Head },
    /// After the `(` of a call: an expression. `count` is the arguments read, kept by
    /// the outermost call; `named` is set after a `:`, whose value belongs to the name.
    Arguments { count: usize, named: bool },
    /// A placeable whose expression turned out to be a selector: variant text.
    Select { open: usize },
    /// Inside the `[key]` of a variant, which may span lines, of such a placeable.
    Key { open: usize },
}

impl Frame {
    fn placeable(open: usize) -> Self {
        Self::Placeable {
            open,
            head: Head::Empty,
        }
    }
}

/// Reads `chars`. `Err` is the index of the character at which they nest deeper than
/// [`MAX_PLACEABLE_DEPTH`].
pub(crate) fn inspect(chars: &[char]) -> Result<Findings, usize> {
    let mut findings = Findings::default();
    let mut stack = Vec::new();
    // The entry being read and its pattern, as indexes into what is found.
    let mut entry: Option<(usize, String)> = None;
    let mut start = 0;
    for line in chars.split_inclusive(|c| *c == '\n') {
        // A comment in the first column is not read, and nothing goes on across it.
        let comment = line.first() == Some(&'#');
        if comment || starts_entry(line) {
            stack.clear();
            findings.entries.push(start);
            entry = None;
            if !comment {
                let id = identifier(line, 0);
                findings.patterns.push(PatternFacts {
                    entry: start,
                    name: id.clone(),
                    ..PatternFacts::default()
                });
                entry = Some((start, id));
            }
        } else if let Some((at, id)) = &entry
            && stack.is_empty()
            && let Some(attribute) = attribute_head(line)
        {
            findings.patterns.push(PatternFacts {
                entry: *at,
                name: format!("{id}.{attribute}"),
                ..PatternFacts::default()
            });
        }
        if !comment {
            let mut facts = match entry {
                Some(_) => findings.patterns.pop().unwrap_or_default(),
                None => PatternFacts::default(),
            };
            facts.cost.bytes += line.iter().map(|c| c.len_utf8()).sum::<usize>();
            let read = read_line(&mut stack, &mut findings, &mut facts.cost, line, start);
            if entry.is_some() {
                findings.patterns.push(facts);
            }
            read?;
        }
        start += line.len();
    }
    let large = large_entries(chars).into_iter();
    findings
        .faults
        .extend(large.map(|at| (at, Fault::LargeEntry)));
    // One for each entry: one is enough to take it out, and a file may hold millions.
    // A cut escape is kept before the others, as it alone has to go before the parser.
    let entries = &findings.entries;
    let entry_of = |at: usize| entries.partition_point(|start| *start <= at);
    findings
        .faults
        .sort_by_key(|(at, fault)| (entry_of(*at), *fault != Fault::CutEscape, *at));
    findings.faults.dedup_by_key(|(at, _)| entry_of(*at));
    Ok(findings)
}

/// The identifier at `at`, with the `-` of a term.
fn identifier(line: &[char], at: usize) -> String {
    let first = at + usize::from(line.get(at) == Some(&'-'));
    line[at..=name_end(line, first)].iter().collect()
}

/// The name of the attribute a line starts: `.name =` after blanks.
fn attribute_head(line: &[char]) -> Option<String> {
    let at = line.iter().position(|c| *c != ' ')?;
    let rest = line[at..].strip_prefix(&['.'])?;
    if !rest.first().is_some_and(char::is_ascii_alphabetic) {
        return None;
    }
    let name = &rest[..=name_end(rest, 0)];
    let next = rest[name.len()..].iter().find(|c| **c != ' ');
    (next == Some(&'=')).then(|| name.iter().collect())
}

/// Where each entry of more than [`MAX_ENTRY_BYTES`] starts.
fn large_entries(chars: &[char]) -> Vec<usize> {
    let mut found = Vec::new();
    // The entry being read: its start, its bytes and those up to its last text.
    let mut entry = None;
    let (mut bytes, mut text) = (0, 0);
    let mut start = 0;
    for line in chars.split_inclusive(|c| *c == '\n') {
        let head = starts_entry(line);
        if head || line.first() == Some(&'#') {
            entry = head.then_some(start);
            (bytes, text) = (0, 0);
        }
        if let Some(at) = entry {
            for &c in line {
                bytes += c.len_utf8();
                if !is_blank(c) {
                    text = bytes;
                }
            }
            if text > MAX_ENTRY_BYTES {
                found.push(at);
                entry = None;
            }
        }
        start += line.len();
    }
    found
}

/// What Fluent skips inside an expression.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\n' | '\r')
}

/// Whether a message or term starts here: `id =` or `-id =` in the first column.
fn starts_entry(line: &[char]) -> bool {
    let id = line.strip_prefix(&['-']).unwrap_or(line);
    if !id.first().is_some_and(char::is_ascii_alphabetic) {
        return false;
    }
    let mut rest = id.iter().skip_while(|c| is_name(**c));
    rest.find(|c| **c != ' ') == Some(&'=')
}

/// A character of an identifier.
fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// Reads one line, which starts at index `start`, into `stack` and `findings`.
fn read_line(
    stack: &mut Vec<Frame>,
    findings: &mut Findings,
    facts: &mut PatternCost,
    line: &[char],
    start: usize,
) -> Result<(), usize> {
    // Only spaces and the `*` of a default variant so far: a `[` here opens a key.
    let mut leading = true;
    let mut at = 0;
    while let Some(&c) = line.get(at) {
        let arrow = c == '-' && line.get(at + 1) == Some(&'>');
        // Each argument is one expression, and commas between them are optional.
        if matches!(stack.last(), Some(Frame::Arguments { .. })) {
            if c == ':' {
                // What was read before it is the name, not a reference.
                facts.references.pop();
                if let Some(Frame::Arguments { named, .. }) = stack.last_mut() {
                    *named = true;
                }
            } else if c == '"' || c == '{' || c.is_ascii_alphanumeric() {
                let named = matches!(stack.last(), Some(Frame::Arguments { named: true, .. }));
                if named && c.is_ascii_alphabetic() {
                    findings.faults.push((start + at, Fault::NamedReference));
                }
                if add_argument(stack) {
                    findings.faults.push((start + at, Fault::ManyArguments));
                }
            }
        }
        if c == '{' && !matches!(stack.last(), Some(Frame::Key { .. })) {
            facts.placeables += 1;
        }
        match stack.last_mut() {
            None => {
                if c == '{' {
                    stack.push(Frame::placeable(start + at));
                }
            }
            Some(top @ Frame::Select { .. }) => match c {
                '{' => stack.push(Frame::placeable(start + at)),
                '}' => close(stack, findings, start + at),
                '[' if leading => {
                    if let Frame::Select { open } = *top {
                        *top = Frame::Key { open };
                    }
                }
                _ => {}
            },
            Some(top @ Frame::Key { .. }) => {
                if let Frame::Key { open } = *top
                    && c == ']'
                {
                    *top = Frame::Select { open };
                }
            }
            Some(top @ (Frame::Placeable { .. } | Frame::Arguments { .. })) => {
                if let Frame::Placeable { head, .. } = top
                    && !is_blank(c)
                {
                    note_head(head, line, at, start);
                }
                match c {
                    '{' => stack.push(Frame::placeable(start + at)),
                    '(' => {
                        // What was read before it names a function, or a term.
                        if facts.references.last().is_some_and(|r| !r.starts_with('-')) {
                            facts.references.pop();
                        }
                        stack.push(Frame::Arguments {
                            count: 0,
                            named: false,
                        });
                    }
                    '}' if matches!(top, Frame::Placeable { .. }) => {
                        close(stack, findings, start + at);
                    }
                    ')' if matches!(top, Frame::Arguments { .. }) => {
                        stack.pop();
                    }
                    '"' => {
                        let (end, cut) = string_literal(line, at);
                        let literal = &line[at..(end + 1).min(line.len())];
                        let bytes = literal.iter().map(|c| c.len_utf8()).sum();
                        findings.longest_literal = findings.longest_literal.max(bytes);
                        if let Some(cut) = cut {
                            findings.faults.push((start + cut, Fault::CutEscape));
                        }
                        at = end;
                    }
                    '-' if arrow => {
                        if let Frame::Placeable { open, head } = *top {
                            if let Head::Literal { start: literal, .. } = head {
                                findings.literal_selectors.push((literal, start + at));
                            }
                            *top = Frame::Select { open };
                            at += 1;
                        }
                    }
                    // An identifier, so that its digits are not taken for a number.
                    c if c.is_ascii_alphabetic() => {
                        let end = name_end(line, at);
                        match at.checked_sub(1).map(|before| line[before]) {
                            Some('$') => facts.variables += 1,
                            before => {
                                let first = at - usize::from(before == Some('-'));
                                facts.references.push(line[first..=end].iter().collect());
                            }
                        }
                        at = end;
                    }
                    // An `.attribute`, which may stand apart from the reference it
                    // belongs to and is no argument of its own.
                    '.' if line.get(at + 1).is_some_and(char::is_ascii_alphabetic) => {
                        let end = name_end(line, at + 1);
                        if let Some(of) = facts.references.last_mut()
                            && !of.contains('.')
                        {
                            of.extend(&line[at..=end]);
                        }
                        at = end;
                    }
                    c if c.is_ascii_digit() => {
                        let (end, decimals) = number(line, at);
                        if decimals > MAX_DECIMALS {
                            findings.faults.push((start + at, Fault::LongNumber));
                        }
                        at = end;
                    }
                    _ => {}
                }
            }
        }
        if stack.len() > MAX_PLACEABLE_DEPTH {
            return Err(start + at);
        }
        leading &= c == ' ' || c == '*';
        at += 1;
    }
    Ok(())
}

/// The index of the last character of the identifier that goes on from `at`.
fn name_end(line: &[char], mut at: usize) -> usize {
    while line.get(at + 1).is_some_and(|c| is_name(*c)) {
        at += 1;
    }
    at
}

/// Counts the argument that starts in the call on top of `stack` against the outermost
/// call of the placeable being read; `true` when it is the first one too many.
fn add_argument(stack: &mut [Frame]) -> bool {
    if let Some(Frame::Arguments { named, .. }) = stack.last_mut()
        && std::mem::take(named)
    {
        return false;
    }
    // Variant text starts over: Fluent counts its placeables against the ceiling.
    let run = stack
        .iter()
        .rposition(|frame| !matches!(frame, Frame::Placeable { .. } | Frame::Arguments { .. }))
        .map_or(0, |at| at + 1);
    let outermost = stack[run..].iter_mut().find_map(|frame| match frame {
        Frame::Arguments { count, .. } => Some(count),
        _ => None,
    });
    outermost.is_some_and(|count| {
        *count += 1;
        *count == MAX_CALL_ARGUMENTS + 1
    })
}

/// Takes the character at `at`, which is not blank, into what a placeable holds.
fn note_head(head: &mut Head, line: &[char], at: usize, start: usize) {
    let c = line[at];
    let next = line.get(at + 1);
    let arrow = c == '-' && next == Some(&'>');
    match *head {
        Head::Empty => {
            let negative = c == '-' && next.is_some_and(char::is_ascii_digit);
            let end = if c == '"' {
                Some(string_literal(line, at).0)
            } else if c.is_ascii_digit() || negative {
                Some(number(line, at + usize::from(negative)).0)
            } else {
                None
            };
            *head = match end {
                Some(end) => Head::Literal {
                    start: start + at,
                    end: start + end,
                },
                None if c == '{' => Head::Doubled(None),
                None => Head::Other,
            };
        }
        Head::Literal { end, .. } if start + at > end && !arrow => *head = Head::Other,
        Head::Doubled(_) if c != '}' => *head = Head::Other,
        _ => {}
    }
}

/// Closes the placeable on top of `stack` with the `}` at `at`.
fn close(stack: &mut Vec<Frame>, findings: &mut Findings, at: usize) {
    let closed = match stack.pop() {
        Some(Frame::Placeable { open, head }) => {
            if let Head::Doubled(Some((inner_open, inner_close))) = head {
                findings.spare_braces.extend([inner_open, inner_close]);
            }
            open
        }
        Some(Frame::Select { open }) => open,
        _ => return,
    };
    if let Some(Frame::Placeable {
        head: head @ Head::Doubled(None),
        ..
    }) = stack.last_mut()
    {
        *head = Head::Doubled(Some((closed, at)));
    }
}

/// The index of the last character of the number that starts at `first`, and how many
/// decimals it has.
fn number(line: &[char], first: usize) -> (usize, usize) {
    let digits = |from: usize| {
        line[from..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let mut end = first + digits(first);
    let mut decimals = 0;
    if line.get(end) == Some(&'.') {
        decimals = digits(end + 1);
        end += 1 + decimals;
    }
    (end - 1, decimals)
}

/// The index of the quote that ends the string literal opened at `open` (the end of the
/// line for a literal that is not closed on it, which is a syntax error), and that of
/// the first escape in it that the parser cannot describe.
fn string_literal(line: &[char], open: usize) -> (usize, Option<usize>) {
    let mut cut = None;
    let mut at = open + 1;
    while let Some(&c) = line.get(at) {
        match c {
            '"' => return (at, cut),
            '\\' => {
                let digits = match line.get(at + 1) {
                    Some('u') => 4,
                    Some('U') => 6,
                    _ => 0,
                };
                // The first character that should be a digit and is not one.
                let other = (at + 2..at + 2 + digits)
                    .find(|&i| !line.get(i).is_some_and(char::is_ascii_hexdigit));
                if other.is_some_and(|i| line.get(i).is_some_and(|c| !c.is_ascii())) {
                    cut = cut.or(Some(at));
                }
                at += 2;
            }
            _ => at += 1,
        }
    }
    (line.len(), cut)
}
