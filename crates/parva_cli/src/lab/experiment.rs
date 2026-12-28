//! The experiment file: what a laboratory run measures.
//!
//! ```jsonc
//! {
//!   "name": "default-balance",
//!   "years": 150,
//!   "seeds": { "from": 1, "count": 200 },
//!   "sample_every_years": 10,
//!   "metrics": [
//!     { "id": "treasury-max", "table": "country", "value": "country.treasury", "fold": "max" },
//!     { "id": "unstable", "table": "country", "where": "country.stability < 20", "fold": "count" }
//!   ],
//!   "expect": [ { "metric": "unstable", "at": "end", "stat": "p95", "max": 10 } ],
//!   "memory": { "warmup_years": 50, "max_bytes_per_century": 8388608 }
//! }
//! ```
//!
//! The file is read strictly: an unknown key, a wrong type or a bad expression
//! is `lab.invalid_experiment`, reported as `file:line:column` before anything
//! runs or is written; a file that is too large or not UTF-8 is refused as a
//! whole, with the file alone and no `details`. `where` and `value` are
//! rule-language expressions with the metric's table as their scope; they are
//! compiled against the tables of the game's world and the `engine` table of
//! the simulation's counters ([`sample`](super::sample)).

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::Path;

use parva_content::jsonc::{self, Member, Node, NodeValue};
use parva_det::Fx;
use serde::{Deserialize, Serialize};

use super::memory::MIN_FIT_SAMPLES;
use crate::cmd::run::MAX_YEARS;
use crate::codes;
use crate::output::CliError;

/// The largest experiment file.
const MAX_FILE_BYTES: u64 = 1 << 20;
/// The most seeds of one experiment.
const MAX_SEEDS: u64 = 100_000;
/// The most sample points of a series.
const MAX_SAMPLES: u64 = 1_001;
/// The most metrics of one experiment.
const MAX_METRICS: usize = 64;
/// The most expectations of one experiment.
const MAX_EXPECTATIONS: usize = 256;
/// The most values an experiment may produce: seeds times sample points times
/// metrics.
const MAX_VALUES: u64 = 20_000_000;
/// The longest name or metric id.
const MAX_NAME: usize = 64;

/// The seeds of an experiment: `from`, `from + 1`, ...
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seeds {
    /// The first seed.
    pub(crate) from: u64,
    /// How many.
    pub(crate) count: u64,
}

impl Seeds {
    /// Every seed, in order.
    pub(crate) fn iter(self) -> impl Iterator<Item = u64> {
        (0..self.count).map(move |offset| self.from.saturating_add(offset))
    }

    /// Whether `seed` is one of them.
    pub(crate) fn contains(self, seed: u64) -> bool {
        seed.checked_sub(self.from)
            .is_some_and(|offset| offset < self.count)
    }
}

/// How the values of the rows become one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Fold {
    /// The sum of `value`.
    Sum,
    /// The number of rows.
    Count,
    /// The mean of `value`, truncated toward zero.
    Mean,
    /// The least `value`.
    Min,
    /// The greatest `value`.
    Max,
}

/// One measured quantity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Metric {
    /// Its name in the output.
    pub(crate) id: String,
    /// The table whose rows are folded.
    pub(crate) table: String,
    /// The condition a row must satisfy.
    #[serde(rename = "where")]
    pub(crate) filter: Option<String>,
    /// The number taken from a row; absent for [`Fold::Count`].
    pub(crate) value: Option<String>,
    /// How the numbers become one.
    pub(crate) fold: Fold,
}

/// The sample an expectation looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum At {
    /// The sample after this many years.
    Year(u32),
    /// The last sample, written `"end"`.
    End(End),
}

/// The word `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum End {
    /// `"end"`.
    #[serde(rename = "end")]
    End,
}

/// The statistic over the seeds an expectation bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Stat {
    /// The least value.
    Min,
    /// 5th percentile.
    P5,
    /// 25th percentile.
    P25,
    /// Median.
    P50,
    /// 75th percentile.
    P75,
    /// 95th percentile.
    P95,
    /// The greatest value.
    Max,
    /// The mean.
    Mean,
}

/// A bound the distribution of a metric is expected to hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expectation {
    /// The metric's id.
    pub(crate) metric: String,
    /// Which sample.
    pub(crate) at: At,
    /// Which statistic.
    pub(crate) stat: Stat,
    /// The least it may be, as decimal text.
    pub(crate) min: Option<String>,
    /// The most it may be, as decimal text.
    pub(crate) max: Option<String>,
}

/// The gate of a soak on the growth of the resident set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryGate {
    /// The samples before this year are left out of the slope.
    pub(crate) warmup_years: u32,
    /// The most the resident set may grow in 100 years.
    pub(crate) max_bytes_per_century: u64,
}

/// An experiment, as `manifest.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Experiment {
    /// Its name.
    pub(crate) name: String,
    /// Simulated years of every run.
    pub(crate) years: u32,
    /// The seeds.
    pub(crate) seeds: Seeds,
    /// Years between two samples.
    pub(crate) sample_every_years: u32,
    /// What is measured.
    pub(crate) metrics: Vec<Metric>,
    /// What is expected of it.
    pub(crate) expect: Vec<Expectation>,
    /// What is expected of the memory of a soak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory: Option<MemoryGate>,
}

impl Experiment {
    /// The years after which the series are sampled: the start, every
    /// `sample_every_years`, and the end.
    pub(crate) fn sample_years(&self) -> Vec<u32> {
        let step = self.sample_every_years.max(1) as usize;
        let mut years: Vec<u32> = (0..=self.years).step_by(step).collect();
        if years.last() != Some(&self.years) {
            years.push(self.years);
        }
        years
    }
}

/// Whether `id` can name a metric: also a column name of `series.csv`.
fn is_metric_id(id: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    !id.is_empty() && id.len() <= MAX_NAME && id.chars().all(plain)
}

impl Experiment {
    /// Whether an experiment that was not read from its file, as the one of a
    /// `manifest.json`, keeps to what [`Document::read`] allows. What is made
    /// of its runs is bounded by this.
    pub(crate) fn is_within_limits(&self) -> bool {
        let seeds = self.seeds;
        if self.name.is_empty()
            || self.name.chars().count() > MAX_NAME
            || !(1..=MAX_YEARS).contains(&self.years)
            || !(1..=self.years).contains(&self.sample_every_years)
            || !(1..=MAX_SEEDS).contains(&seeds.count)
            || seeds.from.checked_add(seeds.count - 1).is_none()
            || self.metrics.len() > MAX_METRICS
            || self.expect.len() > MAX_EXPECTATIONS
        {
            return false;
        }
        // The years and the step are bounded now, so the samples can be listed.
        let years = self.sample_years();
        let samples = years.len() as u64;
        let mut ids = BTreeSet::new();
        let metrics = self
            .metrics
            .iter()
            .all(|metric| is_metric_id(&metric.id) && ids.insert(metric.id.as_str()));
        let memory = self.memory.is_none_or(|gate| {
            years
                .iter()
                .filter(|&&year| year >= gate.warmup_years)
                .count()
                >= MIN_FIT_SAMPLES
        });
        memory
            && samples <= MAX_SAMPLES
            && seeds
                .count
                .saturating_mul(samples)
                .saturating_mul(self.metrics.len() as u64)
                <= MAX_VALUES
            && metrics
            && self.expect.iter().all(|expectation| {
                let bound = |text: &Option<String>| {
                    text.as_deref()
                        .is_none_or(|text| parse_decimal(text).is_some())
                };
                ids.contains(expectation.metric.as_str())
                    && match expectation.at {
                        At::Year(year) => years.contains(&year),
                        At::End(_) => true,
                    }
                    && (expectation.min.is_some() || expectation.max.is_some())
                    && bound(&expectation.min)
                    && bound(&expectation.max)
            })
    }
}

/// Where the strings of a metric are in the file, as byte offsets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MetricPlace {
    /// The table name.
    pub(crate) table: usize,
    /// The `where` string.
    pub(crate) filter: Option<usize>,
    /// The `value` string.
    pub(crate) value: Option<usize>,
}

/// An experiment file that was read.
pub(crate) struct Document {
    /// The experiment.
    pub(crate) experiment: Experiment,
    /// Where each metric's strings are, in the order of the metrics.
    pub(crate) places: Vec<MetricPlace>,
    source: Source,
}

/// The text of a file, for positions.
struct Source {
    file: String,
    text: String,
}

impl Source {
    /// 1-based line and column (in characters) of the byte at `offset`.
    fn position(&self, offset: usize) -> (usize, usize) {
        let mut end = offset.min(self.text.len());
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        let head = &self.text[..end];
        let line = head.matches('\n').count() + 1;
        let start = head.rfind('\n').map_or(0, |index| index + 1);
        (line, head[start..].chars().count() + 1)
    }

    fn error(&self, offset: usize, message: &str) -> CliError {
        let (line, column) = self.position(offset);
        CliError::new(
            codes::LAB_INVALID_EXPERIMENT,
            format!("{}:{line}:{column}: {message}", self.file),
        )
        .with_details(serde_json::json!({
            "file": self.file,
            "line": line,
            "column": column,
            "message": message,
        }))
    }
}

/// The offset in `literal` (a JSON string with its quotes) of the byte that
/// decodes to byte `decoded` of the string.
fn offset_in_literal(literal: &str, decoded: usize) -> usize {
    let mut chars = literal.char_indices().skip(1).peekable();
    let mut seen = 0;
    while let Some(&(at, c)) = chars.peek() {
        if seen >= decoded {
            return at;
        }
        chars.next();
        if c != '\\' {
            seen += c.len_utf8();
            continue;
        }
        let Some((_, escape)) = chars.next() else {
            break;
        };
        if escape != 'u' {
            seen += 1;
            continue;
        }
        let hex: String = chars.by_ref().take(4).map(|(_, digit)| digit).collect();
        let unit = u32::from_str_radix(&hex, 16).unwrap_or(0);
        seen += match unit {
            // Each half of a surrogate pair stands for half of its four bytes.
            0xD800..=0xDFFF => 2,
            _ => char::from_u32(unit).map_or(1, char::len_utf8),
        };
    }
    literal.len().saturating_sub(1)
}

impl Document {
    /// Reads and checks the experiment file at `path`.
    pub(crate) fn read(path: &Path) -> Result<Document, CliError> {
        let file = path.display().to_string();
        let unreadable =
            |error: std::io::Error| CliError::new(codes::IO_READ, format!("{file}: {error}"));
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(unreadable)?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        let invalid = |problem: &str| {
            CliError::new(codes::LAB_INVALID_EXPERIMENT, format!("{file}: {problem}"))
        };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(invalid(&format!(
                "the file is larger than {MAX_FILE_BYTES} bytes"
            )));
        }
        let mut text =
            String::from_utf8(bytes).map_err(|_| invalid("the file is not valid UTF-8"))?;
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        Document::parse(file, text)
    }

    fn parse(file: String, text: String) -> Result<Document, CliError> {
        let source = Source { file, text };
        let root =
            jsonc::parse(&source.text, 0, &parva_content::Limits::default()).map_err(|issues| {
                let first = issues.first();
                source.error(
                    first.map_or(0, |issue| issue.offset),
                    first.map_or("not a JSON document", |issue| issue.message.as_str()),
                )
            })?;
        let (experiment, places) = Reader { source: &source }.experiment(&root)?;
        Ok(Document {
            experiment,
            places,
            source,
        })
    }

    /// An error about what stands at byte `offset` of the file.
    pub(crate) fn error(&self, offset: usize, message: &str) -> CliError {
        self.source.error(offset, message)
    }

    /// The error for the expression `expression` of the string at byte `offset`
    /// that the rule language refuses.
    pub(crate) fn expression_error(
        &self,
        offset: usize,
        expression: &str,
        error: &parva_rules::Error,
    ) -> CliError {
        let literal = self.source.text.get(offset..).unwrap_or_default();
        let at = offset + offset_in_literal(literal, error.span.start.min(expression.len()));
        let mut failure = self.source.error(at, &error.message);
        if let Some(details) = failure.details.as_mut() {
            details["rule_code"] = error.kind.code().into();
        }
        failure
    }
}

fn start(node: &Node) -> usize {
    node.span.start as usize
}

struct Reader<'a> {
    source: &'a Source,
}

impl Reader<'_> {
    fn error(&self, node: &Node, message: impl AsRef<str>) -> CliError {
        self.source.error(start(node), message.as_ref())
    }

    /// The members of `node`, an object with no other keys than `known`.
    fn object<'n>(
        &self,
        node: &'n Node,
        what: &str,
        known: &[&str],
    ) -> Result<&'n [Member], CliError> {
        let members = node
            .members()
            .ok_or_else(|| self.error(node, format!("{what} must be an object")))?;
        if let Some(unknown) = members
            .iter()
            .find(|member| !known.contains(&member.key.as_str()))
        {
            return Err(self.source.error(
                unknown.key_span.start as usize,
                &format!(
                    "{what} has no key `{}`; its keys are {}",
                    unknown.key,
                    known.join(", ")
                ),
            ));
        }
        Ok(members)
    }

    fn get<'n>(&self, node: &'n Node, what: &str, key: &str) -> Result<&'n Node, CliError> {
        node.get(key)
            .ok_or_else(|| self.error(node, format!("{what} needs the key `{key}`")))
    }

    fn items<'n>(&self, node: &'n Node, what: &str, most: usize) -> Result<&'n [Node], CliError> {
        let items = node
            .items()
            .ok_or_else(|| self.error(node, format!("{what} must be an array")))?;
        if items.len() > most {
            return Err(self.error(node, format!("{what} has more than {most} entries")));
        }
        Ok(items)
    }

    fn text<'n>(&self, node: &'n Node, what: &str) -> Result<&'n str, CliError> {
        node.as_str()
            .ok_or_else(|| self.error(node, format!("{what} must be a string")))
    }

    fn integer(&self, node: &Node, what: &str, least: u64, most: u64) -> Result<u64, CliError> {
        let number = match &node.value {
            NodeValue::Number(number) => number.as_u64(),
            _ => None,
        };
        number
            .filter(|value| (least..=most).contains(value))
            .ok_or_else(|| {
                self.error(
                    node,
                    format!("{what} must be a whole number from {least} to {most}"),
                )
            })
    }

    /// A string of an enum of the format.
    fn word<T: for<'de> Deserialize<'de>>(
        &self,
        node: &Node,
        what: &str,
        words: &str,
    ) -> Result<T, CliError> {
        serde_json::from_value(node.to_json())
            .map_err(|_| self.error(node, format!("{what} must be {words}")))
    }

    fn experiment(&self, root: &Node) -> Result<(Experiment, Vec<MetricPlace>), CliError> {
        const WHAT: &str = "an experiment";
        self.object(
            root,
            WHAT,
            &[
                "name",
                "years",
                "seeds",
                "sample_every_years",
                "metrics",
                "expect",
                "memory",
            ],
        )?;
        let name_node = self.get(root, WHAT, "name")?;
        let name = self.text(name_node, "`name`")?;
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(self.error(
                name_node,
                format!("`name` must have 1 to {MAX_NAME} characters"),
            ));
        }
        let years_node = self.get(root, WHAT, "years")?;
        let years = self.integer(years_node, "`years`", 1, u64::from(MAX_YEARS))?;
        let seeds = self.seeds(self.get(root, WHAT, "seeds")?)?;
        let every = match root.get("sample_every_years") {
            Some(node) => self.integer(node, "`sample_every_years`", 1, years)?,
            None => years,
        };
        let samples = years / every + 1 + u64::from(years % every != 0);
        if samples > MAX_SAMPLES {
            return Err(self.error(
                root.get("sample_every_years").unwrap_or(years_node),
                format!("a series has {samples} samples, more than {MAX_SAMPLES}"),
            ));
        }
        let mut experiment = Experiment {
            name: name.to_owned(),
            years: u32::try_from(years).unwrap_or(MAX_YEARS),
            seeds,
            sample_every_years: u32::try_from(every).unwrap_or(MAX_YEARS),
            metrics: Vec::new(),
            expect: Vec::new(),
            memory: None,
        };
        let mut places = Vec::new();
        if let Some(node) = root.get("metrics") {
            let mut ids = BTreeSet::new();
            for item in self.items(node, "`metrics`", MAX_METRICS)? {
                let (metric, place) = self.metric(item)?;
                if !ids.insert(metric.id.clone()) {
                    let id = item.get("id").unwrap_or(item);
                    return Err(self.error(id, format!("`{}` is defined twice", metric.id)));
                }
                experiment.metrics.push(metric);
                places.push(place);
            }
            let values = seeds
                .count
                .saturating_mul(samples)
                .saturating_mul(experiment.metrics.len() as u64);
            if values > MAX_VALUES {
                return Err(self.error(
                    node,
                    format!(
                        "seeds times samples times metrics is {values}, more than {MAX_VALUES}"
                    ),
                ));
            }
        }
        if let Some(node) = root.get("expect") {
            for item in self.items(node, "`expect`", MAX_EXPECTATIONS)? {
                let expectation = self.expectation(item, &experiment)?;
                experiment.expect.push(expectation);
            }
        }
        if let Some(node) = root.get("memory") {
            experiment.memory = Some(self.memory_gate(node, &experiment)?);
        }
        Ok((experiment, places))
    }

    fn memory_gate(&self, node: &Node, experiment: &Experiment) -> Result<MemoryGate, CliError> {
        const WHAT: &str = "`memory`";
        self.object(node, WHAT, &["warmup_years", "max_bytes_per_century"])?;
        let warmup_node = self.get(node, WHAT, "warmup_years")?;
        let warmup = self.integer(
            warmup_node,
            "`warmup_years`",
            0,
            u64::from(experiment.years),
        )?;
        let warmup = u32::try_from(warmup).unwrap_or(MAX_YEARS);
        let fitted = experiment
            .sample_years()
            .into_iter()
            .filter(|&year| year >= warmup)
            .count();
        if fitted < MIN_FIT_SAMPLES {
            return Err(self.error(
                warmup_node,
                format!(
                    "the growth needs {MIN_FIT_SAMPLES} samples from year {warmup} on, the series \
                     has {fitted}"
                ),
            ));
        }
        let max_bytes_per_century = self.integer(
            self.get(node, WHAT, "max_bytes_per_century")?,
            "`max_bytes_per_century`",
            0,
            u64::MAX,
        )?;
        Ok(MemoryGate {
            warmup_years: warmup,
            max_bytes_per_century,
        })
    }

    fn seeds(&self, node: &Node) -> Result<Seeds, CliError> {
        const WHAT: &str = "`seeds`";
        self.object(node, WHAT, &["from", "count"])?;
        let count = self.integer(self.get(node, WHAT, "count")?, "`count`", 1, MAX_SEEDS)?;
        let from = match node.get("from") {
            Some(from) => self.integer(from, "`from`", 0, u64::MAX - (count - 1))?,
            None => 1,
        };
        Ok(Seeds { from, count })
    }

    fn metric(&self, node: &Node) -> Result<(Metric, MetricPlace), CliError> {
        const WHAT: &str = "a metric";
        self.object(node, WHAT, &["id", "table", "where", "value", "fold"])?;
        let id_node = self.get(node, WHAT, "id")?;
        let id = self.text(id_node, "`id`")?;
        if !is_metric_id(id) {
            return Err(self.error(
                id_node,
                format!("`id` must be 1 to {MAX_NAME} of `A-Z a-z 0-9 _ - .`"),
            ));
        }
        let table_node = self.get(node, WHAT, "table")?;
        let table = self.text(table_node, "`table`")?;
        let fold_node = self.get(node, WHAT, "fold")?;
        let fold: Fold = self.word(fold_node, "`fold`", "sum, count, mean, min or max")?;
        let filter = node.get("where");
        let value = node.get("value");
        match value {
            Some(value) if fold == Fold::Count => {
                return Err(self.error(value, "`count` counts rows and takes no `value`"));
            }
            None if fold != Fold::Count => {
                return Err(self.error(fold_node, "this fold needs the key `value`"));
            }
            _ => {}
        }
        let owned = |node: Option<&Node>, what: &str| {
            node.map(|node| self.text(node, what).map(str::to_owned))
                .transpose()
        };
        Ok((
            Metric {
                id: id.to_owned(),
                table: table.to_owned(),
                filter: owned(filter, "`where`")?,
                value: owned(value, "`value`")?,
                fold,
            },
            MetricPlace {
                table: start(table_node),
                filter: filter.map(start),
                value: value.map(start),
            },
        ))
    }

    fn expectation(&self, node: &Node, experiment: &Experiment) -> Result<Expectation, CliError> {
        const WHAT: &str = "an expectation";
        self.object(node, WHAT, &["metric", "at", "stat", "min", "max"])?;
        let metric_node = self.get(node, WHAT, "metric")?;
        let metric = self.text(metric_node, "`metric`")?;
        if !experiment.metrics.iter().any(|known| known.id == metric) {
            return Err(self.error(metric_node, format!("no metric is called `{metric}`")));
        }
        let at_node = self.get(node, WHAT, "at")?;
        let at: At = self.word(at_node, "`at`", "\"end\" or a sample year")?;
        if let At::Year(year) = at
            && !experiment.sample_years().contains(&year)
        {
            return Err(self.error(at_node, format!("no sample is taken after year {year}")));
        }
        let stat: Stat = self.word(
            self.get(node, WHAT, "stat")?,
            "`stat`",
            "min, p5, p25, p50, p75, p95, max or mean",
        )?;
        let bound = |key: &str| node.get(key).map(|node| self.number(node, key)).transpose();
        let (min, max) = (bound("min")?, bound("max")?);
        if min.is_none() && max.is_none() {
            return Err(self.error(node, "an expectation needs `min`, `max` or both"));
        }
        if let (Some(min), Some(max)) = (min, max)
            && min > max
        {
            return Err(self.error(node, "`min` is above `max`"));
        }
        Ok(Expectation {
            metric: metric.to_owned(),
            at,
            stat,
            min: min.map(|value| value.to_string()),
            max: max.map(|value| value.to_string()),
        })
    }

    /// A bound: a whole number, or a decimal written as a string.
    fn number(&self, node: &Node, key: &str) -> Result<Fx, CliError> {
        let value = match &node.value {
            NodeValue::Number(number) => number
                .as_i64()
                .and_then(|whole| whole.checked_mul(parva_det::fx::SCALE).map(Fx::from_raw)),
            NodeValue::String(text) => parse_decimal(text),
            _ => None,
        };
        value.ok_or_else(|| {
            self.error(
                node,
                format!("`{key}` must be a whole number or a decimal in a string such as \"2.5\""),
            )
        })
    }
}

/// `-12`, `12.5`: at most four decimals, as [`Fx`] holds them.
pub(crate) fn parse_decimal(text: &str) -> Option<Fx> {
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
    let fraction: i128 = format!("{fraction:0<4}").parse().ok()?;
    let raw = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(i128::from(parva_det::fx::SCALE))?
        .checked_add(fraction)?;
    i64::try_from(if negative { -raw } else { raw })
        .ok()
        .map(Fx::from_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_are_read_exactly() {
        for (text, raw) in [("0", 0), ("-2.5", -25_000), ("12.0001", 120_001)] {
            assert_eq!(parse_decimal(text), Some(Fx::from_raw(raw)), "{text}");
        }
        // What the files hold is `Fx` text, which reads back as the same value.
        for raw in [0, 5, -5_000, 14_586_434, i64::MAX, i64::MIN] {
            let text = Fx::from_raw(raw).to_string();
            assert_eq!(parse_decimal(&text), Some(Fx::from_raw(raw)), "{text}");
        }
        for text in ["", "-", ".5", "1.", "1.00001", "1e3", "+1", " 1", "1_0"] {
            assert_eq!(parse_decimal(text), None, "{text}");
        }
    }

    #[test]
    fn an_offset_in_a_string_counts_its_escapes() {
        // The expression is `a"é x`; the file spells the quote and the letter as escapes.
        let literal = r#""a\"\u00e9 x""#;
        assert_eq!(&literal[offset_in_literal(literal, 0)..][..1], "a");
        assert_eq!(&literal[offset_in_literal(literal, 1)..][..2], "\\\"");
        assert_eq!(&literal[offset_in_literal(literal, 2)..][..6], "\\u00e9");
        assert_eq!(&literal[offset_in_literal(literal, 5)..], "x\"");
    }

    #[test]
    fn a_problem_is_reported_where_it_is() {
        let text = "{\n  \"name\": \"é\", \"yaers\": 1 }";
        let error = Document::parse("x.jsonc".to_owned(), text.to_owned())
            .err()
            .expect("an unknown key");
        assert!(
            error.message.starts_with("x.jsonc:2:16: "),
            "{}",
            error.message
        );
    }

    #[test]
    fn what_is_just_within_the_limits_is_read() {
        let metrics: Vec<String> = (0..MAX_METRICS)
            .map(|index| format!(r#"{{"id":"m{index}","table":"t","fold":"count"}}"#))
            .collect();
        let expect = r#"{"metric":"m0","at":"end","stat":"max","max":1}"#;
        for text in [
            format!(
                r#"{{"name":"{}","years":{MAX_YEARS},"seeds":{{"count":{MAX_SEEDS}}}}}"#,
                "n".repeat(MAX_NAME)
            ),
            r#"{"name":"n","years":1000,"sample_every_years":1,"seeds":{"count":1}}"#.to_owned(),
            format!(
                r#"{{"name":"n","years":1,"seeds":{{"count":1}},"metrics":[{}],"expect":[{}]}}"#,
                metrics.join(","),
                vec![expect; MAX_EXPECTATIONS].join(",")
            ),
            format!(
                r#"{{"name":"n","years":99,"sample_every_years":1,"seeds":{{"count":{MAX_SEEDS}}},"metrics":[{},{}]}}"#,
                metrics[0], metrics[1]
            ),
        ] {
            assert!(Document::parse("x".to_owned(), text).is_ok());
        }
    }

    #[test]
    fn the_end_is_sampled_even_off_the_step() {
        let text = r#"{"name":"n","years":25,"sample_every_years":10,"seeds":{"count":2}}"#;
        let document = Document::parse("x".to_owned(), text.to_owned()).unwrap();
        assert_eq!(document.experiment.sample_years(), [0, 10, 20, 25]);
        assert_eq!(document.experiment.seeds.iter().collect::<Vec<_>>(), [1, 2]);
    }
}
