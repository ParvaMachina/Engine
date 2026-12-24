//! Diagnostics: every problem content loading can report.
//!
//! A [`Diagnostic`] carries a stable [`Code`] (never renamed once published, see
//! [`catalogue`]), a message, the `file:line:column` it refers to and, where one
//! exists, a suggested fix. Loading collects *all* diagnostics it can find
//! instead of stopping at the first, so one run lists every problem in a pack.
//! Warnings (layer conflicts) never block a build; any error does.

use std::fmt;

/// A byte range of one source file, as `file` index into a [`SourceMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    /// Index of the file in the [`SourceMap`].
    pub file: u32,
    /// First byte.
    pub start: u32,
    /// One past the last byte.
    pub end: u32,
}

impl Span {
    /// A span that points nowhere (synthesised data, cache hits).
    pub const NONE: Span = Span {
        file: u32::MAX,
        start: 0,
        end: 0,
    };

    /// Whether this span points nowhere.
    pub fn is_none(self) -> bool {
        self.file == u32::MAX
    }
}

/// Stable machine-readable diagnostic code, e.g. `content.missing_field`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Code(&'static str);

macro_rules! codes {
    ($($name:ident = $text:literal, $doc:literal;)*) => {
        impl Code {
            $(#[doc = $doc] pub const $name: Code = Code($text);)*
        }

        /// Every content code with a one-line description.
        const OWN_CATALOGUE: &[(&str, &str)] = &[
            $(($text, $doc),)*
        ];
    };
}

codes! {
    IO = "content.io", "A file or directory could not be read.";
    LIMIT = "content.limit", "An input ceiling of [`Limits`](crate::Limits) was exceeded.";
    PATH = "content.path", "A path is absolute, escapes the layer root or is otherwise malformed.";
    SYMLINK = "content.symlink", "A symbolic link was found inside a layer.";
    ENCODING = "content.encoding", "A file is not valid UTF-8.";
    SYNTAX = "content.syntax", "A file is not valid JSONC.";
    DUPLICATE_KEY = "content.duplicate_key", "An object repeats a key.";
    ENVELOPE = "content.envelope", "A definition operation is malformed (missing `kind`, unknown key, ...).";
    UNKNOWN_KIND = "content.unknown_kind", "A definition names a kind the game did not register.";
    BAD_ID = "content.bad_id", "A definition id or alias is not a valid identifier.";
    DUPLICATE_ID = "content.duplicate_id", "`add` of an id that already exists.";
    UNKNOWN_TARGET = "content.unknown_target", "`replace`, `patch` or `remove` of an id that does not exist.";
    PATCH = "content.patch", "A `patch` cannot be applied.";
    CONFLICT = "content.conflict", "Two layers changed the same definition (warning, last layer wins).";
    MISSING_FIELD = "content.missing_field", "A required field is missing.";
    WRONG_TYPE = "content.wrong_type", "A value has the wrong JSON type.";
    UNKNOWN_FIELD = "content.unknown_field", "A field the kind does not declare.";
    INVALID_VALUE = "content.invalid_value", "A value violates the schema in another way (enum, range, length, ...).";
    UNRESOLVED_REF = "content.unresolved_ref", "A reference names an id (or alias) that does not exist.";
    REF_CYCLE = "content.ref_cycle", "References that must be acyclic form a cycle.";
    ALIAS_CONFLICT = "content.alias_conflict", "An alias clashes with an id or another alias.";
    TEXT_KEY = "content.text_key", "A text (localisation) key is malformed.";
    EFFECTS = "content.effects", "An effect list is structurally invalid.";
    CACHE = "content.cache", "A build cache entry was unusable (warning; the build ran uncached).";
    MANIFEST = "content.manifest", "A layer manifest is malformed (unknown key, invalid namespace).";
    NAMESPACE_CONFLICT = "content.namespace_conflict", "Two layers claim one namespace, or a layer adds an id outside its own namespace.";
    TEMPLATE = "content.template", "A template cannot be used (unknown `extends` target, chain too deep, malformed template).";
    TEMPLATE_CYCLE = "content.template_cycle", "Templates extend each other in a cycle.";
    MISSING_TEXT_KEY = "content.missing_text_key", "A text key the content uses is not defined by the localisation tables (warning).";
    UNKNOWN_EVENT = "content.unknown_event", "A rule expression asks `had_event` about an event that does not exist.";
    EVENT_SCOPE = "content.event_scope", "An event or recurring action is scoped to something the rule schema does not declare, or a chain fires an event for a row of another table than the event is scoped to.";
    EVENT_OPTION = "content.event_option", "The options of an event are invalid (too many, a repeated id, an unknown default option).";
    EVENT_TIMING = "content.event_timing", "The timing of an event or recurring action does not fit (`chance` and `mtth` together, a chance on an event only a chain starts, an offset not below the period).";
    EVENT_FORK = "content.event_fork", "Events start each other in a loop that forks (a firing starts two or more events of the loop) and no event of the loop has `once` or a cooldown to bound it.";
    EVENT_LOOP = "content.event_loop", "Events start each other without any delay, forever.";
    INTERNAL = "content.internal", "An invariant of the loader itself failed.";
}

impl Code {
    /// The code text, e.g. `content.missing_field`.
    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// The code of a rule-language error (`rules.type`, ...).
    pub fn from_rules(kind: parva_rules::ErrorKind) -> Code {
        Code(kind.code())
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The error-code catalogue: `(code, description)` for content codes and the
/// rule-language codes content loading passes through, sorted by code.
pub fn catalogue() -> Vec<(&'static str, &'static str)> {
    use parva_rules::ErrorKind;
    let mut entries: Vec<(&'static str, &'static str)> = OWN_CATALOGUE.to_vec();
    for (kind, text) in [
        (
            ErrorKind::Limit,
            "an expression exceeds a rule-language ceiling",
        ),
        (
            ErrorKind::Lex,
            "an expression has an unreadable character or number",
        ),
        (ErrorKind::Syntax, "an expression is not well formed"),
        (
            ErrorKind::UnknownScope,
            "an expression starts with an undeclared scope",
        ),
        (
            ErrorKind::UnknownField,
            "an expression names a column the table lacks",
        ),
        (ErrorKind::Type, "an expression operand has the wrong type"),
        (
            ErrorKind::NotCondition,
            "a condition is not a boolean expression",
        ),
        (
            ErrorKind::NotWritable,
            "an effect writes a column that cannot be written",
        ),
    ] {
        entries.push((kind.code(), text));
    }
    entries.sort_unstable();
    entries
}

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Blocks the build.
    Error,
    /// Reported, does not block.
    Warning,
}

impl Severity {
    /// `error` or `warning`.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// A position in a content file; line and column are 1-based, the column
/// counts characters.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Location {
    /// `<layer>/<path>` of the file.
    pub file: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in characters.
    pub column: u32,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

/// A secondary location with a note, e.g. where the other side of a conflict is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Related {
    /// What the location is.
    pub message: String,
    /// Where.
    pub location: Location,
}

/// One reported problem.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostic {
    /// Where the problem is (`None` for problems without a position, such as a
    /// missing layer).
    pub location: Option<Location>,
    /// Stable code.
    pub code: Code,
    /// Error or warning.
    pub severity: Severity,
    /// What is wrong.
    pub message: String,
    /// A suggested fix.
    pub help: Option<String>,
    /// Other places that matter for this problem.
    pub related: Vec<Related>,
}

impl Diagnostic {
    /// An error without position or help.
    pub fn error(code: Code, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            location: None,
            code,
            severity: Severity::Error,
            message: message.into(),
            help: None,
            related: Vec::new(),
        }
    }

    /// A warning without position or help.
    pub fn warning(code: Code, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Warning,
            ..Diagnostic::error(code, message)
        }
    }

    /// Sets the position.
    #[must_use]
    pub fn at(mut self, location: Option<Location>) -> Diagnostic {
        self.location = location;
        self
    }

    /// Sets the suggested fix.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Diagnostic {
        self.help = Some(help.into());
        self
    }

    /// Adds a related location.
    #[must_use]
    pub fn with_related(
        mut self,
        message: impl Into<String>,
        location: Option<Location>,
    ) -> Diagnostic {
        if let Some(location) = location {
            self.related.push(Related {
                message: message.into(),
                location,
            });
        }
        self
    }

    /// JSON form for tools: `code`, `severity`, `message`, `file`, `line`,
    /// `column`, `help` and `related`.
    pub fn to_json(&self) -> serde_json::Value {
        let (file, line, column) = match &self.location {
            Some(at) => (
                serde_json::Value::String(at.file.clone()),
                serde_json::Value::from(at.line),
                serde_json::Value::from(at.column),
            ),
            None => (
                serde_json::Value::Null,
                serde_json::Value::Null,
                serde_json::Value::Null,
            ),
        };
        serde_json::json!({
            "code": self.code.as_str(),
            "severity": self.severity.as_str(),
            "message": self.message,
            "file": file,
            "line": line,
            "column": column,
            "help": self.help,
            "related": self.related.iter().map(|related| serde_json::json!({
                "message": related.message,
                "file": related.location.file,
                "line": related.location.line,
                "column": related.location.column,
            })).collect::<Vec<_>>(),
        })
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(at) = &self.location {
            write!(f, "{at}: ")?;
        }
        write!(
            f,
            "{}[{}]: {}",
            self.severity.as_str(),
            self.code,
            self.message
        )?;
        if let Some(help) = &self.help {
            write!(f, "\n  = help: {help}")?;
        }
        for related in &self.related {
            write!(f, "\n  = note: {} ({})", related.message, related.location)?;
        }
        Ok(())
    }
}

/// An ordered collection of diagnostics with a cap on how many are kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
    capacity: usize,
    errors: usize,
    dropped: usize,
    suggestion_budget: u64,
    suggestion_spent: u64,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Diagnostics::with_capacity(0)
    }
}

impl Diagnostics {
    /// An empty collection that keeps at most `capacity` entries (counts keep
    /// running past it).
    pub fn with_capacity(capacity: usize) -> Diagnostics {
        Diagnostics {
            items: Vec::new(),
            capacity,
            errors: 0,
            dropped: 0,
            suggestion_budget: crate::limits::MAX_SUGGESTION_WORK,
            suggestion_spent: 0,
        }
    }

    /// An empty collection sized by `limits`: the diagnostic cap and the budget
    /// for "did you mean" work.
    pub fn for_limits(limits: &crate::limits::Limits) -> Diagnostics {
        Diagnostics {
            suggestion_budget: limits.max_suggestion_work,
            ..Diagnostics::with_capacity(limits.max_diagnostics)
        }
    }

    /// Edit-distance work spent on suggestions so far (see
    /// [`Limits::max_suggestion_work`](crate::Limits::max_suggestion_work)).
    pub fn suggestion_work(&self) -> u64 {
        self.suggestion_spent
    }

    /// The candidate closest to `input`, if the suggestion budget allows the
    /// search and a diagnostic with a suggestion would still be kept.
    ///
    /// Work is bounded three ways: inputs and candidates longer than
    /// [`MAX_SUGGEST_LEN`] characters are skipped, candidates whose length
    /// differs too much are skipped without a comparison, and every candidate
    /// examined is charged against one budget for the whole build.
    pub(crate) fn suggest<'a>(
        &mut self,
        input: &str,
        candidates: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        if !self.would_keep(Severity::Error) {
            return None;
        }
        let mut remaining = self.suggestion_budget.saturating_sub(self.suggestion_spent);
        let before = remaining;
        let found = suggest_within(input, candidates, &mut remaining);
        self.suggestion_spent += before - remaining;
        found
    }

    /// Adds a diagnostic.
    pub fn push(&mut self, diagnostic: Diagnostic) {
        if diagnostic.severity == Severity::Error {
            self.errors += 1;
        }
        if self.capacity != 0 && self.items.len() >= self.capacity {
            // A full list never hides an error behind warnings: the error
            // takes the place of the last warning kept.
            let warning = (diagnostic.severity == Severity::Error)
                .then(|| {
                    self.items
                        .iter()
                        .rposition(|item| item.severity == Severity::Warning)
                })
                .flatten();
            if let Some(position) = warning {
                self.items[position] = diagnostic;
            }
            self.dropped += 1;
        } else {
            self.items.push(diagnostic);
        }
    }

    /// Whether a diagnostic of `severity` pushed now would be kept.
    pub(crate) fn would_keep(&self, severity: Severity) -> bool {
        self.capacity == 0
            || self.items.len() < self.capacity
            || (severity == Severity::Error
                && self
                    .items
                    .iter()
                    .any(|item| item.severity == Severity::Warning))
    }

    /// Pushes the diagnostic `build` makes, but only builds it (locations,
    /// messages, suggestions) when it would be kept; a dropped one is only
    /// counted. A flood of errors then costs a counter each, not a lookup each.
    pub(crate) fn push_lazy(&mut self, severity: Severity, build: impl FnOnce() -> Diagnostic) {
        if self.would_keep(severity) {
            self.push(build());
        } else {
            self.count_dropped(severity);
        }
    }

    /// Counts a diagnostic that was not built because it would not be kept.
    pub(crate) fn count_dropped(&mut self, severity: Severity) {
        if severity == Severity::Error {
            self.errors += 1;
        }
        self.dropped += 1;
    }

    /// Whether any error was pushed (even one beyond the cap).
    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }

    /// Number of errors pushed.
    pub fn error_count(&self) -> usize {
        self.errors
    }

    /// Number of diagnostics dropped for exceeding the cap.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The kept diagnostics.
    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    /// Number of kept diagnostics.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether nothing was kept.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The kept errors.
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items
            .iter()
            .filter(|item| item.severity == Severity::Error)
    }

    /// The kept warnings.
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items
            .iter()
            .filter(|item| item.severity == Severity::Warning)
    }

    /// Sorts by file, line, column, code and message so output order does not
    /// depend on the order stages found problems in.
    pub fn sort(&mut self) {
        self.items.sort();
    }

    /// Moves every diagnostic of `other` into `self`.
    pub fn extend(&mut self, other: Diagnostics) {
        let kept_errors = other
            .items
            .iter()
            .filter(|item| item.severity == Severity::Error)
            .count();
        let dropped_errors = other.errors - kept_errors;
        for item in other.items {
            self.push(item);
        }
        self.errors += dropped_errors;
        self.dropped += other.dropped;
    }

    /// JSON array of [`Diagnostic::to_json`].
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Array(self.items.iter().map(Diagnostic::to_json).collect())
    }
}

impl fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, item) in self.items.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "{item}")?;
        }
        if self.dropped > 0 {
            write!(f, "\n... and {} more", self.dropped)?;
        }
        Ok(())
    }
}

/// Distance between character-count checkpoints, in bytes.
const CHECKPOINT_STEP: usize = 256;

struct SourceFile {
    name: String,
    text: String,
    line_starts: Vec<u32>,
    /// `(byte offset, characters before it)` roughly every [`CHECKPOINT_STEP`]
    /// bytes, at character boundaries. A column is then a short count from the
    /// nearest checkpoint, not from the start of the line: a minified file is one
    /// line, and counting from its start for every definition is quadratic.
    checkpoints: Vec<(u32, u32)>,
}

impl SourceFile {
    /// Characters before byte `offset` (a character boundary).
    fn chars_before(&self, offset: usize) -> Option<usize> {
        let slot = self
            .checkpoints
            .partition_point(|&(at, _)| at as usize <= offset)
            .checked_sub(1)?;
        let (at, chars) = self.checkpoints[slot];
        let tail = self.text.get(at as usize..offset)?;
        Some(chars as usize + tail.chars().count())
    }
}

/// The files of one build, so a [`Span`] can be turned into a [`Location`].
#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    /// An empty map.
    pub fn new() -> SourceMap {
        SourceMap::default()
    }

    /// Adds a file and returns its index. `name` is what diagnostics print.
    pub fn add(&mut self, name: impl Into<String>, text: String) -> u32 {
        let mut line_starts = vec![0u32];
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n'
                && let Ok(next) = u32::try_from(index + 1)
            {
                line_starts.push(next);
            }
        }
        let mut checkpoints = vec![(0u32, 0u32)];
        let mut next_checkpoint = CHECKPOINT_STEP;
        for (chars, (index, _)) in text.char_indices().enumerate() {
            if index >= next_checkpoint
                && let (Ok(at), Ok(count)) = (u32::try_from(index), u32::try_from(chars))
            {
                checkpoints.push((at, count));
                next_checkpoint = index + CHECKPOINT_STEP;
            }
        }
        let id = u32::try_from(self.files.len()).unwrap_or(u32::MAX - 1);
        self.files.push(SourceFile {
            name: name.into(),
            text,
            line_starts,
            checkpoints,
        });
        id
    }

    /// Name of a file.
    pub fn name(&self, file: u32) -> Option<&str> {
        self.files.get(file as usize).map(|f| f.name.as_str())
    }

    /// Text of a file.
    pub fn text(&self, file: u32) -> Option<&str> {
        self.files.get(file as usize).map(|f| f.text.as_str())
    }

    /// The text a span covers.
    pub fn slice(&self, span: Span) -> Option<&str> {
        self.text(span.file)?
            .get(span.start as usize..span.end as usize)
    }

    /// `file:line:column` of the start of `span`.
    pub fn location(&self, span: Span) -> Option<Location> {
        self.location_at(span.file, span.start as usize)
    }

    /// `file:line:column` of byte `offset` of `file`.
    pub fn location_at(&self, file: u32, offset: usize) -> Option<Location> {
        let source = self.files.get(file as usize)?;
        let offset = u32::try_from(offset).ok()?;
        let line = match source.line_starts.binary_search(&offset) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        let line_start = *source.line_starts.get(line)? as usize;
        let column = source
            .chars_before(offset as usize)?
            .checked_sub(source.chars_before(line_start)?)?;
        Some(Location {
            file: source.name.clone(),
            line: u32::try_from(line + 1).ok()?,
            column: u32::try_from(column + 1).ok()?,
        })
    }
}

/// Longest input or candidate, in characters, a suggestion is computed for.
pub(crate) const MAX_SUGGEST_LEN: usize = 64;

/// The closest of `candidates` to `input` by edit distance, if it is close
/// enough to be a plausible typo, spending at most `*budget` units: one per
/// candidate looked at plus one per cell of the distance table.
pub(crate) fn suggest_within<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    budget: &mut u64,
) -> Option<&'a str> {
    if input.len() > MAX_SUGGEST_LEN * 4 {
        return None;
    }
    let a: Vec<char> = input.chars().collect();
    if a.len() > MAX_SUGGEST_LEN {
        return None;
    }
    let limit = (a.len() / 3).clamp(1, 3);
    let mut best: Option<(usize, &'a str)> = None;
    for candidate in candidates {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        if candidate == input || candidate.len() > MAX_SUGGEST_LEN * 4 {
            continue;
        }
        // Compare lengths before collecting characters: most candidates differ
        // too much to be a typo and cost nothing further.
        let length = candidate.chars().count();
        if length > MAX_SUGGEST_LEN || length.abs_diff(a.len()) > limit {
            continue;
        }
        let cells = ((a.len() + 1) * (length + 1)) as u64;
        if *budget < cells {
            *budget = 0;
            break;
        }
        *budget -= cells;
        let b: Vec<char> = candidate.chars().collect();
        let distance = edit_distance(&a, &b);
        if distance <= limit && best.is_none_or(|(current, _)| distance < current) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

/// `suggest_within` with a small private budget, for the few call sites that
/// compare against a fixed handful of candidates.
pub(crate) fn suggest_small<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut budget = 16_384;
    suggest_within(input, candidates, &mut budget)
}

/// Optimal string alignment distance: insertions, deletions, substitutions and
/// swaps of neighbouring characters each cost one, so `nmae` is one step from
/// `name`. Memory is three rows, O(|b|).
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current: Vec<usize> = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            let insertion = current[j] + 1;
            let deletion = previous[j + 1] + 1;
            let mut best = substitution.min(insertion).min(deletion);
            if i > 0 && j > 0 && ca == b[j - 1] && a[i - 1] == cb {
                best = best.min(before[j - 1] + 1);
            }
            current[j + 1] = best;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_count_lines_and_characters() {
        let mut map = SourceMap::new();
        let file = map.add("a.jsonc", "{\n  \"é\": 1\n}".to_string());
        let at = map.location_at(file, 2).unwrap();
        assert_eq!((at.line, at.column), (2, 1));
        // `1` follows `  "é": ` which is 8 characters but 9 bytes.
        let at = map.location_at(file, 11).unwrap();
        assert_eq!((at.line, at.column), (2, 9));
    }

    #[test]
    fn columns_match_a_plain_count_across_checkpoints() {
        // Multi-byte characters everywhere, so byte offsets and character counts
        // diverge, over several checkpoint steps and several lines.
        let mut text = String::new();
        for line in 0..40 {
            for index in 0..120 {
                text.push(match (line + index) % 5 {
                    0 => 'é',
                    1 => '漢',
                    2 => '𝄞',
                    _ => 'x',
                });
            }
            text.push('\n');
        }
        let mut map = SourceMap::new();
        let file = map.add("a", text.clone());
        for (offset, _) in text.char_indices().step_by(7) {
            let location = map.location_at(file, offset).unwrap();
            let head = &text[..offset];
            let line_start = head.rfind('\n').map_or(0, |at| at + 1);
            assert_eq!(location.line as usize, head.matches('\n').count() + 1);
            assert_eq!(
                location.column as usize,
                text[line_start..offset].chars().count() + 1,
                "offset {offset}"
            );
        }
    }

    #[test]
    fn suggestions_need_a_close_match() {
        let mut budget = 10_000;
        assert_eq!(
            suggest_within("gold_cost", ["gold_cos", "x"], &mut budget),
            Some("gold_cos")
        );
        assert_eq!(suggest_within("abc", ["xyz"], &mut budget), None);
        assert_eq!(suggest_within("nmae", ["name"], &mut budget), Some("name"));
        assert_eq!(
            suggest_small("transposed", ["trasnposed"]),
            Some("trasnposed")
        );
    }

    #[test]
    fn catalogue_is_sorted_and_unique() {
        let entries = catalogue();
        assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }
}
