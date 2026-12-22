//! `run`: run the simulation headlessly.
//!
//! Builds the content, builds the game's simulation from it (a new game of a
//! scenario, or the world of a save: `--from-save`), runs it to the requested
//! tick without waiting for any clock, and reports the final hash. The same seed,
//! content and scenario give the same hash on every machine, and a run resumed
//! from a save reaches the hash the uninterrupted run reaches. Optionally records
//! the run as a replay, a save, or a per-tick hash trace.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Args;
use parva_host::{HeadlessError, HeadlessOptions, MetricsSnapshot, Until, run_headless_with};
use parva_save::{
    Expect, Limits, Replay, ReplayStart, SaveOptions, encode_replay, encode_sim, load_save,
};
use parva_sim::Stage;
use parva_sim::{CommandOutcome, Sim, TickReport};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::columns::{ColumnHashes, TraceColumn};
use super::{
    ContentArgs, ContentInfo, GameInfo, hash, identity, load_content, path_text, read_file,
    save_error, write_file,
};
use crate::codes;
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

    /// Records the tick `report` describes.
    pub(crate) fn record(&mut self, sim: &Sim, report: &TickReport) {
        let now = ColumnHashes::capture(sim.world());
        self.trace.ticks.push(TraceTick {
            tick: report.tick,
            hash: hash(report.hash),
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

pub(crate) fn sim_error(error: &HeadlessError) -> CliError {
    match error {
        HeadlessError::Tick { tick, .. } => CliError::new(codes::SIM_FAILED, error.to_string())
            .with_details(serde_json::json!({ "tick": tick, "kind": "tick_error" })),
        HeadlessError::Panic { tick, message } => crate::guard::sim_panic(*tick, message),
    }
}

/// Runs `run`.
pub fn run(game: &dyn Game, args: &RunArgs) -> Done<RunResult> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

/// Where a run starts and what a replay of it must start from.
struct Started {
    sim: Sim,
    /// The scenario, empty for a save.
    scenario: String,
    replay_start: ReplayStart,
}

fn setup_failed(error: &dyn std::fmt::Display) -> CliError {
    CliError::new(
        codes::GAME_SETUP,
        format!("building the simulation: {error}"),
    )
}

/// Builds the simulation a run starts from: a new game, or the world of a save.
fn start_sim(
    game: &dyn Game,
    args: &RunArgs,
    db: &parva_content::ContentDb,
) -> Result<Started, CliError> {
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
        });
    };
    let limits = Limits::default();
    let bytes = read_file(path, limits.max_file_len)?;
    let registry = game
        .table_registry()
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("save registry: {error}")))?;
    let expect = Expect {
        game_id: Some(game.id().to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(game.map_fingerprint()),
    };
    let save = load_save(bytes.clone(), &registry, &expect, &limits)
        .map_err(|error| save_error(path, error))?;
    let mut sim = game
        .build_sim(db, save.resume.seed, SimStart::Loaded { world: save.world })
        .map_err(|error| setup_failed(&error))?;
    save.resume.apply_to(&mut sim);
    Ok(Started {
        sim,
        scenario: String::new(),
        replay_start: ReplayStart::Save(bytes),
    })
}

fn execute(game: &dyn Game, args: &RunArgs) -> Result<RunResult, CliError> {
    let loaded = load_content(game, &args.content)?;
    let Started {
        mut sim,
        scenario,
        replay_start,
    } = start_sim(game, args, &loaded.db)?;
    let seed = sim.config().seed;
    let start_tick = sim.tick();
    let ticks = length(&sim, args.years, args.ticks)?;
    let identity = identity(game, &loaded.db);

    let mut recorder = args.trace_out.as_ref().map(|_| {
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
    let options = HeadlessOptions::new(Until::Ticks(ticks)).measured(args.measure);
    let outcome = run_headless_with(&mut sim, &options, |sim, report| {
        if let Some(recorder) = recorder.as_mut() {
            recorder.record(sim, report);
        }
    });

    let mut files = Vec::new();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            // The logs of a failed run reproduce the failure: keep them.
            let mut failure = sim_error(&error);
            if let Some(path) = &args.replay_out {
                let replay = Replay::record(
                    &sim,
                    identity,
                    replay_start.clone(),
                    start_tick,
                    args.hash_interval,
                );
                let written = encode_replay(&replay, &SaveOptions::default())
                    .map_err(|error| {
                        CliError::new(codes::SAVE_INVALID, format!("encoding the replay: {error}"))
                    })
                    .and_then(|bytes| write_file(path, &bytes));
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
            return Err(failure);
        }
    };

    if let Some(path) = &args.replay_out {
        let replay = Replay::record(
            &sim,
            identity.clone(),
            replay_start,
            start_tick,
            args.hash_interval,
        );
        let bytes = encode_replay(&replay, &SaveOptions::default()).map_err(|error| {
            CliError::new(codes::SAVE_INVALID, format!("encoding the replay: {error}"))
        })?;
        write_file(path, &bytes)?;
        files.push(written("replay", path, bytes.len()));
    }
    if let Some(path) = &args.save_out {
        let registry = game
            .table_registry()
            .map_err(|error| CliError::new(codes::GAME_SETUP, format!("save registry: {error}")))?;
        let bytes =
            encode_sim(&sim, &identity, &registry, &SaveOptions::default()).map_err(|error| {
                CliError::new(codes::SAVE_INVALID, format!("encoding the save: {error}"))
            })?;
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

    let (applied, rejected) =
        sim.command_log()
            .records()
            .iter()
            .fold((0u64, 0u64), |(applied, rejected), record| {
                match record.outcome {
                    CommandOutcome::Applied => (applied + 1, rejected),
                    CommandOutcome::Rejected { .. } => (applied, rejected + 1),
                }
            });
    Ok(RunResult {
        game: GameInfo::of(game),
        content: ContentInfo::of(&loaded.db),
        seed,
        start: if args.from_save.is_some() {
            "save"
        } else {
            "scenario"
        }
        .to_owned(),
        scenario,
        start_tick: report.start_tick,
        end_tick: report.end_tick,
        ticks_run: report.ticks_run,
        end_date: sim
            .date()
            .map_or_else(|error| format!("<{error}>"), |date| date.to_string()),
        final_hash: hash(report.final_hash),
        commands: CommandCounts { applied, rejected },
        metrics: MetricsOut::of(&report.metrics, args.measure),
        files,
    })
}

fn written(kind: &str, path: &std::path::Path, bytes: usize) -> WrittenFile {
    WrittenFile {
        kind: kind.to_owned(),
        path: path_text(path),
        bytes: bytes as u64,
    }
}
