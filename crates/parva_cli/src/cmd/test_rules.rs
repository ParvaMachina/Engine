//! `test-rules`: rule unit tests.
//!
//! A test file (JSON with comments) holds tests; each one states a small world,
//! one rule (a `condition`, a `value` expression or a list of `effects`) and
//! what it must give. The rule is compiled against the game's rule schema and
//! evaluated against that world only, so a test needs no simulation:
//!
//! ```jsonc
//! {
//!   "tests": [
//!     {
//!       "name": "a rich open region pays tax",
//!       "world": { "region": { "0": { "wealth": 100, "open": true } } },
//!       "scopes": { "region": 0 },
//!       "condition": "region.open and region.wealth > 50",
//!       "expect": true
//!     },
//!     {
//!       "name": "the harvest event takes grain",
//!       "world": { "region": { "0": { "wealth": 100 } } },
//!       "scopes": { "region": 0 },
//!       "effects": { "from": { "kind": "event", "id": "base:harvest", "field": "/options/0/effects" } },
//!       "expect": { "writes": [ { "target": "region.wealth", "row": 0, "op": "add", "value": -10 } ] }
//!     }
//!   ]
//! }
//! ```
//!
//! A test may also set `now` (`tick`, `year`, `month`, `day`) and `fired`
//! events (`id`, `table`, `row`, `age_days`). A rule written as `{"from": ..}`
//! is read from a content definition, so the test checks the rule the game
//! loads. Numbers are decimals of at most four places.

use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use parva_content::jsonc::{self, Member, Node, NodeValue};
use parva_content::types::EffectDef;
use parva_content::{ContentDb, events::TriggerDef};
use parva_det::fx::{Fx, SCALE};
use parva_rules::{
    Ctx, EffectPlan, MemorySource, Moment, Schema, Ty, Value, WriteOp, compile, compile_effects,
    compile_trigger,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, GameInfo, load_content, path_text, read_file};
use crate::codes;
use crate::game::Game;
use crate::output::{CliError, Done, Render};

/// The largest test file read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most test files of one run.
const MAX_FILES: usize = 256;
/// The most tests of one run.
const MAX_TESTS: usize = 10_000;
/// The most rows, fired events or expected writes of one test.
const MAX_ITEMS: usize = 10_000;
/// How deep test directories are searched.
const MAX_DEPTH: usize = 8;

/// Arguments of `test-rules`.
#[derive(Args, Clone, Debug)]
pub struct TestRulesArgs {
    /// Test files, or directories searched for `.json` and `.jsonc` files.
    #[arg(required = true, value_name = "PATH")]
    pub paths: Vec<PathBuf>,
    /// Content layers, for rules read with `from`.
    #[command(flatten)]
    pub content: ContentArgs,
}

/// Result of `test-rules`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TestRulesResult {
    /// The game.
    pub game: GameInfo,
    /// The test files.
    pub files: Vec<String>,
    /// Number of tests.
    pub total: u32,
    /// Tests that held.
    pub passed: u32,
    /// Tests that did not.
    pub failed: u32,
    /// Every test, in file order.
    pub tests: Vec<TestOutcome>,
}

/// One test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TestOutcome {
    /// Its file.
    pub file: String,
    /// Its name.
    pub name: String,
    /// The line it starts on.
    pub line: u32,
    /// Whether it held.
    pub passed: bool,
    /// Why it did not.
    pub message: Option<String>,
}

impl Render for TestRulesResult {
    fn text(&self) -> String {
        let mut lines: Vec<String> = self
            .tests
            .iter()
            .map(|test| match &test.message {
                None => format!("ok   {}:{} {}", test.file, test.line, test.name),
                Some(message) => {
                    format!("FAIL {}:{} {}: {message}", test.file, test.line, test.name)
                }
            })
            .collect();
        lines.push(format!(
            "{} test(s): {} passed, {} failed",
            self.total, self.passed, self.failed
        ));
        lines.join("\n")
    }
}

/// A literal of a test file.
#[derive(Clone, Debug)]
enum Literal {
    /// The source text of a number.
    Number(String),
    Text(String),
    Bool(bool),
    Null,
}

impl Literal {
    fn shown(&self) -> String {
        match self {
            Literal::Number(text) => text.clone(),
            Literal::Text(text) => format!("\"{text}\""),
            Literal::Bool(flag) => flag.to_string(),
            Literal::Null => "null".to_owned(),
        }
    }

    /// The literal as a value of type `ty`.
    fn value(&self, ty: Ty) -> Result<Value, String> {
        let wrong = |wanted: &str| format!("{} is not {wanted}", self.shown());
        match (ty, self) {
            (Ty::Fx, Literal::Number(text) | Literal::Text(text)) => parse_fx(text)
                .map(Value::Fx)
                .ok_or_else(|| wrong("a number of at most four decimal places within range")),
            (Ty::Fx, _) => Err(wrong("a number")),
            (Ty::Bool, Literal::Bool(flag)) => Ok(Value::Bool(*flag)),
            (Ty::Bool, _) => Err(wrong("true or false")),
            (Ty::Row(_), Literal::Null) => Ok(Value::Row(None)),
            (Ty::Row(_), Literal::Number(text)) => text
                .parse()
                .map(|row| Value::Row(Some(row)))
                .map_err(|_| wrong("a row number")),
            (Ty::Row(_), _) => Err(wrong("a row number or null")),
        }
    }
}

/// `-12.5` as a fixed-point number: digits, at most four after the point.
fn parse_fx(text: &str) -> Option<Fx> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction),
        Some(_) => return None,
        None => (digits, ""),
    };
    let numeric = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || fraction.len() > 4 || !numeric(whole) || !numeric(fraction) {
        return None;
    }
    let whole: i64 = whole.parse().ok()?;
    let padded = format!("{fraction:0<4}");
    let fraction: i64 = padded.parse().ok()?;
    let raw = whole.checked_mul(SCALE)?.checked_add(fraction)?;
    Some(Fx::from_raw(if negative { -raw } else { raw }))
}

/// Where the rule of a test comes from.
#[derive(Clone, Debug)]
enum Source {
    Inline(serde_json::Value),
    Content {
        kind: String,
        id: String,
        field: String,
    },
}

impl Source {
    fn resolve(&self, db: Option<&ContentDb>) -> Result<serde_json::Value, String> {
        match self {
            Source::Inline(value) => Ok(value.clone()),
            Source::Content { kind, id, field } => {
                let db = db.ok_or_else(|| "no content was loaded".to_owned())?;
                let table = db
                    .kind(kind)
                    .ok_or_else(|| format!("content has no kind `{kind}`"))?;
                let definition = table
                    .by_id(id)
                    .ok_or_else(|| format!("content has no {kind} `{id}`"))?;
                definition
                    .data()
                    .pointer(field)
                    .cloned()
                    .ok_or_else(|| format!("{kind} `{id}` has nothing at `{field}`"))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ExpectedWrite {
    target: String,
    row: u32,
    add: bool,
    value: Literal,
}

#[derive(Clone, Debug)]
struct ExpectedEvent {
    id: String,
    row: u32,
    delay_days: u32,
}

#[derive(Clone, Debug)]
enum Subject {
    Condition {
        source: Source,
        expect: bool,
    },
    Value {
        source: Source,
        expect: Literal,
    },
    Effects {
        source: Source,
        writes: Vec<ExpectedWrite>,
        events: Vec<ExpectedEvent>,
    },
}

#[derive(Clone, Debug)]
struct Row {
    table: String,
    row: u32,
    cells: Vec<(String, Literal)>,
}

#[derive(Clone, Debug)]
struct Fired {
    id: String,
    table: String,
    row: u32,
    age_days: u64,
}

#[derive(Clone, Debug)]
struct Case {
    file: String,
    line: u32,
    name: String,
    world: Vec<Row>,
    scopes: Vec<(String, u32)>,
    now: Option<Moment>,
    fired: Vec<Fired>,
    subject: Subject,
}

impl Case {
    fn source(&self) -> &Source {
        match &self.subject {
            Subject::Condition { source, .. }
            | Subject::Value { source, .. }
            | Subject::Effects { source, .. } => source,
        }
    }
}

/// The text of a test file, to say where something is wrong.
struct File {
    path: String,
    text: String,
}

impl File {
    /// The 1-based line and column of a byte offset.
    fn position(&self, offset: usize) -> (u32, u32) {
        let head = self
            .text
            .get(..offset.min(self.text.len()))
            .unwrap_or(&self.text);
        let line = head.matches('\n').count() + 1;
        let column = head
            .rsplit('\n')
            .next()
            .map_or(0, |last| last.chars().count())
            + 1;
        (
            u32::try_from(line).unwrap_or(u32::MAX),
            u32::try_from(column).unwrap_or(u32::MAX),
        )
    }

    fn invalid(&self, offset: usize, message: impl std::fmt::Display) -> CliError {
        let (line, column) = self.position(offset);
        CliError::new(
            codes::RULES_TEST_INVALID,
            format!("{}:{line}:{column}: {message}", self.path),
        )
        .with_details(serde_json::json!({ "file": self.path, "line": line, "column": column }))
    }

    fn at(&self, node: &Node, message: impl std::fmt::Display) -> CliError {
        self.invalid(node.span.start as usize, message)
    }

    /// The members of an object that has no key but those of `keys`.
    fn object<'n>(
        &self,
        node: &'n Node,
        what: &str,
        keys: &[&str],
    ) -> Result<&'n [Member], CliError> {
        let members = node
            .members()
            .ok_or_else(|| self.at(node, format!("{what} must be an object")))?;
        if let Some(unknown) = members
            .iter()
            .find(|member| !keys.contains(&member.key.as_str()))
        {
            return Err(self.invalid(
                unknown.key_span.start as usize,
                format!(
                    "{what} has no key `{}` (it has {})",
                    unknown.key,
                    keys.join(", ")
                ),
            ));
        }
        Ok(members)
    }

    fn get<'n>(&self, node: &'n Node, what: &str, key: &str) -> Result<&'n Node, CliError> {
        node.get(key)
            .ok_or_else(|| self.at(node, format!("{what} needs `{key}`")))
    }

    fn text_of(&self, node: &Node, what: &str) -> Result<String, CliError> {
        node.as_str()
            .map(str::to_owned)
            .ok_or_else(|| self.at(node, format!("{what} must be a string")))
    }

    fn number<T: std::str::FromStr>(&self, node: &Node, what: &str) -> Result<T, CliError> {
        let wrong = || self.at(node, format!("{what} must be a whole number in range"));
        if !matches!(node.value, NodeValue::Number(_)) {
            return Err(wrong());
        }
        self.source_text(node).parse().map_err(|_| wrong())
    }

    fn source_text(&self, node: &Node) -> &str {
        self.text
            .get(node.span.start as usize..node.span.end as usize)
            .unwrap_or_default()
    }

    fn literal(&self, node: &Node) -> Result<Literal, CliError> {
        match &node.value {
            NodeValue::Null => Ok(Literal::Null),
            NodeValue::Bool(flag) => Ok(Literal::Bool(*flag)),
            NodeValue::Number(_) => Ok(Literal::Number(self.source_text(node).to_owned())),
            NodeValue::String(text) => Ok(Literal::Text(text.clone())),
            NodeValue::Array(_) | NodeValue::Object(_) => Err(self.at(
                node,
                "a value must be a number, a string, a boolean or null",
            )),
        }
    }

    fn items<'n>(&self, node: &'n Node, what: &str) -> Result<&'n [Node], CliError> {
        let items = node
            .items()
            .ok_or_else(|| self.at(node, format!("{what} must be an array")))?;
        if items.len() > MAX_ITEMS {
            return Err(self.at(node, format!("{what} has more than {MAX_ITEMS} items")));
        }
        Ok(items)
    }

    fn rows(&self, node: &Node) -> Result<Vec<Row>, CliError> {
        let tables = node
            .members()
            .ok_or_else(|| self.at(node, "`world` must be an object of tables"))?;
        let mut rows = Vec::new();
        for table in tables {
            let entries = table
                .value
                .members()
                .ok_or_else(|| self.at(&table.value, "a table must be an object of rows"))?;
            for entry in entries {
                let row = entry.key.parse().map_err(|_| {
                    self.invalid(
                        entry.key_span.start as usize,
                        format!("`{}` is not a row number", entry.key),
                    )
                })?;
                let cells = entry
                    .value
                    .members()
                    .ok_or_else(|| self.at(&entry.value, "a row must be an object of columns"))?;
                let mut read = Vec::with_capacity(cells.len());
                for cell in cells {
                    read.push((cell.key.clone(), self.literal(&cell.value)?));
                }
                rows.push(Row {
                    table: table.key.clone(),
                    row,
                    cells: read,
                });
                if rows.len() > MAX_ITEMS {
                    return Err(self.at(node, format!("`world` has more than {MAX_ITEMS} rows")));
                }
            }
        }
        Ok(rows)
    }

    fn source(&self, node: &Node) -> Result<Source, CliError> {
        let Some(from) = node.get("from") else {
            return Ok(Source::Inline(node.to_json()));
        };
        self.object(node, "a rule read from content", &["from"])?;
        self.object(from, "`from`", &["kind", "id", "field"])?;
        Ok(Source::Content {
            kind: self.text_of(self.get(from, "`from`", "kind")?, "`kind`")?,
            id: self.text_of(self.get(from, "`from`", "id")?, "`id`")?,
            field: self.text_of(self.get(from, "`from`", "field")?, "`field`")?,
        })
    }

    fn expected_effects(
        &self,
        node: &Node,
    ) -> Result<(Vec<ExpectedWrite>, Vec<ExpectedEvent>), CliError> {
        self.object(node, "`expect` of effects", &["writes", "events"])?;
        let mut writes = Vec::new();
        if let Some(list) = node.get("writes") {
            for item in self.items(list, "`writes`")? {
                self.object(item, "a write", &["target", "row", "op", "value"])?;
                let op = self.get(item, "a write", "op")?;
                let add = match self.text_of(op, "`op`")?.as_str() {
                    "add" => true,
                    "set" => false,
                    _ => return Err(self.at(op, "`op` is `set` or `add`")),
                };
                writes.push(ExpectedWrite {
                    target: self.text_of(self.get(item, "a write", "target")?, "`target`")?,
                    row: self.number(self.get(item, "a write", "row")?, "`row`")?,
                    add,
                    value: self.literal(self.get(item, "a write", "value")?)?,
                });
            }
        }
        let mut events = Vec::new();
        if let Some(list) = node.get("events") {
            for item in self.items(list, "`events`")? {
                self.object(item, "an event", &["id", "row", "delay_days"])?;
                events.push(ExpectedEvent {
                    id: self.text_of(self.get(item, "an event", "id")?, "`id`")?,
                    row: self.number(self.get(item, "an event", "row")?, "`row`")?,
                    delay_days: item
                        .get("delay_days")
                        .map(|node| self.number(node, "`delay_days`"))
                        .transpose()?
                        .unwrap_or(0),
                });
            }
        }
        Ok((writes, events))
    }

    fn subject(&self, test: &Node) -> Result<Subject, CliError> {
        let given: Vec<&str> = ["condition", "value", "effects"]
            .into_iter()
            .filter(|key| test.get(key).is_some())
            .collect();
        let [kind] = given[..] else {
            return Err(self.at(
                test,
                "a test has exactly one of `condition`, `value` and `effects`",
            ));
        };
        let rule = self.source(self.get(test, "a test", kind)?)?;
        let expect = self.get(test, "a test", "expect")?;
        Ok(match kind {
            "condition" => Subject::Condition {
                source: rule,
                expect: match expect.value {
                    NodeValue::Bool(flag) => flag,
                    _ => return Err(self.at(expect, "a condition expects true or false")),
                },
            },
            "value" => Subject::Value {
                source: rule,
                expect: self.literal(expect)?,
            },
            _ => {
                let (writes, events) = self.expected_effects(expect)?;
                Subject::Effects {
                    source: rule,
                    writes,
                    events,
                }
            }
        })
    }

    fn case(&self, test: &Node) -> Result<Case, CliError> {
        self.object(
            test,
            "a test",
            &[
                "name",
                "world",
                "scopes",
                "now",
                "fired",
                "condition",
                "value",
                "effects",
                "expect",
            ],
        )?;
        let name = self.text_of(self.get(test, "a test", "name")?, "`name`")?;
        let world = test
            .get("world")
            .map(|node| self.rows(node))
            .transpose()?
            .unwrap_or_default();
        let mut scopes = Vec::new();
        if let Some(node) = test.get("scopes") {
            let members = node
                .members()
                .ok_or_else(|| self.at(node, "`scopes` must be an object"))?;
            for member in members {
                scopes.push((
                    member.key.clone(),
                    self.number(&member.value, "a scope row")?,
                ));
            }
        }
        let now = match test.get("now") {
            None => None,
            Some(node) => {
                self.object(node, "`now`", &["tick", "year", "month", "day"])?;
                let field = |key: &str| self.get(node, "`now`", key);
                Some(Moment {
                    tick: self.number(field("tick")?, "`tick`")?,
                    year: self.number(field("year")?, "`year`")?,
                    month: self.number(field("month")?, "`month`")?,
                    day: self.number(field("day")?, "`day`")?,
                })
            }
        };
        let mut fired = Vec::new();
        if let Some(node) = test.get("fired") {
            for item in self.items(node, "`fired`")? {
                self.object(item, "a fired event", &["id", "table", "row", "age_days"])?;
                let field = |key: &str| self.get(item, "a fired event", key);
                fired.push(Fired {
                    id: self.text_of(field("id")?, "`id`")?,
                    table: self.text_of(field("table")?, "`table`")?,
                    row: self.number(field("row")?, "`row`")?,
                    age_days: self.number(field("age_days")?, "`age_days`")?,
                });
            }
        }
        Ok(Case {
            file: self.path.clone(),
            line: self.position(test.span.start as usize).0,
            name,
            world,
            scopes,
            now,
            fired,
            subject: self.subject(test)?,
        })
    }

    fn cases(&self) -> Result<Vec<Case>, CliError> {
        let root =
            jsonc::parse(&self.text, 0, &parva_content::Limits::default()).map_err(|issues| {
                let first = issues.first();
                self.invalid(
                    first.map_or(0, |issue| issue.offset),
                    first.map_or("not a JSON document", |issue| issue.message.as_str()),
                )
            })?;
        self.object(&root, "a test file", &["tests"])?;
        let tests = self.items(self.get(&root, "a test file", "tests")?, "`tests`")?;
        tests.iter().map(|test| self.case(test)).collect()
    }
}

fn unreadable(path: &Path, error: &std::io::Error) -> CliError {
    CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
}

fn too_many_files() -> CliError {
    CliError::new(
        codes::RULES_TEST_INVALID,
        format!("more than {MAX_FILES} test files"),
    )
}

/// The `.json` and `.jsonc` files below `dir`, in name order; links are skipped.
fn search(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) -> Result<(), CliError> {
    let mut entries = fs::read_dir(dir)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| unreadable(dir, &error))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let kind = entry
            .file_type()
            .map_err(|error| unreadable(&entry.path(), &error))?;
        let path = entry.path();
        if kind.is_dir() && depth < MAX_DEPTH {
            search(&path, depth + 1, files)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "json" || extension == "jsonc")
        {
            if files.len() >= MAX_FILES {
                return Err(too_many_files());
            }
            files.push(path);
        }
    }
    Ok(())
}

fn test_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, CliError> {
    let mut files = Vec::new();
    for path in paths {
        let meta = fs::metadata(path).map_err(|error| unreadable(path, &error))?;
        if meta.is_dir() {
            search(path, 0, &mut files)?;
        } else if files.len() >= MAX_FILES {
            return Err(too_many_files());
        } else {
            files.push(path.clone());
        }
    }
    Ok(files)
}

fn read_cases(files: &[PathBuf]) -> Result<Vec<Case>, CliError> {
    let mut cases = Vec::new();
    for path in files {
        let bytes = read_file(path, MAX_FILE_BYTES).map_err(|mut error| {
            if error.code != codes::IO_READ {
                error.code = codes::RULES_TEST_INVALID;
            }
            error
        })?;
        let file = File {
            path: path_text(path),
            text: String::from_utf8(bytes).map_err(|_| {
                CliError::new(
                    codes::RULES_TEST_INVALID,
                    format!("{}: the file is not valid UTF-8", path.display()),
                )
            })?,
        };
        cases.extend(file.cases()?);
        if cases.len() > MAX_TESTS {
            return Err(CliError::new(
                codes::RULES_TEST_INVALID,
                format!("more than {MAX_TESTS} tests"),
            ));
        }
    }
    if cases.is_empty() {
        return Err(CliError::new(
            codes::RULES_TEST_INVALID,
            "no rule test was found",
        ));
    }
    Ok(cases)
}

/// The world a test states.
fn world(case: &Case, schema: &Schema) -> Result<MemorySource, String> {
    let table = |name: &str| {
        schema
            .table_index(name)
            .and_then(|index| schema.table(index).map(|meta| (index, meta)))
            .ok_or_else(|| format!("the rules know no table `{name}`"))
    };
    let mut source = MemorySource::new();
    for row in &case.world {
        let (index, meta) = table(&row.table)?;
        source.add_row(meta.name, row.row);
        for (name, literal) in &row.cells {
            let Some((column, Some(ty))) = schema.column(index, name) else {
                return Err(format!(
                    "the rules cannot read a column `{}.{name}`",
                    row.table
                ));
            };
            let value = literal
                .value(ty)
                .map_err(|problem| format!("`{}.{name}`: {problem}", row.table))?;
            match value {
                Value::Fx(value) => source.set_fx(meta.name, column.name, row.row, value),
                Value::Bool(value) => source.set_bool(meta.name, column.name, row.row, value),
                Value::Row(value) => source.set_row(meta.name, column.name, row.row, value),
            }
        }
    }
    for fired in &case.fired {
        let (_, meta) = table(&fired.table)?;
        source.set_event_age(&fired.id, meta.name, fired.row, fired.age_days);
    }
    if let Some(now) = case.now {
        source.set_moment(now);
    }
    Ok(source)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn compare_lists(what: &str, expected: &[String], actual: &[String]) -> Option<String> {
    let list = |items: &[String]| {
        if items.is_empty() {
            "none".to_owned()
        } else {
            items.join(", ")
        }
    };
    (expected != actual).then(|| {
        format!(
            "expected {what} [{}], got [{}]",
            list(expected),
            list(actual)
        )
    })
}

fn write_line(add: bool, target: &str, row: u32, value: Value) -> String {
    let op = if add { "add" } else { "set" };
    format!("{op} {target}[{row}] {value}")
}

fn expected_write(write: &ExpectedWrite, schema: &Schema) -> Result<String, String> {
    let unknown = || format!("`{}` is not a column the rules know", write.target);
    let (table, column) = write.target.split_once('.').ok_or_else(unknown)?;
    let index = schema.table_index(table).ok_or_else(unknown)?;
    let Some((_, Some(ty))) = schema.column(index, column) else {
        return Err(unknown());
    };
    let value = write
        .value
        .value(ty)
        .map_err(|problem| format!("`{}`: {problem}", write.target))?;
    Ok(write_line(write.add, &write.target, write.row, value))
}

fn planned_lines(plan: &EffectPlan) -> (Vec<String>, Vec<String>) {
    let writes = plan
        .writes
        .iter()
        .map(|write| {
            write_line(
                matches!(write.op, WriteOp::Add),
                &write.column.to_string(),
                write.row,
                write.value,
            )
        })
        .collect();
    let events = plan
        .events
        .iter()
        .map(|event| event_line(&event.id, event.row, event.delay_days))
        .collect();
    (writes, events)
}

fn event_line(id: &str, row: u32, delay_days: u32) -> String {
    format!("{id} for row {row} after {delay_days} day(s)")
}

/// Evaluates a test: `Ok` when the rule gives what the test expects.
fn evaluate(case: &Case, schema: &Schema, db: Option<&ContentDb>) -> Result<(), String> {
    let rule = case.source().resolve(db)?;
    let source = world(case, schema)?;
    let mut bindings = vec![None; schema.scope_count()];
    for (name, row) in &case.scopes {
        let index = schema
            .scope_index(name)
            .ok_or_else(|| format!("the rules know no scope `{name}`"))?;
        if let Some(binding) = bindings.get_mut(index) {
            *binding = Some(*row);
        }
    }
    let ctx = Ctx::new(&source, &bindings);
    match &case.subject {
        Subject::Condition { expect, .. } => {
            let definition: TriggerDef = serde_json::from_value(rule)
                .map_err(|_| "`condition` is not a trigger".to_owned())?;
            let trigger = compile_trigger(&definition.to_spec(), schema)
                .map_err(|error| format!("{}: {}", error.location, error.error))?;
            let holds = trigger.evaluate(&ctx).holds;
            if holds == *expect {
                return Ok(());
            }
            let mut message = format!("expected {expect}, got {holds}");
            if *expect {
                let explained = trigger.explain(&ctx);
                let unmet: Vec<String> = explained
                    .unmet()
                    .into_iter()
                    .map(|node| format!("{} = {}", one_line(&node.text), node.value))
                    .collect();
                if !unmet.is_empty() {
                    message.push_str(&format!("; not met: {}", unmet.join(", ")));
                }
            }
            Err(message)
        }
        Subject::Value { expect, .. } => {
            let text = rule
                .as_str()
                .ok_or_else(|| "`value` is an expression (a string)".to_owned())?;
            let program = compile(text, schema).map_err(|error| error.to_string())?;
            let expected = expect.value(program.ty())?;
            let actual = program.eval(&ctx);
            if actual == expected {
                Ok(())
            } else {
                Err(format!("expected {expected}, got {actual}"))
            }
        }
        Subject::Effects { writes, events, .. } => {
            let definitions: Vec<EffectDef> = serde_json::from_value(rule)
                .map_err(|_| "`effects` is not a list of effects".to_owned())?;
            let specs: Vec<_> = definitions.iter().map(EffectDef::to_spec).collect();
            let program = compile_effects(&specs, schema)
                .map_err(|error| format!("{}: {}", error.location, error.error))?;
            let (actual_writes, actual_events) = planned_lines(&program.plan_full(&ctx));
            let expected_writes = writes
                .iter()
                .map(|write| expected_write(write, schema))
                .collect::<Result<Vec<_>, _>>()?;
            let expected_events: Vec<String> = events
                .iter()
                .map(|event| event_line(&event.id, event.row, event.delay_days))
                .collect();
            let problems: Vec<String> = [
                compare_lists("writes", &expected_writes, &actual_writes),
                compare_lists("events", &expected_events, &actual_events),
            ]
            .into_iter()
            .flatten()
            .collect();
            if problems.is_empty() {
                Ok(())
            } else {
                Err(problems.join("; "))
            }
        }
    }
}

fn execute(game: &dyn Game, args: &TestRulesArgs) -> Result<TestRulesResult, CliError> {
    let files = test_files(&args.paths)?;
    let cases = read_cases(&files)?;
    let compiler = game
        .content_compiler()
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("content compiler: {error}")))?;
    let needs_content = cases
        .iter()
        .any(|case| matches!(case.source(), Source::Content { .. }));
    let content = needs_content
        .then(|| load_content(game, &args.content))
        .transpose()?;
    let tests: Vec<TestOutcome> = cases
        .iter()
        .map(|case| {
            let outcome = evaluate(case, compiler.rules(), content.as_ref().map(|c| &c.db));
            TestOutcome {
                file: case.file.clone(),
                name: case.name.clone(),
                line: case.line,
                passed: outcome.is_ok(),
                message: outcome.err(),
            }
        })
        .collect();
    let count = |passed: bool| {
        u32::try_from(tests.iter().filter(|test| test.passed == passed).count()).unwrap_or(u32::MAX)
    };
    Ok(TestRulesResult {
        game: GameInfo::of(game),
        files: files.iter().map(|path| path_text(path)).collect(),
        total: u32::try_from(tests.len()).unwrap_or(u32::MAX),
        passed: count(true),
        failed: count(false),
        tests,
    })
}

/// Runs `test-rules`.
pub fn run(game: &dyn Game, args: &TestRulesArgs) -> Done<TestRulesResult> {
    match execute(game, args) {
        Ok(result) if result.failed == 0 => Done::ok(result),
        Ok(result) => {
            let message = format!("{} of {} rule test(s) failed", result.failed, result.total);
            Done::failed_with(result, CliError::new(codes::RULES_TEST_FAILED, message))
        }
        Err(error) => Done::failed(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_parse_exactly() {
        assert_eq!(parse_fx("12"), Some(Fx::from_int(12)));
        assert_eq!(parse_fx("-0.5"), Some(Fx::from_raw(-5_000)));
        assert_eq!(parse_fx("1.2345"), Some(Fx::from_raw(12_345)));
        for wrong in [
            "",
            "-",
            "1.",
            ".5",
            "1.23456",
            "1e3",
            "+1",
            "0x10",
            "9999999999999999999",
        ] {
            assert_eq!(parse_fx(wrong), None, "{wrong}");
        }
    }
}
