//! `lab`: the balance laboratory.
//!
//! `lab run <EXPERIMENT> --out <DIR>` plays the seeds of an experiment file on a
//! pool of threads and writes their series to the directory. The same command
//! again continues what an earlier one left: it plays only the seeds that have
//! no run yet. `manifest.json` and `runs.jsonl` of a finished directory are the
//! same bytes whatever `--jobs` was and however often the work was resumed;
//! timings are in `timing.json` and in the result.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, ContentInfo, GameInfo, path_text};
use crate::codes;
use crate::game::Game;
use crate::lab::run::{Options, Outcome, execute, output_files};
use crate::output::{CliError, Done, Render};

/// The most worker threads `--jobs` accepts.
const MAX_JOBS: u32 = 256;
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
    /// A command line that runs the seed to the failure.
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
            self.experiment, self.done, self.total, self.ran, self.jobs, self.wall_ms, self.out
        );
        if !self.complete {
            text.push_str("\nnot complete: the same command continues");
        }
        for failure in &self.failures {
            text.push_str(&format!(
                "\nseed {} failed at tick {} [{}]: {}\n  reproduce: {}",
                failure.seed, failure.tick, failure.code, failure.message, failure.reproduce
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
    let jobs = args.jobs.unwrap_or_else(|| {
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
            result.failed, result.done, first.seed, first.tick, first.message
        ),
    );
    Done::failed_with(result, error)
}
