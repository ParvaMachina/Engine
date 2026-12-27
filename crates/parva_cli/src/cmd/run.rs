//! `run`: run the simulation headlessly.
//!
//! Builds the content, builds the game's simulation from it (a new game of a
//! scenario, or the world of a save: `--from-save`), runs it to the requested
//! tick without waiting for any clock, and reports the final hash. The same seed,
//! content and scenario give the same hash on every machine, and a run resumed
//! from a save reaches the hash the uninterrupted run reaches. Optionally records
//! the run as a replay, a save, or a per-tick hash trace; no existing file is
//! replaced without `--force`, and `--dry-run` only checks the run.
//!
//! The development flags (`--shuffle-order`, `--verify-caches`,
//! `--watch-content`, `--inject-fault`) work in development mode only, and none
//! of them changes a world hash. A run that fails leaves a crash bundle in the
//! data directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Args;
use parva_content::ContentDb;
use parva_host::{
    CrashBundle, HeadlessError, HeadlessOptions, MetricsSnapshot, SaveContext, Until,
    run_headless_with, write_headless_bundle,
};
use parva_save::{
    Expect, Limits, Replay, ReplayStart, SaveError, SaveIdentity, SaveOptions, TableRegistry,
    encode_replay, encode_sim, load_save,
};
use parva_sim::Stage;
use parva_sim::{CommandOutcome, CommandSource, Sim, TickError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::columns::{ColumnHashes, TraceColumn};
use super::hosted::{self, Hosted, Watch};
use super::outputs::{self, PlannedFile};
use super::settings::{self, RunSettingsArgs, Settings};
use super::{
    ContentArgs, ContentInfo, DiagnosticOut, GameInfo, LogLevel, ThreadsArgs, hash, identity,
    load_content, path_text, read_file, save_error, write_file,
};
use crate::codes::{self, ErrorCode};
use crate::game::{DEFAULT_SCENARIO, Game, SimStart};
use crate::output::{CliError, Done, Render};

/// Format tag of trace files. `parva-trace-2` adds the Merkle levels below the
/// tables (column roots, chunk leaves) to what `parva-trace-1` held.
pub const TRACE_FORMAT: &str = "parva-trace-2";

/// The most years `run --years` accepts: far more than any game spans, so a
/// value above it is a typo and not a request for a run that never ends.
pub const MAX_YEARS: u32 = 10_000;

/// The most ticks `run --ticks` accepts: [`MAX_YEARS`] years of daily ticks, rounded up.
pub const MAX_TICKS: u64 = 4_000_000;

/// Arguments of `run`.
#[derive(Args, Clone, Debug)]
pub struct RunArgs {
    /// Run without a window. Always on in this build; accepted so that game
    /// binaries whose `run` can open a window share the command line.
    #[arg(long)]
    pub headless: bool,
    /// Simulated years to run (at most 10000); counted from the start, or from
    /// the date of the save with `--from-save`.
    #[arg(
        long,
        conflicts_with = "ticks",
        required_unless_present = "ticks",
        value_parser = clap::value_parser!(u32).range(..=i64::from(MAX_YEARS))
    )]
    pub years: Option<u32>,
    /// Ticks to run (at most 4000000).
    #[arg(long, value_parser = clap::value_parser!(u64).range(..=MAX_TICKS))]
    pub ticks: Option<u64>,
    /// World seed (a save carries its own).
    #[arg(long, default_value_t = 1, conflicts_with = "from_save")]
    pub seed: u64,
    /// Scenario to start from.
    #[arg(long, conflicts_with = "from_save")]
    pub scenario: Option<String>,
    /// Resume the world of a save file instead of starting a new game. The save
    /// must come from this game, content and map.
    #[arg(long, value_name = "FILE")]
    pub from_save: Option<PathBuf>,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// The threads of the decide systems.
    #[command(flatten)]
    pub threads: ThreadsArgs,
    /// Write the run as a replay file.
    #[arg(long, value_name = "FILE")]
    pub replay_out: Option<PathBuf>,
    /// Keep every N-th tick hash in the replay (the last is always kept).
    #[arg(long, default_value_t = 1, value_name = "N")]
    pub hash_interval: u64,
    /// Write the final state as a save file.
    #[arg(long, value_name = "FILE")]
    pub save_out: Option<PathBuf>,
    /// Write the world, table, column and chunk hashes of every tick, for `bisect --trace`.
    #[arg(long, value_name = "FILE")]
    pub trace_out: Option<PathBuf>,
    /// Time every tick and report the statistics.
    #[arg(long)]
    pub measure: bool,
    /// Check the run (content, scenario, options, output files) and say what
    /// it would do, without running a tick or writing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace output files that exist.
    #[arg(long)]
    pub force: bool,
    /// The engine settings and the development flags.
    #[command(flatten)]
    pub settings: RunSettingsArgs,
}

/// Counters and timings of a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MetricsOut {
    /// Ticks run.
    pub ticks: u64,
    /// Commands applied at tick boundaries.
    pub commands_applied: u64,
    /// Commands refused at a tick boundary.
    pub commands_rejected: u64,
    /// Scheduled events run.
    pub events_run: u64,
    /// Effects applied.
    pub effects_applied: u64,
    /// Tick time statistics; present only when the run was measured.
    pub tick_time: Option<TickTimeOut>,
    /// Time per system stage; present only when the run was measured.
    pub systems: Option<Vec<SystemTimeOut>>,
    /// Chunk change counts; present only when the run was measured.
    pub chunks: Option<ChunksOut>,
}

/// Wall-clock time per run of one stage of one system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SystemTimeOut {
    /// Registration id of the system.
    pub system: u32,
    /// Its name.
    pub name: String,
    /// `decide` (reading the snapshot), `effects` (applying what it decided) or `exclusive`.
    pub stage: String,
    /// Times the stage ran.
    pub runs: u64,
    /// Median, nanoseconds.
    pub p50_ns: u64,
    /// 99th percentile, nanoseconds.
    pub p99_ns: u64,
    /// Longest run, nanoseconds.
    pub max_ns: u64,
    /// Mean, nanoseconds.
    pub mean_ns: u64,
}

/// How many chunks of simulation state each tick changed (the dirty chunk count).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChunksOut {
    /// Chunks in the world, over every canonical column.
    pub total: u64,
    /// Chunks changed over the whole run, summed over ticks.
    pub changed_total: u64,
    /// Median per tick.
    pub p50: u64,
    /// 99th percentile per tick.
    pub p99: u64,
    /// Most in one tick.
    pub max: u64,
    /// Mean per tick.
    pub mean: u64,
}

pub(crate) fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Decide => "decide",
        Stage::Effects => "effects",
        Stage::Exclusive => "exclusive",
    }
}

/// Wall-clock time per tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TickTimeOut {
    /// Median, nanoseconds.
    pub p50_ns: u64,
    /// 99th percentile, nanoseconds.
    pub p99_ns: u64,
    /// Longest tick, nanoseconds.
    pub max_ns: u64,
    /// Mean, nanoseconds.
    pub mean_ns: u64,
}

impl MetricsOut {
    pub(crate) fn of(metrics: &MetricsSnapshot, measured: bool) -> MetricsOut {
        MetricsOut {
            ticks: metrics.ticks,
            commands_applied: metrics.commands_applied,
            commands_rejected: metrics.commands_rejected,
            events_run: metrics.events_run,
            effects_applied: metrics.effects_applied,
            tick_time: measured.then_some(TickTimeOut {
                p50_ns: metrics.tick_time.p50_ns,
                p99_ns: metrics.tick_time.p99_ns,
                max_ns: metrics.tick_time.max_ns,
                mean_ns: metrics.tick_time.mean_ns,
            }),
            systems: measured.then(|| systems_out(metrics)),
            chunks: measured.then(|| chunks_out(metrics)),
        }
    }
}

pub(crate) fn systems_out(metrics: &MetricsSnapshot) -> Vec<SystemTimeOut> {
    metrics
        .systems
        .iter()
        .map(|entry| SystemTimeOut {
            system: entry.system,
            name: entry.name.to_owned(),
            stage: stage_name(entry.stage).to_owned(),
            runs: entry.time.count,
            p50_ns: entry.time.p50_ns,
            p99_ns: entry.time.p99_ns,
            max_ns: entry.time.max_ns,
            mean_ns: entry.time.mean_ns,
        })
        .collect()
}

pub(crate) fn chunks_out(metrics: &MetricsSnapshot) -> ChunksOut {
    ChunksOut {
        total: metrics.chunks_total,
        changed_total: metrics.chunks_changed_total,
        p50: metrics.chunks_changed.p50,
        p99: metrics.chunks_changed.p99,
        max: metrics.chunks_changed.max,
        mean: metrics.chunks_changed.mean,
    }
}

/// Result of `run`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RunResult {
    /// The game.
    pub game: GameInfo,
    /// The content the run used.
    pub content: ContentInfo,
    /// World seed (the save's, with `--from-save`).
    pub seed: u64,
    /// Scenario; empty when the run resumed a save.
    pub scenario: String,
    /// `scenario` for a new game, `save` for a run resumed with `--from-save`.
    pub start: String,
    /// Whether the save the run resumed was made with other content than the
    /// run's: it was loaded by following its content ids (or a migration step
    /// of the game accepted it). `false` for a new game.
    pub content_changed: bool,
    /// Tick the run started at.
    pub start_tick: u64,
    /// Tick the run ended at.
    pub end_tick: u64,
    /// Ticks run.
    pub ticks_run: u64,
    /// The game's date at the end, as its calendar prints it.
    pub end_date: String,
    /// World hash at the end (`0x` and 16 hex digits).
    pub final_hash: String,
    /// Commands applied and refused, from the command log.
    pub commands: CommandCounts,
    /// Counters and timings.
    pub metrics: MetricsOut,
    /// Files written.
    pub files: Vec<WrittenFile>,
    /// Whether this was a `--dry-run`: no tick ran and nothing was written.
    pub dry_run: bool,
    /// What the run would do; present only with `--dry-run`.
    pub planned: Option<PlanOut>,
    /// The content reloads; present only with `--watch-content`.
    pub watch: Option<WatchOut>,
    /// The saves written; present only with `--autosave`.
    pub autosave: Option<AutosaveOut>,
    /// The row systems with rows that failed and were left out of their tick;
    /// empty when none did. Only a simulation that is not strict goes on after
    /// such a row.
    pub row_failures: Vec<RowFailuresOut>,
}

/// The failed rows of one row system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RowFailuresOut {
    /// The system.
    pub system: String,
    /// Runs of a row that failed, over the ticks the command played.
    pub rows: u64,
}

/// The failed rows of `sim`, by system in the order they are registered.
pub(crate) fn row_failures(sim: &Sim) -> Vec<RowFailuresOut> {
    sim.systems()
        .iter()
        .filter_map(|system| {
            let index = usize::try_from(system.id()).ok()?;
            let rows = sim.counters().get(index)?.row_errors;
            (rows > 0).then(|| RowFailuresOut {
                system: system.name().to_owned(),
                rows,
            })
        })
        .collect()
}

/// Says on the error of a command that played ticks, and has no result to say it
/// in, which rows failed until then: `details.row_failures`, an empty list when
/// none did, and the end of the message, which is all the text form prints.
pub(crate) fn add_row_failures(error: &mut CliError, failures: &[RowFailuresOut]) {
    if !failures.is_empty() {
        let listed: Vec<String> = failures
            .iter()
            .map(|failure| format!("{} of `{}`", failure.rows, failure.system))
            .collect();
        error.message.push_str(&format!(
            "; row runs that failed until then: {}",
            listed.join(", ")
        ));
    }
    let details = error.details.get_or_insert_with(|| serde_json::json!({}));
    if let Some(details) = details.as_object_mut() {
        details.insert("row_failures".to_owned(), serde_json::json!(failures));
    }
}

/// The lines of the text form that say which rows failed.
pub(crate) fn render_row_failures(failures: &[RowFailuresOut], text: &mut String) {
    for failure in failures {
        text.push_str(&format!(
            "\nrow failures: {}: {} row run(s) failed",
            failure.system, failure.rows
        ));
    }
}

/// What a `--dry-run` would do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanOut {
    /// Ticks it would run.
    pub ticks: u64,
    /// Tick it would end at.
    pub end_tick: u64,
    /// Files it would write.
    pub files: Vec<PlannedFile>,
}

/// The content reloads of a watching run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WatchOut {
    /// Changes swapped into the running simulation.
    pub swaps: Vec<SwapOut>,
    /// Changes refused; the run kept the content it had.
    pub errors: Vec<ReloadErrorOut>,
}

/// A content swap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SwapOut {
    /// The first tick that ran with the new content.
    pub tick: u64,
    /// Its fingerprint (hex).
    pub fingerprint: String,
}

/// A content change that was not swapped in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReloadErrorOut {
    /// The tick the change was seen before.
    pub tick: u64,
    /// The error code (`swap.*`).
    pub code: String,
    /// What was wrong.
    pub message: String,
    /// The content problems, when the content did not build.
    pub diagnostics: Vec<DiagnosticOut>,
}

/// The saves of an `--autosave` run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct AutosaveOut {
    /// The autosave directory.
    pub directory: String,
    /// The numbered autosaves written while the run went on.
    pub saves: Vec<SavedFileOut>,
    /// Saves that could not be written.
    pub failures: Vec<SaveFailureOut>,
    /// The save of the final state.
    pub exit_save: Option<String>,
}

/// An autosave.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SavedFileOut {
    /// Where.
    pub path: String,
    /// The tick of the state it holds.
    pub tick: u64,
    /// Size in bytes.
    pub bytes: u64,
}

/// A save that was not written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SaveFailureOut {
    /// Where it should have gone.
    pub path: String,
    /// Why not.
    pub message: String,
}

/// Commands that reached a tick boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CommandCounts {
    /// Applied.
    pub applied: u64,
    /// Refused by the authoritative check.
    pub rejected: u64,
}

/// A file a command wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WrittenFile {
    /// `replay`, `save` or `trace`.
    pub kind: String,
    /// Where.
    pub path: String,
    /// Size in bytes.
    pub bytes: u64,
}

impl Render for RunResult {
    fn text(&self) -> String {
        let origin = if self.start == "save" {
            "from save".to_owned()
        } else {
            format!("scenario {}", self.scenario)
        };
        let mut text = format!(
            "{} {}: ran {} tick(s), tick {} -> {} ({})\nfinal hash {}\nseed {}, {}, content {}",
            self.game.id,
            self.game.version,
            self.ticks_run,
            self.start_tick,
            self.end_tick,
            self.end_date,
            self.final_hash,
            self.seed,
            origin,
            self.content.fingerprint,
        );
        if self.content_changed {
            text.push_str("\nthe save was made with other content; its references follow by id");
        }
        text.push_str(&format!(
            "\ncommands: {} applied, {} rejected",
            self.commands.applied, self.commands.rejected
        ));
        if let Some(time) = &self.metrics.tick_time {
            text.push_str(&format!(
                "\ntick time: p50 {} ns, p99 {} ns, max {} ns",
                time.p50_ns, time.p99_ns, time.max_ns
            ));
        }
        for system in self.metrics.systems.iter().flatten() {
            text.push_str(&format!(
                "\n  {} {}: p50 {} ns, p99 {} ns ({} runs)",
                system.name, system.stage, system.p50_ns, system.p99_ns, system.runs
            ));
        }
        render_row_failures(&self.row_failures, &mut text);
        if let Some(chunks) = &self.metrics.chunks {
            text.push_str(&format!(
                "\nchunks changed per tick: p50 {}, p99 {}, max {} of {}",
                chunks.p50, chunks.p99, chunks.max, chunks.total
            ));
        }
        for file in &self.files {
            text.push_str(&format!(
                "\nwrote {} {} ({} bytes)",
                file.kind, file.path, file.bytes
            ));
        }
        if let Some(watch) = &self.watch {
            for swap in &watch.swaps {
                text.push_str(&format!(
                    "\ncontent {} swapped in at tick {}",
                    swap.fingerprint, swap.tick
                ));
            }
            for error in &watch.errors {
                text.push_str(&format!(
                    "\nreload at tick {} refused [{}]: {}",
                    error.tick, error.code, error.message
                ));
                for diagnostic in &error.diagnostics {
                    text.push_str("\n  ");
                    text.push_str(&diagnostic.line_text());
                }
            }
        }
        if let Some(autosave) = &self.autosave {
            for save in &autosave.saves {
                text.push_str(&format!("\nautosaved tick {} to {}", save.tick, save.path));
            }
            if let Some(path) = &autosave.exit_save {
                text.push_str(&format!("\nexit save {path}"));
            }
            for failure in &autosave.failures {
                text.push_str(&format!(
                    "\nsave failed {}: {}",
                    failure.path, failure.message
                ));
            }
        }
        if let Some(plan) = &self.planned {
            text.push_str(&format!(
                "\ndry run: would run {} tick(s) to tick {}",
                plan.ticks, plan.end_tick
            ));
            for file in &plan.files {
                let replace = if file.exists { " (replacing it)" } else { "" };
                text.push_str(&format!(
                    "\ndry run: would write {} {}{replace}",
                    file.kind, file.path
                ));
            }
        }
        text
    }
}

/// A trace: the hash of the world, of every table and, below them, of every
/// column and chunk, after every tick.
///
/// The levels below the tables are written as changes: `start` holds every
/// column with every chunk leaf of the state the run began from, and a tick
/// holds the columns whose root changed, with the chunks whose leaf changed.
/// Folding the entries into the start gives the whole tree at any tick without
/// writing it out for every tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    /// [`TRACE_FORMAT`].
    pub format: String,
    /// The game that made it.
    pub game_id: String,
    /// The seed of the run.
    pub seed: u64,
    /// The scenario of the run; empty when it resumed a save.
    pub scenario: String,
    /// Fingerprint of the content the run used (hex).
    pub content_fingerprint: String,
    /// The tick the run started at.
    pub start_tick: u64,
    /// The state the run began from.
    pub start: TraceStart,
    /// One entry per tick run.
    pub ticks: Vec<TraceTick>,
}

/// The state a traced run began from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceStart {
    /// World hash before the first tick (`0x` and 16 hex digits).
    pub hash: String,
    /// Every column, with every chunk leaf.
    pub columns: Vec<TraceColumn>,
}

/// One tick of a trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceTick {
    /// The tick that ran.
    pub tick: u64,
    /// World hash after it (`0x` and 16 hex digits).
    pub hash: String,
    /// Hash of every table after it, by table name.
    pub tables: BTreeMap<String, String>,
    /// The columns whose root changed in this tick, with the chunks whose leaf did.
    pub columns: Vec<TraceColumn>,
}

/// Writes a [`Trace`] while a run goes on.
pub(crate) struct TraceRecorder {
    /// What has been recorded.
    pub(crate) trace: Trace,
    /// The levels after the last recorded tick.
    previous: ColumnHashes,
}

impl TraceRecorder {
    /// Starts a trace of the run `sim` is about to make; `trace.start` is filled in here.
    pub(crate) fn begin(mut trace: Trace, sim: &Sim) -> TraceRecorder {
        let previous = ColumnHashes::capture(sim.world());
        trace.start = TraceStart {
            hash: hash(sim.world().hash()),
            columns: previous.full(),
        };
        TraceRecorder { trace, previous }
    }

    /// Records that `sim` ran `tick` and has the world hash `world_hash`.
    pub(crate) fn record(&mut self, sim: &Sim, tick: u64, world_hash: u64) {
        let now = ColumnHashes::capture(sim.world());
        self.trace.ticks.push(TraceTick {
            tick,
            hash: hash(world_hash),
            tables: sim
                .world()
                .table_hashes()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), hash(value)))
                .collect(),
            columns: now.changes_since(&self.previous),
        });
        self.previous = now;
    }
}

/// Ticks in `years` simulated years from the simulation's current date.
pub(crate) fn ticks_for_years(sim: &Sim, years: u32) -> Result<u64, CliError> {
    let calendar_error = |error: parva_sim::CalendarError| {
        CliError::new(
            codes::GAME_SETUP,
            format!("the calendar cannot span {years} year(s): {error}"),
        )
    };
    let clock = sim.clock();
    let tick = sim.tick();
    let now = clock.date_at(tick).map_err(calendar_error)?;
    let later = clock
        .calendar()
        .add_years(now, i64::from(years))
        .map_err(calendar_error)?;
    let day_later = clock.calendar().day_of(later).map_err(calendar_error)?;
    let day_now = clock.day_at(tick).map_err(calendar_error)?;
    u64::try_from(day_later.0 - day_now.0).map_err(|_| {
        CliError::new(
            codes::GAME_SETUP,
            "the calendar runs backwards over the span",
        )
    })
}

/// How a run is asked for: shared by `run` and `bench`.
pub(crate) fn length(sim: &Sim, years: Option<u32>, ticks: Option<u64>) -> Result<u64, CliError> {
    match (years, ticks) {
        (_, Some(ticks)) => Ok(ticks),
        (Some(years), None) => ticks_for_years(sim, years),
        (None, None) => Ok(0),
    }
}

/// The catalogue code of a tick that returned an error.
pub(crate) fn tick_code(error: &TickError) -> ErrorCode {
    match error {
        TickError::UndeclaredEventAccess { .. } => codes::SIM_UNDECLARED_EVENT_ACCESS,
        TickError::CacheMismatch { .. } => codes::SIM_CACHE_MISMATCH,
        _ => codes::SIM_FAILED,
    }
}

pub(crate) fn sim_error(error: &HeadlessError) -> CliError {
    match error {
        HeadlessError::Tick { tick, source } => CliError::new(tick_code(source), error.to_string())
            .with_details(serde_json::json!({ "tick": tick, "kind": "tick_error" })),
        HeadlessError::Panic { tick, message } => crate::guard::sim_panic(*tick, message),
    }
}

/// Adds the crash bundle of a failed run, or why there is none, to its error.
pub(crate) fn attach_bundle(error: &mut CliError, bundle: Result<CrashBundle, String>) {
    let mut details = error
        .details
        .take()
        .unwrap_or_else(|| serde_json::json!({}));
    match bundle {
        Ok(bundle) => {
            error.message.push_str(&format!(
                "; a crash bundle is in {}",
                bundle.directory.display()
            ));
            details["crash_bundle"] = serde_json::json!({
                "directory": path_text(&bundle.directory),
                "failed_tick": bundle.failed_tick,
                "recovery_tick": bundle.recovery_tick,
                "recovery_hash": hash(bundle.recovery_hash),
            });
        }
        Err(problem) => {
            details["crash_bundle_error"] = serde_json::json!({
                "code": codes::IO_WRITE.code,
                "message": problem,
            });
        }
    }
    error.details = Some(details);
}

/// Runs `run`.
pub fn run(game: &dyn Game, args: &RunArgs, log_level: LogLevel) -> Done<RunResult> {
    // The failed rows of a run that played its ticks, for what fails after them.
    let mut played = None;
    match prepare_and_execute(game, args, log_level, &mut played) {
        Ok(result) => Done::ok(result),
        Err(mut error) => {
            if let Some(failures) = played {
                add_row_failures(&mut error, &failures);
            }
            Done::failed(error)
        }
    }
}

/// The checks that come before any work: the settings and the output files.
fn prepare_and_execute(
    game: &dyn Game,
    args: &RunArgs,
    log_level: LogLevel,
    played: &mut Option<Vec<RowFailuresOut>>,
) -> Result<RunResult, CliError> {
    let settings = settings::resolve(game, &args.settings)?;
    let requested: Vec<(&'static str, &Path)> = [
        ("replay", &args.replay_out),
        ("save", &args.save_out),
        ("trace", &args.trace_out),
    ]
    .into_iter()
    .filter_map(|(kind, path)| path.as_deref().map(|path| (kind, path)))
    .collect();
    let planned = outputs::check(&requested, args.force)?;
    if args.dry_run {
        // No log file either: a dry run writes nothing.
        return execute(game, args, &settings, Some(planned), played);
    }
    settings.with_log(log_level, || execute(game, args, &settings, None, played))?
}

/// Where a run starts and what a replay of it must start from.
struct Started {
    sim: Sim,
    /// The scenario, empty for a save.
    scenario: String,
    replay_start: ReplayStart,
    /// Whether the save was made with other content.
    content_changed: bool,
}

fn setup_failed(error: &dyn std::fmt::Display) -> CliError {
    CliError::new(
        codes::GAME_SETUP,
        format!("building the simulation: {error}"),
    )
}

/// Builds the simulation a run starts from: a new game, or the world of a save.
fn start_sim(game: &dyn Game, args: &RunArgs, db: &ContentDb) -> Result<Started, CliError> {
    let Some(path) = &args.from_save else {
        let scenario = args.scenario.as_deref().unwrap_or(DEFAULT_SCENARIO);
        let sim = game
            .build_sim(db, args.seed, SimStart::New { scenario })
            .map_err(|error| setup_failed(&error))?;
        return Ok(Started {
            sim,
            scenario: scenario.to_owned(),
            replay_start: ReplayStart::Scenario {
                id: scenario.to_owned(),
            },
            content_changed: false,
        });
    };
    let limits = Limits::default();
    let bytes = read_file(path, limits.max_file_len)?;
    let registry = save_registry(game, db)?;
    let expect = Expect {
        game_id: Some(game.id().to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(game.map_fingerprint()),
    };
    let save = load_save(bytes.clone(), &registry, &expect, &limits)
        .map_err(|error| save_error(path, error))?;
    let content_changed = save
        .migration
        .as_ref()
        .is_some_and(|report| report.content_fingerprint_accepted);
    let mut sim = game
        .build_sim(db, save.resume.seed, SimStart::Loaded { world: save.world })
        .map_err(|error| match error.downcast::<SaveError>() {
            Ok(error) => save_error(path, *error),
            Err(error) => setup_failed(&error),
        })?;
    save.resume.apply_to(&mut sim);
    Ok(Started {
        sim,
        scenario: String::new(),
        replay_start: ReplayStart::Save(bytes),
        content_changed,
    })
}

/// The registry the saves of a run on `db` are written and loaded with.
fn save_registry(game: &dyn Game, db: &ContentDb) -> Result<TableRegistry, CliError> {
    game.content_registry(db)
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("save registry: {error}")))
}

/// What a save needs of content swapped in during a run.
pub(super) struct SwappedContent {
    pub(super) fingerprint: [u8; 32],
    /// The registry with the new content's ids.
    pub(super) registry: TableRegistry,
}

/// A run that reached its last tick.
pub(super) struct Completed {
    pub(super) sim: Sim,
    /// The recording, when one was asked for.
    pub(super) replay: Option<Replay>,
    pub(super) metrics: MetricsSnapshot,
    pub(super) watch: Option<WatchOut>,
    pub(super) autosave: Option<AutosaveOut>,
    /// The content the run ended with, when a swap changed it: a save of the
    /// final state belongs to that content.
    pub(super) swapped_content: Option<SwappedContent>,
    /// The exit save could not be written: reported once the other files are.
    pub(super) exit_save_error: Option<CliError>,
}

/// A run that failed.
pub(super) struct Failed {
    pub(super) error: CliError,
    /// The recording up to the failure: it reproduces it.
    pub(super) replay: Option<Replay>,
}

/// Runs the plain headless loop: no autosave, no fault, no content reload.
#[allow(clippy::too_many_arguments)]
fn execute_plain(
    game: &dyn Game,
    args: &RunArgs,
    settings: &Settings,
    db: &ContentDb,
    identity: SaveIdentity,
    replay_start: ReplayStart,
    ticks: u64,
    mut sim: Sim,
    recorder: &mut Option<TraceRecorder>,
) -> Result<Completed, Box<Failed>> {
    let start_tick = sim.tick();
    let start_hash = sim.world().hash();
    let options = HeadlessOptions::new(Until::Ticks(ticks)).measured(args.measure);
    let outcome = run_headless_with(&mut sim, &options, |sim, report| {
        if let Some(recorder) = recorder.as_mut() {
            recorder.record(sim, report.tick, report.hash);
        }
    });
    let record = |sim: &Sim, identity: SaveIdentity, start: ReplayStart| {
        Replay::record(sim, identity, start, start_tick, args.hash_interval).with_origin(
            settings.build.to_string(),
            Some(settings.config.mode.as_str()),
        )
    };
    match outcome {
        Ok(report) => Ok(Completed {
            replay: args
                .replay_out
                .is_some()
                .then(|| record(&sim, identity, replay_start)),
            metrics: report.metrics,
            watch: None,
            autosave: None,
            swapped_content: None,
            exit_save_error: None,
            sim,
        }),
        Err(failure) => {
            let mut error = sim_error(&failure);
            if let Some(dirs) = &settings.dirs
                && settings.config.recovery.enabled
                && !args.dry_run
            {
                let bundle = game
                    .content_registry(db)
                    .map_err(|problem| format!("save registry: {problem}"))
                    .and_then(|registry| {
                        write_headless_bundle(
                            &settings.config.recovery_config(dirs, &settings.build),
                            &SaveContext::new(identity.clone(), registry),
                            &sim,
                            replay_start.clone(),
                            start_tick,
                            start_hash,
                            &failure,
                        )
                        .map_err(|problem| problem.to_string())
                    });
                attach_bundle(&mut error, bundle);
            }
            add_row_failures(&mut error, &row_failures(&sim));
            Err(Box::new(Failed {
                error,
                replay: args
                    .replay_out
                    .is_some()
                    .then(|| record(&sim, identity, replay_start)),
            }))
        }
    }
}

/// Writes the replay of a failed run and says in the error where it is.
fn keep_failed_replay(failure: &mut CliError, path: &Path, replay: &Replay) {
    let written = replay_bytes(replay).and_then(|bytes| write_file(path, &bytes));
    let mut details = failure
        .details
        .take()
        .unwrap_or_else(|| serde_json::json!({}));
    match written {
        Ok(()) => {
            failure.message.push_str(&format!(
                "; the replay up to the failure is in {}",
                path.display()
            ));
            details["replay"] = serde_json::json!(path_text(path));
        }
        Err(problem) => {
            details["replay_error"] = serde_json::json!({
                "code": problem.code.code,
                "message": problem.message,
            });
        }
    }
    failure.details = Some(details);
}

fn replay_bytes(replay: &Replay) -> Result<Vec<u8>, CliError> {
    encode_replay(replay, &SaveOptions::default()).map_err(|error| {
        let code = match error {
            SaveError::IncompleteCommandLog { .. } => codes::REPLAY_INCOMPLETE_LOG,
            _ => codes::SAVE_INVALID,
        };
        CliError::new(code, format!("encoding the replay: {error}"))
    })
}

fn execute(
    game: &dyn Game,
    args: &RunArgs,
    settings: &Settings,
    planned: Option<Vec<PlannedFile>>,
    played: &mut Option<Vec<RowFailuresOut>>,
) -> Result<RunResult, CliError> {
    // The content files are noted before they are read, so that a change made
    // while the run starts is not missed.
    let watch = (settings.watch && planned.is_none()).then(|| Watch::baseline(game, &args.content));
    let loaded = load_content(game, &args.content)?;
    let Started {
        mut sim,
        scenario,
        replay_start,
        content_changed,
    } = start_sim(game, args, &loaded.db)?;
    let seed = sim.config().seed;
    let start_tick = sim.tick();
    let ticks = length(&sim, args.years, args.ticks)?;
    let end_tick = start_tick.saturating_add(ticks);
    if let Some(fault) = settings.fault
        && !(start_tick..end_tick).contains(&fault.tick())
    {
        return Err(CliError::new(
            codes::USAGE_INVALID,
            format!(
                "--inject-fault: tick {} is not one this run computes (from tick {start_tick}, {ticks} tick(s))",
                fault.tick()
            ),
        ));
    }
    settings.apply_to(&mut sim);
    args.threads.apply_to(&mut sim)?;
    let identity = identity(game, &loaded.db);
    let content = ContentInfo::of(&loaded.db);

    let tracing_ticks = args.trace_out.is_some() && planned.is_none();
    let mut recorder = tracing_ticks.then(|| {
        TraceRecorder::begin(
            Trace {
                format: TRACE_FORMAT.to_owned(),
                game_id: game.id().to_owned(),
                seed,
                scenario: scenario.clone(),
                content_fingerprint: loaded.db.fingerprint().to_hex(),
                start_tick,
                start: TraceStart {
                    hash: String::new(),
                    columns: Vec::new(),
                },
                ticks: Vec::new(),
            },
            &sim,
        )
    });

    // Built before the content moves into the host.
    let exit_registry = if args.save_out.is_some() && planned.is_none() {
        Some(save_registry(game, &loaded.db)?)
    } else {
        None
    };
    // A dry run computes no tick and makes no host: the plain loop over zero ticks.
    let outcome = if settings.needs_host() && planned.is_none() {
        hosted::execute(
            Hosted {
                game,
                settings,
                identity: identity.clone(),
                replay_start,
                ticks,
                hash_interval: args.hash_interval,
                record_replay: args.replay_out.is_some(),
                measure: args.measure,
            },
            sim,
            loaded.db,
            watch,
            &mut recorder,
        )
    } else {
        let ticks = if planned.is_some() { 0 } else { ticks };
        execute_plain(
            game,
            args,
            settings,
            &loaded.db,
            identity.clone(),
            replay_start,
            ticks,
            sim,
            &mut recorder,
        )
    };
    let Completed {
        sim,
        replay,
        metrics,
        watch,
        autosave,
        swapped_content,
        exit_save_error,
    } = match outcome {
        Ok(completed) => completed,
        Err(failed) => {
            let Failed { mut error, replay } = *failed;
            // The logs of a failed run reproduce the failure: keep them.
            if let (Some(path), Some(replay)) = (&args.replay_out, &replay) {
                keep_failed_replay(&mut error, path, replay);
            }
            return Err(error);
        }
    };

    *played = Some(row_failures(&sim));
    let mut files = Vec::new();
    // A replay the run cannot give is reported once the other files are
    // written: the run itself ended well, and its state must not be lost.
    let mut replay_error = None;
    if planned.is_none() {
        if let (Some(path), Some(replay)) = (&args.replay_out, &replay) {
            match replay_bytes(replay) {
                Ok(bytes) => {
                    write_file(path, &bytes)?;
                    files.push(written("replay", path, bytes.len()));
                }
                Err(error) => replay_error = Some(error),
            }
        }
        if let (Some(path), Some(mut registry)) = (&args.save_out, exit_registry) {
            // The replay names the content the run started with and carries the
            // swaps; a save is one state and names the content it ran with.
            let mut identity = identity.clone();
            if let Some(swapped) = swapped_content {
                identity.content_fingerprint = swapped.fingerprint;
                registry = swapped.registry;
            }
            let bytes = encode_sim(&sim, &identity, &registry, &SaveOptions::default()).map_err(
                |error| CliError::new(codes::SAVE_INVALID, format!("encoding the save: {error}")),
            )?;
            write_file(path, &bytes)?;
            files.push(written("save", path, bytes.len()));
        }
        if let (Some(path), Some(recorder)) = (&args.trace_out, &recorder) {
            let bytes = serde_json::to_vec(&recorder.trace).map_err(|error| {
                CliError::new(codes::INTERNAL, format!("encoding the trace: {error}"))
            })?;
            write_file(path, &bytes)?;
            files.push(written("trace", path, bytes.len()));
        }
    }

    if let Some(error) = replay_error.or(exit_save_error) {
        return Err(error);
    }

    // What the engine did itself (content swaps) is not a command of anyone.
    let (applied, rejected) = sim
        .command_log()
        .sourced()
        .filter(|(_, source)| *source != CommandSource::Engine)
        .fold(
            (0u64, 0u64),
            |(applied, rejected), (record, _)| match record.outcome {
                CommandOutcome::Applied => (applied + 1, rejected),
                CommandOutcome::Rejected { .. } => (applied, rejected + 1),
            },
        );
    Ok(RunResult {
        game: GameInfo::of(game),
        content,
        seed,
        start: if args.from_save.is_some() {
            "save"
        } else {
            "scenario"
        }
        .to_owned(),
        content_changed,
        scenario,
        start_tick,
        end_tick: sim.tick(),
        ticks_run: sim.tick() - start_tick,
        end_date: sim
            .date()
            .map_or_else(|error| format!("<{error}>"), |date| date.to_string()),
        final_hash: hash(sim.world().hash()),
        commands: CommandCounts { applied, rejected },
        metrics: MetricsOut::of(&metrics, args.measure),
        files,
        dry_run: planned.is_some(),
        planned: planned.map(|files| PlanOut {
            ticks,
            end_tick,
            files,
        }),
        watch,
        autosave,
        row_failures: row_failures(&sim),
    })
}

fn written(kind: &str, path: &std::path::Path, bytes: usize) -> WrittenFile {
    WrittenFile {
        kind: kind.to_owned(),
        path: path_text(path),
        bytes: bytes as u64,
    }
}
