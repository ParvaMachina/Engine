//! The balance laboratory (ADR-021): many seeds of one game, measured the same
//! way.
//!
//! An [experiment file](experiment) names the seeds, the length of the runs and
//! the metrics; a metric is a rule-language expression folded over the rows of
//! a table and [sampled](sample) at tick boundaries. [`run`] plays the seeds on
//! a pool of threads and leaves them in a directory:
//!
//! - `manifest.json`: what the runs are of (game, build, content, map and the
//!   experiment). A directory is resumed only when it matches; the
//!   expectations may change.
//! - `runs.jsonl`: one [`Row`] per seed. While the runs go on, a row is
//!   appended as its seed ends; afterwards the file is rewritten in seed order.
//! - `timing.json`: how long the seeds took.
//!
//! Only `timing.json` depends on the clock, so the other two files are the same
//! bytes whatever the number of threads and however often the work was
//! interrupted and resumed.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::codes;
use crate::output::CliError;

pub(crate) mod experiment;
pub(crate) mod run;
pub(crate) mod sample;

/// What the runs of a directory are of.
pub(crate) const MANIFEST_FILE: &str = "manifest.json";
/// One row per seed.
pub(crate) const RUNS_FILE: &str = "runs.jsonl";
/// How long the seeds took.
pub(crate) const TIMING_FILE: &str = "timing.json";
/// The files made from `runs.jsonl` and judged by the expectations; they are
/// discarded with the one and when the others change.
pub(crate) const DERIVED_FILES: [&str; 2] = ["report.json", "series.csv"];

/// Format tag of `manifest.json`, and with it of the whole directory.
pub(crate) const FORMAT: &str = "parva-lab-1";
/// What the tag of every version starts with: a directory with such a manifest
/// is the laboratory's, and `--force` may clear it.
pub(crate) const FORMAT_FAMILY: &str = "parva-lab-";

/// The longest line `runs.jsonl` is read with.
const MAX_ROW_BYTES: u64 = 16 << 20;
/// The largest `runs.jsonl` that is read.
const MAX_RUNS_BYTES: u64 = 1 << 30;

/// What the runs of a directory are of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    /// [`FORMAT`].
    pub(crate) format: String,
    /// The game's id.
    pub(crate) game: String,
    /// The game's version.
    pub(crate) game_version: String,
    /// Hash of the executable: another build may behave differently.
    pub(crate) build: String,
    /// Semantic fingerprint of the content.
    pub(crate) content_fingerprint: String,
    /// Fingerprint of the baked map.
    pub(crate) map_fingerprint: String,
    /// The simulated years the series are sampled after.
    pub(crate) sample_years: Vec<u32>,
    /// The experiment.
    pub(crate) experiment: experiment::Experiment,
}

/// Commands of one kind that reached a tick boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tally {
    /// Applied.
    pub(crate) applied: u64,
    /// Refused by the authoritative check.
    pub(crate) rejected: u64,
}

/// Why the run of a seed did not end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RowError {
    /// The tick that failed (`0` when the simulation could not be built).
    pub(crate) tick: u64,
    /// The error code.
    pub(crate) code: String,
    /// What went wrong.
    pub(crate) message: String,
}

/// The run of one seed: one line of `runs.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    /// The seed.
    pub(crate) seed: u64,
    /// Ticks that completed.
    pub(crate) ticks: u64,
    /// World hash at the end; absent for a failed run.
    pub(crate) final_hash: Option<String>,
    /// Scheduled events run.
    pub(crate) events_run: u64,
    /// Commands by kind; what the engine did itself is not counted.
    pub(crate) commands: BTreeMap<String, Tally>,
    /// Per metric, its value at every sample year reached; `null` where the
    /// fold had no row to work on.
    pub(crate) series: BTreeMap<String, Vec<Option<String>>>,
    /// The metrics of which a sum did not fit and was saturated.
    pub(crate) saturated: Vec<String>,
    /// Why the run failed; absent for a run that ended.
    pub(crate) error: Option<RowError>,
}

fn output_mismatch(directory: &Path, problem: &str, remedy: &str) -> CliError {
    CliError::new(
        codes::LAB_OUTPUT_MISMATCH,
        format!("{}: {problem}; {remedy}", directory.display()),
    )
}

/// The error for a laboratory's directory that holds other runs than the ones
/// asked for.
pub(crate) fn mismatch(directory: &Path, problem: &str) -> CliError {
    output_mismatch(
        directory,
        problem,
        "choose another directory or pass `--force` to start over",
    )
}

/// The error for a directory that is not known to be the laboratory's, which
/// `--force` does not clear either.
pub(crate) fn refused(directory: &Path, problem: &str) -> CliError {
    output_mismatch(directory, problem, "choose another directory")
}

/// The rows of `directory` by seed, each with the line it was read from.
///
/// A last line without a newline is what an interrupted run was writing; it is
/// left out. Anything else that is not a row of this experiment is refused.
pub(crate) fn read_rows(
    directory: &Path,
    manifest: &Manifest,
) -> Result<BTreeMap<u64, (Row, String)>, CliError> {
    let path = directory.join(RUNS_FILE);
    let read_error = |error: std::io::Error| {
        CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
    };
    let mut rows = BTreeMap::new();
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(rows),
        Err(error) => return Err(read_error(error)),
    };
    let mut reader = BufReader::new(file.take(MAX_RUNS_BYTES + 1));
    let mut total = 0u64;
    let mut number = 0u64;
    loop {
        let mut line = Vec::new();
        let read = reader
            .by_ref()
            .take(MAX_ROW_BYTES + 1)
            .read_until(b'\n', &mut line)
            .map_err(read_error)? as u64;
        if read == 0 {
            return Ok(rows);
        }
        total += read;
        number += 1;
        if total > MAX_RUNS_BYTES || read > MAX_ROW_BYTES {
            return Err(mismatch(
                directory,
                &format!("`{RUNS_FILE}` is larger than any run of a lab writes"),
            ));
        }
        if line.pop() != Some(b'\n') {
            return Ok(rows);
        }
        let foreign = || {
            output_mismatch(
                directory,
                &format!("line {number} of `{RUNS_FILE}` is no run of this experiment"),
                "delete that line to keep the other runs, choose another directory or pass \
                 `--force` to start over",
            )
        };
        let text = String::from_utf8(line).map_err(|_| foreign())?;
        let row: Row = serde_json::from_str(&text).map_err(|_| foreign())?;
        if !belongs(&row, manifest) || rows.contains_key(&row.seed) {
            return Err(foreign());
        }
        rows.insert(row.seed, (row, text));
    }
}

/// Whether `row` can be a run of the experiment of `manifest`.
fn belongs(row: &Row, manifest: &Manifest) -> bool {
    let experiment = &manifest.experiment;
    let samples = manifest.sample_years.len();
    experiment.seeds.contains(row.seed)
        && row.series.len() == experiment.metrics.len()
        && experiment.metrics.iter().all(|metric| {
            row.series.get(&metric.id).is_some_and(|values| {
                if row.error.is_none() {
                    values.len() == samples
                } else {
                    values.len() <= samples
                }
            })
        })
}
