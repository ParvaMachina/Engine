//! `lab`: the balance laboratory.
//!
//! `lab run <EXPERIMENT> --out <DIR>` plays the seeds of an experiment file on a
//! pool of threads and writes their series to the directory. The same command
//! again continues what an earlier one left: it plays only the seeds that have
//! no run yet. `manifest.json` and `runs.jsonl` of a finished directory are the
//! same bytes whatever `--jobs` was and however often the work was resumed;
//! timings are in `timing.json` and in the result.
//!
//! `lab report <DIR>` makes `report.json` from the runs: how every metric is
//! distributed over the seeds, and whether the expectations of the experiment
//! hold. It also judges the memory gate of a soak, from what
//! `lab run --sample-memory` left in `memory.json`. `lab compare <DIR_A>
//! <DIR_B>` sets the runs of two directories side by side, seed by seed.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, ContentInfo, GameInfo, path_text, write_file};
use crate::codes;
use crate::game::Game;
use crate::lab::compare::{common_years, compare};
use crate::lab::memory::{MemoryLog, judge};
use crate::lab::report::{Report, report, series_csv};
use crate::lab::run::{Options, Outcome, execute, output_files, recorded_wall_ms};
use crate::lab::{MEMORY_FILE, REPORT_FILE, Runs, SERIES_FILE, printable, remove};
use crate::output::{CliError, Done, Render};

pub use crate::lab::compare::{ComparedOut, DifferenceOut, LabCompareResult, SideOut};
pub use crate::lab::memory::MemoryReportOut;
pub use crate::lab::report::{Distribution, ExpectationOut, SampleOut};

/// The most worker threads `--jobs` accepts.
pub(super) const MAX_JOBS: u32 = 256;
/// The most failed seeds listed in a result; `runs.jsonl` has them all.
const MAX_LISTED_FAILURES: usize = 20;

/// Arguments of `lab`.
#[derive(Args, Clone, Debug)]
pub struct LabArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: LabCommand,
}

/// The commands of the laboratory.
#[derive(Subcommand, Clone, Debug)]
pub enum LabCommand {
    /// Play the seeds of an experiment, or continue where an earlier call stopped.
    Run(LabRunArgs),
    /// Report how the metrics of a directory are distributed and judge its expectations.
    Report(LabReportArgs),
    /// Compare the runs of two directories, seed by seed.
    Compare(LabCompareArgs),
}

/// Arguments of `lab report`.
#[derive(Args, Clone, Debug)]
pub struct LabReportArgs {
    /// The directory of a `lab run`.
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,
    /// Also write the series of every seed to `series.csv`.
    #[arg(long)]
    pub csv: bool,
}

/// Arguments of `lab compare`.
#[derive(Args, Clone, Debug)]
pub struct LabCompareArgs {
    /// The directory to compare from.
    #[arg(value_name = "DIR_A")]
    pub a: PathBuf,
    /// The directory to compare with it.
    #[arg(value_name = "DIR_B")]
    pub b: PathBuf,
    /// Compare the metrics after this many years, a sample year of both
    /// (default: the last one they share).
    #[arg(long, value_name = "YEAR")]
    pub at: Option<u32>,
}

/// Arguments of `lab run`.
#[derive(Args, Clone, Debug)]
pub struct LabRunArgs {
    /// The experiment file (JSONC).
    #[arg(value_name = "EXPERIMENT")]
    pub experiment: PathBuf,
    /// The directory of the runs; made when it does not exist.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// Worker threads (at most 256; default: the processors of the machine).
    /// The runs do not depend on it.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_JOBS)))]
    pub jobs: Option<u32>,
    /// Start no further seed after this many seconds; the ones started end, and
    /// at least one runs. The same command continues.
    #[arg(long, value_name = "SECONDS")]
    pub max_seconds: Option<u64>,
    /// Discard the runs the directory holds and start over.
    #[arg(long)]
    pub force: bool,
    /// Sample the resident set and what the engine holds at every sample year
    /// of the seeds this call plays into `memory.json`, for a soak. One thread
    /// plays them. The resident set is measured on Linux only, and only the
    /// first seed of a call starts from a fresh process: add `--max-seconds 0`
    /// and repeat the call until it is complete to measure every seed so.
    #[arg(long)]
    pub sample_memory: bool,
}

/// A seed that did not reach the end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FailedSeedOut {
    /// The seed.
    pub seed: u64,
    /// The tick that failed (`0` when the simulation could not be built).
    pub tick: u64,
    /// The error code.
    pub code: String,
    /// What went wrong.
    pub message: String,
    /// A command line that runs the seed to the failure. `lab run` names the
    /// `--content` layers it was given. A directory does not record them, so
    /// for `lab report` of runs made with `--content` they have to be added,
    /// or the command runs the default content and may not fail.
    pub reproduce: String,
}

/// Result of `lab run`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LabRunResult {
    /// The game.
    pub game: GameInfo,
    /// The content the runs used.
    pub content: ContentInfo,
    /// The experiment's name.
    pub experiment: String,
    /// The directory of the runs.
    pub out: String,
    /// Its `manifest.json`: what the runs are of.
    pub manifest: String,
    /// Its `runs.jsonl`: one line per seed.
    pub runs: String,
    /// Its `timing.json`: how long the seeds took.
    pub timing: String,
    /// Its `memory.json`: what `--sample-memory` sampled; `null` when it has
    /// none.
    pub memory: Option<String>,
    /// Worker threads of this call.
    pub jobs: u32,
    /// Seeds of the experiment.
    pub total: u64,
    /// Seeds that have a run, failed ones included.
    pub done: u64,
    /// Seeds this call played.
    pub ran: u64,
    /// Whether every seed has a run.
    pub complete: bool,
    /// Seeds of the directory that failed.
    pub failed: u64,
    /// The first of them.
    pub failures: Vec<FailedSeedOut>,
    /// Time this call took, in milliseconds.
    pub wall_ms: u64,
}

impl Render for LabRunResult {
    fn text(&self) -> String {
        let mut text = format!(
            "{}: {} of {} seed(s) done, {} played in this call with {} thread(s), {} ms\nruns in {}",
            printable(&self.experiment),
            self.done,
            self.total,
            self.ran,
            self.jobs,
            self.wall_ms,
            self.out
        );
        if let Some(memory) = &self.memory {
            text.push_str(&format!("\nmemory samples in {memory}"));
        }
        if !self.complete {
            text.push_str("\nnot complete: the same command continues");
        }
        for failure in &self.failures {
            text.push_str(&format!(
                "\nseed {} failed at tick {} [{}]: {}\n  reproduce: {}",
                failure.seed,
                failure.tick,
                printable(&failure.code),
                printable(&failure.message),
                failure.reproduce
            ));
        }
        text
    }
}

/// `text` as one word of a shell command line.
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn reproduce(game: &str, content: &[PathBuf], seed: u64, tick: u64) -> String {
    let mut line = format!(
        "{game} run --seed {seed} --ticks {}",
        tick.saturating_add(1)
    );
    for layer in content {
        line.push_str(" --content ");
        line.push_str(&shell_word(&path_text(layer)));
    }
    line
}

fn result(game: &dyn Game, args: &LabRunArgs, jobs: u32, outcome: Outcome) -> LabRunResult {
    let [manifest, runs, timing] = output_files(&args.out).map(|path: PathBuf| path_text(&path));
    LabRunResult {
        game: GameInfo::of(game),
        content: outcome.content,
        experiment: outcome.name,
        out: path_text(&args.out),
        manifest,
        runs,
        timing,
        memory: outcome
            .has_memory
            .then(|| path_text(&args.out.join(MEMORY_FILE))),
        jobs,
        total: outcome.total,
        done: outcome.done,
        ran: outcome.ran,
        complete: outcome.done == outcome.total,
        failed: outcome.failures.len() as u64,
        failures: outcome
            .failures
            .into_iter()
            .take(MAX_LISTED_FAILURES)
            .map(|(seed, error)| FailedSeedOut {
                reproduce: reproduce(game.id(), &args.content.content, seed, error.tick),
                seed,
                tick: error.tick,
                code: error.code,
                message: error.message,
            })
            .collect(),
        wall_ms: outcome.wall_ms,
    }
}

/// Runs `lab run`.
pub fn run(game: &dyn Game, args: &LabRunArgs) -> Done<LabRunResult> {
    if args.sample_memory && args.jobs.is_some_and(|jobs| jobs > 1) {
        return Done::failed(CliError::new(
            codes::USAGE_INVALID,
            "`--sample-memory` plays the seeds on one thread; leave `--jobs` out".to_owned(),
        ));
    }
    let jobs = args
        .jobs
        .or(args.sample_memory.then_some(1))
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |count| u32::try_from(count.get()).unwrap_or(MAX_JOBS))
                .min(MAX_JOBS)
        });
    let options = Options {
        experiment: &args.experiment,
        out: &args.out,
        content: &args.content,
        jobs,
        max_seconds: args.max_seconds,
        force: args.force,
        sample_memory: args.sample_memory,
    };
    let outcome = match execute(game, &options) {
        Ok(outcome) => outcome,
        Err(error) => return Done::failed(error),
    };
    let result = result(game, args, jobs, outcome);
    let Some(first) = result.failures.first() else {
        return Done::ok(result);
    };
    let error = CliError::new(
        codes::LAB_SEED_FAILED,
        format!(
            "{} of {} seed(s) failed; first: seed {} at tick {}: {}",
            result.failed,
            result.done,
            first.seed,
            first.tick,
            printable(&first.message)
        ),
    );
    Done::failed_with(result, error)
}

/// The distribution of one metric at the end of the runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MetricSummaryOut {
    /// The metric.
    pub id: String,
    /// Seeds of which a sum did not fit and was saturated at some sample year.
    pub saturated_seeds: u64,
    /// The last sample year and the distribution there; `report.json` has the
    /// other sample years.
    pub end: SampleOut,
}

/// Result of `lab report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LabReportResult {
    /// The experiment's name.
    pub experiment: String,
    /// The directory of the runs.
    pub dir: String,
    /// Semantic fingerprint of the content the runs used.
    pub content_fingerprint: String,
    /// Fingerprint of the baked map.
    pub map_fingerprint: String,
    /// The `report.json` that was written.
    pub report: String,
    /// The `series.csv` that was written, when asked for.
    pub series: Option<String>,
    /// Seeds of the experiment.
    pub total: u64,
    /// Seeds that have a run, failed ones included.
    pub done: u64,
    /// Whether every seed has a run.
    pub complete: bool,
    /// Seeds that failed; they are left out of every distribution.
    pub failed: u64,
    /// The first of them.
    pub failures: Vec<FailedSeedOut>,
    /// The most the standard error of a share of the seeds can be, in
    /// percentage points.
    pub standard_error_points: Option<String>,
    /// Time all `lab run` calls on the directory took, in milliseconds.
    pub run_ms: Option<u64>,
    /// The metrics, in the order of the experiment.
    pub metrics: Vec<MetricSummaryOut>,
    /// The expectations, in the order of the experiment.
    pub expectations: Vec<ExpectationOut>,
    /// Expectations that do not hold.
    pub broken: u64,
    /// How the memory of the runs grows; `null` when none was sampled and the
    /// experiment has no `memory` gate. `report.json` does not hold it.
    pub memory: Option<MemoryReportOut>,
}

fn or_dash(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("-")
}

impl Render for LabReportResult {
    fn text(&self) -> String {
        let mut text = format!(
            "{}: {} of {} seed(s) done, {} failed",
            printable(&self.experiment),
            self.done,
            self.total,
            self.failed
        );
        if let Some(points) = &self.standard_error_points {
            text.push_str(&format!(
                "; the standard error of a share of the seeds is at most {points} points"
            ));
        }
        if !self.complete {
            text.push_str(&format!(
                "\nnot complete: judged by {} of {} seed(s)",
                self.done, self.total
            ));
        }
        for metric in &self.metrics {
            let distribution = &metric.end.distribution;
            text.push_str(&format!(
                "\n{} after year {}: p5 {}, p50 {}, p95 {}, mean {}",
                metric.id,
                metric.end.year,
                or_dash(&distribution.p5),
                or_dash(&distribution.p50),
                or_dash(&distribution.p95),
                or_dash(&distribution.mean),
            ));
            if metric.saturated_seeds > 0 {
                text.push_str(&format!(" ({} seed(s) saturated)", metric.saturated_seeds));
            }
        }
        text.push_str(&format!(
            "\n{} expectation(s), {} broken",
            self.expectations.len(),
            self.broken
        ));
        for expectation in self.expectations.iter().filter(|one| !one.holds) {
            text.push_str(&format!("\n  broken: {}", expectation_text(expectation)));
        }
        if let Some(memory) = &self.memory {
            text.push('\n');
            text.push_str(&memory_text(memory));
            if let Some(hint) = &memory.hint {
                text.push_str(&format!("; {hint}"));
            }
        }
        text.push_str(&format!("\nreport in {}", self.report));
        text
    }
}

/// `stability-mean p5 after year 150 is 60, expected min 65`.
fn expectation_text(expectation: &ExpectationOut) -> String {
    let mut text = format!(
        "{} {} after year {} is {}, expected",
        expectation.metric,
        expectation.stat,
        expectation.year,
        or_dash(&expectation.value),
    );
    if let Some(min) = &expectation.min {
        text.push_str(&format!(" min {min}"));
    }
    if let Some(max) = &expectation.max {
        text.push_str(&format!(" max {max}"));
    }
    text
}

/// `memory: seed 2 grows 4096 bytes in 100 years after year 100 (logs 0, ...`.
fn memory_text(memory: &MemoryReportOut) -> String {
    let number = |value: Option<i64>| value.map_or_else(|| "-".to_owned(), |n| n.to_string());
    let mut text = match memory.seed {
        Some(seed) => format!(
            "memory: seed {seed} grows {} bytes in 100 years after year {} (logs {}, tables and \
             queue {})",
            number(memory.bytes_per_century),
            memory.warmup_years,
            number(memory.log_bytes_per_century),
            number(memory.state_bytes_per_century),
        ),
        None => "memory: no growth measured".to_owned(),
    };
    if let Some(most) = memory.max_bytes_per_century {
        let verdict = match memory.holds {
            Some(true) => "holds",
            Some(false) => "does not hold",
            None => "is not judged",
        };
        text.push_str(&format!("; the gate of {most} bytes {verdict}"));
    }
    if let Some(problem) = &memory.problem {
        text.push_str(&format!("; {problem}"));
    }
    text
}

impl Render for LabCompareResult {
    fn text(&self) -> String {
        let mut text = format!(
            "{} and {}: {} seed(s) compared after year {}",
            self.a.dir, self.b.dir, self.paired, self.year
        );
        if let Some(same) = self.same_final_hash {
            text.push_str(&format!(", {same} end in the same world"));
        }
        if self.only_in_a + self.only_in_b + self.failed_pairs > 0 {
            text.push_str(&format!(
                "\nnot compared: {} seed(s) only in the first, {} only in the second, {} with a \
                 failed run",
                self.only_in_a, self.only_in_b, self.failed_pairs
            ));
        }
        for (which, side) in [("first", &self.a), ("second", &self.b)] {
            if !side.complete {
                text.push_str(&format!(
                    "\nthe {which} is not complete: {} of {} seed(s)",
                    side.done, side.total
                ));
            }
        }
        for compared in self.metrics.iter().chain(&self.counters) {
            text.push_str(&format!(
                "\n{}: mean {} -> {} ({}); {} up, {} down, {} unchanged",
                printable(&compared.id),
                or_dash(&compared.a.mean),
                or_dash(&compared.b.mean),
                or_dash(&compared.difference.mean),
                compared.increased,
                compared.decreased,
                compared.unchanged,
            ));
            if compared.saturated_pairs > 0 {
                text.push_str(&format!(
                    " ({} pair(s) saturated)",
                    compared.saturated_pairs
                ));
            }
        }
        for (what, ids) in [
            ("only in the first", &self.metrics_only_in_a),
            ("only in the second", &self.metrics_only_in_b),
            ("defined differently", &self.redefined_metrics),
        ] {
            if !ids.is_empty() {
                text.push_str(&format!("\nnot compared, {what}: {}", ids.join(", ")));
            }
        }
        text
    }
}

/// The result of a report that was written.
fn report_result(
    game: &dyn Game,
    args: &LabReportArgs,
    report: Report,
    series: Option<String>,
    memory: Option<MemoryReportOut>,
) -> LabReportResult {
    let broken = report
        .expectations
        .iter()
        .filter(|expectation| !expectation.holds)
        .count() as u64;
    LabReportResult {
        experiment: report.experiment,
        dir: path_text(&args.dir),
        content_fingerprint: report.content_fingerprint,
        map_fingerprint: report.map_fingerprint,
        report: path_text(&args.dir.join(REPORT_FILE)),
        series,
        total: report.total,
        done: report.done,
        complete: report.complete,
        failed: report.failed.len() as u64,
        failures: report
            .failed
            .into_iter()
            .take(MAX_LISTED_FAILURES)
            .map(|run| FailedSeedOut {
                // The directory does not record the layers; the default ones
                // are meant.
                reproduce: reproduce(game.id(), &[], run.seed, run.tick),
                seed: run.seed,
                tick: run.tick,
                code: run.code,
                message: run.message,
            })
            .collect(),
        standard_error_points: report.standard_error_points,
        run_ms: recorded_wall_ms(&args.dir),
        metrics: report
            .metrics
            .into_iter()
            .filter_map(|mut metric| {
                Some(MetricSummaryOut {
                    end: metric.samples.pop()?,
                    id: metric.id,
                    saturated_seeds: metric.saturated_seeds,
                })
            })
            .collect(),
        expectations: report.expectations,
        broken,
        memory,
    }
}

/// Writes `report.json`, and `series.csv` when asked for. A `series.csv` this
/// call is not asked to write is removed, so that the two files are never of
/// different calls.
fn write_report(game: &dyn Game, args: &LabReportArgs) -> Result<LabReportResult, CliError> {
    let held = Runs::read(&args.dir, game.id())?;
    let memory = judge(&held, MemoryLog::read(&args.dir)?.as_ref());
    let report = report(&held);
    let mut bytes = serde_json::to_vec_pretty(&report)
        .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))?;
    bytes.push(b'\n');
    write_file(&args.dir.join(REPORT_FILE), &bytes)?;
    let csv = args.dir.join(SERIES_FILE);
    let series = if args.csv {
        write_file(&csv, series_csv(&held).as_bytes())?;
        Some(path_text(&csv))
    } else {
        remove(&csv)?;
        None
    };
    Ok(report_result(game, args, report, series, memory))
}

/// Why a report that was written does not pass: a broken expectation first,
/// then the memory gate, then a failed seed, which the distributions leave out.
fn verdict(result: &LabReportResult) -> Option<CliError> {
    let broken: Vec<&ExpectationOut> = result
        .expectations
        .iter()
        .filter(|expectation| !expectation.holds)
        .collect();
    if let Some(first) = broken.first() {
        let message = format!(
            "{} of {} expectation(s) do not hold; first: {}",
            broken.len(),
            result.expectations.len(),
            expectation_text(first)
        );
        return Some(
            CliError::new(codes::LAB_EXPECTATION_FAILED, message)
                .with_details(serde_json::json!({ "broken": broken })),
        );
    }
    if let Some(memory) = result
        .memory
        .as_ref()
        .filter(|memory| memory.holds == Some(false))
    {
        let error = CliError::new(codes::LAB_MEMORY_GATE_FAILED, memory_text(memory))
            .with_details(serde_json::json!({ "memory": memory }));
        return Some(match &memory.hint {
            Some(hint) => error.with_hint(hint),
            None => error,
        });
    }
    let first = result.failures.first()?;
    Some(CliError::new(
        codes::LAB_SEED_FAILED,
        format!(
            "{} of {} seed(s) failed; first: seed {} at tick {}: {}",
            result.failed,
            result.done,
            first.seed,
            first.tick,
            printable(&first.message)
        ),
    ))
}

/// Runs `lab report`.
pub fn run_report(game: &dyn Game, args: &LabReportArgs) -> Done<LabReportResult> {
    match write_report(game, args) {
        Err(error) => Done::failed(error),
        Ok(result) => match verdict(&result) {
            Some(error) => Done::failed_with(result, error),
            None => Done::ok(result),
        },
    }
}

fn compare_directories(
    game: &dyn Game,
    args: &LabCompareArgs,
) -> Result<LabCompareResult, CliError> {
    let a = Runs::read(&args.a, game.id())?;
    let b = Runs::read(&args.b, game.id())?;
    let years = common_years(&a, &b);
    let year = match args.at {
        Some(year) if !years.contains(&year) => {
            return Err(CliError::new(
                codes::USAGE_INVALID,
                format!("no sample after year {year} is in both directories"),
            ));
        }
        Some(year) => year,
        // Both are sampled at the start, so they share at least year 0.
        None => years.last().copied().unwrap_or(0),
    };
    let result = compare((path_text(&args.a), &a), (path_text(&args.b), &b), year);
    if result.paired == 0 {
        return Err(CliError::new(
            codes::LAB_OUTPUT_MISMATCH,
            format!(
                "{} and {}: no seed ran to the end in both, so there is nothing to compare",
                args.a.display(),
                args.b.display()
            ),
        ));
    }
    Ok(result)
}

/// Runs `lab compare`.
pub fn run_compare(game: &dyn Game, args: &LabCompareArgs) -> Done<LabCompareResult> {
    match compare_directories(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}
