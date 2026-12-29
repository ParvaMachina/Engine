//! The balance laboratory (ADR-021): many seeds of one game, measured the same
//! way.
//!
//! An [experiment file](experiment) names the seeds, the length of the runs and
//! the metrics; a metric is a rule-language expression folded over the rows of
//! a table and [sampled](sample) at tick boundaries. The table is one of the
//! game's or [`engine`], the counters of the simulation. [`run`] plays the
//! seeds, strictly, on a pool of threads and leaves them in a directory:
//!
//! - `manifest.json`: what the runs are of (game, build, content, map and the
//!   experiment). A directory is resumed only when it matches; the
//!   expectations may change.
//! - `runs.jsonl`: one [`Row`] per seed. While the runs go on, a row is
//!   appended as its seed ends; afterwards the file is rewritten in seed order.
//! - `timing.json`: how long the seeds took.
//! - `memory.json`, on request: what [`memory`] sampled of the runs.
//! - `report.json` and, on request, `series.csv`: what [`report`] makes of the
//!   rows, again on every call. A [`run`] that plays a seed removes them.
//!
//! Only `timing.json` depends on the clock and `memory.json` on the machine, so
//! the other files are the same bytes whatever the number of threads and however
//! often the work was interrupted and resumed. [`compare`] sets the runs of two
//! directories side by side, seed by seed.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;

use parva_det::Fx;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codes;
use crate::output::CliError;

pub(crate) mod compare;
pub(crate) mod engine;
pub(crate) mod experiment;
pub(crate) mod memory;
pub(crate) mod report;
pub(crate) mod run;
pub(crate) mod sample;

/// What the runs of a directory are of.
pub(crate) const MANIFEST_FILE: &str = "manifest.json";
/// One row per seed.
pub(crate) const RUNS_FILE: &str = "runs.jsonl";
/// How long the seeds took.
pub(crate) const TIMING_FILE: &str = "timing.json";
/// The memory sampled while the runs went on.
pub(crate) const MEMORY_FILE: &str = "memory.json";
/// The report on the runs.
pub(crate) const REPORT_FILE: &str = "report.json";
/// The series of the runs, one line per seed and sample.
pub(crate) const SERIES_FILE: &str = "series.csv";
/// The files made from `runs.jsonl` and judged by the expectations; they are
/// discarded when rows are added or removed and when the expectations change.
pub(crate) const DERIVED_FILES: [&str; 2] = [REPORT_FILE, SERIES_FILE];

/// Format tag of `manifest.json`, and with it of the whole directory.
pub(crate) const FORMAT: &str = "parva-lab-1";
/// What the tag of every version starts with: a directory with such a manifest
/// is the laboratory's, and `--force` may clear it.
pub(crate) const FORMAT_FAMILY: &str = "parva-lab-";

/// The longest line `runs.jsonl` is read with.
const MAX_ROW_BYTES: u64 = 16 << 20;
/// The largest `runs.jsonl` that is read.
const MAX_RUNS_BYTES: u64 = 1 << 30;
/// The largest `manifest.json` or `timing.json` that is read.
const MAX_JSON_BYTES: u64 = 16 << 20;
/// The most kinds of commands the runs of a directory may name.
const MAX_COMMAND_KINDS: usize = 1_024;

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
        format!("{}: {problem}", directory.display()),
    )
    .with_hint(remedy)
}

/// The error for a laboratory's directory that holds other runs than the ones
/// asked for.
pub(crate) fn mismatch(directory: &Path, problem: &str) -> CliError {
    output_mismatch(
        directory,
        problem,
        "choose another directory or start over with `lab run --force`",
    )
}

/// The error for a directory that is not known to be the laboratory's, which
/// `--force` does not clear either.
pub(crate) fn refused(directory: &Path, problem: &str) -> CliError {
    output_mismatch(directory, problem, "choose another directory")
}

/// `text` read from a directory, fit for a terminal: control characters, which
/// could move the cursor or forge a line of the output, are written as escapes.
pub(crate) fn printable(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            safe.extend(c.escape_default());
        } else {
            safe.push(c);
        }
    }
    Cow::Owned(safe)
}

/// The error for a file that cannot be written or removed.
pub(crate) fn write_failed(path: &Path, error: &std::io::Error) -> CliError {
    CliError::new(codes::IO_WRITE, format!("{}: {error}", path.display()))
}

/// The bytes of `path`, at most [`MAX_JSON_BYTES`] and one; `None` when there is no file.
pub(crate) fn read_small(path: &Path) -> Result<Option<Vec<u8>>, CliError> {
    let failed = |error: std::io::Error| {
        CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    Ok(Some(bytes))
}

/// Removes the file at `path`, if there is one.
pub(crate) fn remove(path: &Path) -> Result<(), CliError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(write_failed(path, &error))
        }
        _ => Ok(()),
    }
}

/// The names of the laboratory's files that `directory` has. Anything but a
/// plain file under one of them is refused: reading or writing through a link
/// would reach a file of someone else.
pub(crate) fn lab_files(directory: &Path) -> Result<Vec<&'static str>, CliError> {
    let names = [MANIFEST_FILE, TIMING_FILE, RUNS_FILE, MEMORY_FILE]
        .into_iter()
        .chain(DERIVED_FILES);
    let mut present = Vec::new();
    for name in names {
        let path = directory.join(name);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => present.push(name),
            Ok(_) => {
                return Err(refused(
                    directory,
                    &format!("its `{name}` is no plain file"),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(CliError::new(
                    codes::IO_READ,
                    format!("{}: {error}", path.display()),
                ));
            }
        }
    }
    Ok(present)
}

/// The manifest `directory` holds, `None` when there is none. One that is not
/// the laboratory's is an error: the directory then belongs to something else,
/// and nothing in it may be touched.
pub(crate) fn held_manifest(directory: &Path) -> Result<Option<Value>, CliError> {
    let bytes = match read_small(&directory.join(MANIFEST_FILE)) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error) => {
            return Err(refused(
                directory,
                &format!("its `{MANIFEST_FILE}` cannot be read ({})", error.message),
            ));
        }
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|held| {
            held["format"]
                .as_str()
                .is_some_and(|format| format.starts_with(FORMAT_FAMILY))
        })
        .map(Some)
        .ok_or_else(|| {
            refused(
                directory,
                &format!("its `{MANIFEST_FILE}` is not one of the laboratory"),
            )
        })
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
                "delete that line to keep the other runs, choose another directory or start over \
                 with `lab run --force`",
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
        // A run ends in a hash or in an error.
        && row.error.is_none() == row.final_hash.is_some()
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

/// One run as the readers of a directory use it: the row with its numbers
/// parsed.
pub(crate) struct Run {
    /// The seed.
    pub(crate) seed: u64,
    /// World hash at the end; absent for a failed run.
    pub(crate) final_hash: Option<String>,
    /// Scheduled events run.
    pub(crate) events_run: u64,
    /// Commands by kind.
    pub(crate) commands: BTreeMap<String, Tally>,
    /// Per metric, in the order of the experiment, its value at every sample
    /// year reached.
    pub(crate) series: Vec<Vec<Option<Fx>>>,
    /// The metrics of which a sum was saturated.
    pub(crate) saturated: Vec<String>,
    /// Why the run failed; absent for a run that ended.
    pub(crate) error: Option<RowError>,
}

/// A laboratory's directory that was read.
pub(crate) struct Runs {
    /// What the runs are of.
    pub(crate) manifest: Manifest,
    /// The runs, in seed order.
    pub(crate) runs: Vec<Run>,
}

impl Runs {
    /// Reads the manifest and the runs of `directory`, which must be a
    /// laboratory's directory of the game `game`. Nothing is written.
    pub(crate) fn read(directory: &Path, game: &str) -> Result<Runs, CliError> {
        let unreadable = |error: std::io::Error| {
            CliError::new(codes::IO_READ, format!("{}: {error}", directory.display()))
        };
        if !fs::metadata(directory).map_err(unreadable)?.is_dir() {
            return Err(unreadable(std::io::ErrorKind::NotADirectory.into()));
        }
        lab_files(directory)?;
        let held = held_manifest(directory)?.ok_or_else(|| {
            refused(
                directory,
                &format!("it holds no runs of a laboratory (no `{MANIFEST_FILE}`)"),
            )
        })?;
        let manifest = serde_json::from_value::<Manifest>(held)
            .ok()
            .filter(|manifest| {
                manifest.format == FORMAT
                    && manifest.experiment.is_within_limits()
                    && manifest.sample_years == manifest.experiment.sample_years()
            })
            .ok_or_else(|| {
                refused(
                    directory,
                    &format!("its `{MANIFEST_FILE}` is not one this build reads"),
                )
            })?;
        if manifest.game != game {
            return Err(refused(
                directory,
                &format!(
                    "it holds runs of the game `{}`, not of `{game}`",
                    printable(&manifest.game)
                ),
            ));
        }
        let mut kinds = BTreeSet::new();
        let mut runs = Vec::new();
        for (seed, (row, _)) in read_rows(directory, &manifest)? {
            kinds.extend(row.commands.keys().cloned());
            if kinds.len() > MAX_COMMAND_KINDS {
                return Err(mismatch(
                    directory,
                    &format!("`{RUNS_FILE}` names more kinds of commands than a game has"),
                ));
            }
            let parsed: Option<Vec<Vec<Option<Fx>>>> = manifest
                .experiment
                .metrics
                .iter()
                .map(|metric| {
                    row.series
                        .get(&metric.id)?
                        .iter()
                        .map(|value| match value {
                            Some(text) => experiment::parse_decimal(text).map(Some),
                            None => Some(None),
                        })
                        .collect()
                })
                .collect();
            let series = parsed.ok_or_else(|| {
                mismatch(
                    directory,
                    &format!("seed {seed} of `{RUNS_FILE}` has a value that is not a number"),
                )
            })?;
            runs.push(Run {
                seed,
                final_hash: row.final_hash,
                events_run: row.events_run,
                commands: row.commands,
                series,
                saturated: row.saturated,
                error: row.error,
            });
        }
        Ok(Runs { manifest, runs })
    }

    /// Runs that failed.
    pub(crate) fn failed(&self) -> u64 {
        self.runs.iter().filter(|run| run.error.is_some()).count() as u64
    }

    /// Whether every seed of the experiment has a run.
    pub(crate) fn complete(&self) -> bool {
        self.runs.len() as u64 == self.manifest.experiment.seeds.count
    }
}
