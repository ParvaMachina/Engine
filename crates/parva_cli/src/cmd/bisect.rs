//! `bisect`: find the first tick, and the table, where a replay diverges.
//!
//! A replay run on a build that behaves differently from the one that recorded
//! it stops matching its recorded hashes. `bisect` re-runs the replay and
//! reports where:
//!
//! - **tick level** (always): the first tick whose world hash differs from the
//!   recording. The replay keeps every `--hash-interval`-th hash, so when it
//!   keeps fewer than all of them the answer is a window (`window_start..=tick`)
//!   rather than one tick, and `exact` is `false`.
//! - **table level** (with `--trace`): a trace written by `run --trace-out` on the
//!   reference build holds the hash of every table after every tick. Bisecting
//!   against it names the first tick *and* the tables whose hash differs there.
//!
//! Finding a divergence is the command's result, so it exits `0`; `diverged:
//! false` says the replay reproduced. Row and column level (M2) is not here.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Args;
use parva_save::ReplayStart;
use parva_sim::CommandRecord;
use schemars::JsonSchema;
use serde::Serialize;

use super::replay::{Prepared, prepare};
use super::run::{TRACE_FORMAT, Trace};
use super::{ContentArgs, GameInfo, hash, path_text, read_file};
use crate::codes;
use crate::game::Game;
use crate::guard::catch_sim;
use crate::output::{CliError, Done, Render};

/// Most bytes a trace file may hold.
const MAX_TRACE_BYTES: u64 = 1 << 30;

/// Arguments of `bisect`.
#[derive(Args, Clone, Debug)]
pub struct BisectArgs {
    /// The replay file.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    /// A trace from the reference build (`run --trace-out`); adds table level.
    #[arg(long, value_name = "FILE")]
    pub trace: Option<PathBuf>,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// Run even when the replay was recorded with other content or another map.
    #[arg(long)]
    pub ignore_identity: bool,
}

/// A table whose hash differs at the diverging tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TableDiff {
    /// The table.
    pub table: String,
    /// Its hash in the reference (`null` when the reference has no such table).
    pub expected_hash: Option<String>,
    /// Its hash in this run (`null` when this run has no such table).
    pub actual_hash: Option<String>,
}

/// Result of `bisect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BisectResult {
    /// The game.
    pub game: GameInfo,
    /// The replay file.
    pub file: String,
    /// `trace` when a trace was compared, `replay_hashes` when the replay's own hashes were.
    pub compared_against: String,
    /// Whether the run diverged.
    pub diverged: bool,
    /// The first tick whose hash differs.
    pub tick: Option<u64>,
    /// First tick that can be the divergence: the tick after the last matching
    /// hash. Equals `tick` when `exact`.
    pub window_start: Option<u64>,
    /// Whether `tick` is the first diverging tick, not just the first one checked.
    pub exact: Option<bool>,
    /// The recorded world hash at `tick`.
    pub expected_hash: Option<String>,
    /// This run's world hash at `tick`.
    pub actual_hash: Option<String>,
    /// Tables that differ at `tick`; `null` without a trace.
    pub tables: Option<Vec<TableDiff>>,
    /// Hashes compared before the divergence (or in all, when none).
    pub hashes_checked: u64,
}

impl Render for BisectResult {
    fn text(&self) -> String {
        if !self.diverged {
            return format!(
                "{}: no divergence ({} hashes compared against {})",
                self.file, self.hashes_checked, self.compared_against
            );
        }
        let tick = self.tick.unwrap_or_default();
        let mut text = if self.exact == Some(true) {
            format!("{}: first divergence at tick {tick}", self.file)
        } else {
            format!(
                "{}: first divergence at tick {} or after tick {} (the replay keeps sparse hashes)",
                self.file,
                tick,
                self.window_start.unwrap_or_default().saturating_sub(1)
            )
        };
        text.push_str(&format!(
            "\nrecorded {}, got {}",
            self.expected_hash.as_deref().unwrap_or("-"),
            self.actual_hash.as_deref().unwrap_or("-")
        ));
        match &self.tables {
            Some(tables) if tables.is_empty() => {
                text.push_str("\nno table hash differs (the difference is outside the tables)");
            }
            Some(tables) => {
                for table in tables {
                    text.push_str(&format!(
                        "\ntable {}: recorded {}, got {}",
                        table.table,
                        table.expected_hash.as_deref().unwrap_or("-"),
                        table.actual_hash.as_deref().unwrap_or("-")
                    ));
                }
            }
            None => text.push_str("\n(pass --trace for the table level)"),
        }
        text
    }
}

fn read_trace(path: &std::path::Path) -> Result<Trace, CliError> {
    let bytes = read_file(path, MAX_TRACE_BYTES)?;
    let trace: Trace = serde_json::from_slice(&bytes).map_err(|error| {
        CliError::new(
            codes::TRACE_INVALID,
            format!("{}: not a trace file: {error}", path.display()),
        )
    })?;
    if trace.format != TRACE_FORMAT {
        return Err(CliError::new(
            codes::TRACE_INVALID,
            format!(
                "{}: trace format `{}`, this build reads `{TRACE_FORMAT}`",
                path.display(),
                trace.format
            ),
        ));
    }
    Ok(trace)
}

/// Runs `bisect`.
pub fn run(game: &dyn Game, args: &BisectArgs) -> Done<BisectResult> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &BisectArgs) -> Result<BisectResult, CliError> {
    let Prepared {
        replay,
        mut sim,
        content,
    } = prepare(game, &args.file, &args.content, args.ignore_identity)?;
    let trace = args.trace.as_deref().map(read_trace).transpose()?;
    if let Some(trace) = &trace {
        let mismatch = |what: &str, trace: String, replay: String| {
            CliError::new(
                codes::TRACE_INVALID,
                format!(
                    "the trace is from another run: its {what} is {trace}, the replay's is {replay}"
                ),
            )
        };
        if trace.game_id != game.id() {
            return Err(mismatch(
                "game",
                trace.game_id.clone(),
                game.id().to_owned(),
            ));
        }
        if trace.seed != replay.seed {
            return Err(mismatch(
                "seed",
                trace.seed.to_string(),
                replay.seed.to_string(),
            ));
        }
        if trace.start_tick != replay.start_tick {
            return Err(mismatch(
                "start tick",
                trace.start_tick.to_string(),
                replay.start_tick.to_string(),
            ));
        }
        if let ReplayStart::Scenario { id } = &replay.start
            && &trace.scenario != id
        {
            return Err(mismatch("scenario", trace.scenario.clone(), id.clone()));
        }
        if !args.ignore_identity && trace.content_fingerprint != content.fingerprint {
            return Err(mismatch(
                "content",
                trace.content_fingerprint.clone(),
                content.fingerprint.clone(),
            ));
        }
    }

    // What to compare each tick with: the trace (every tick, with tables), or
    // the replay's own recorded hashes.
    let trace_by_tick: Option<BTreeMap<u64, &super::run::TraceTick>> =
        trace.as_ref().map(|trace| {
            trace
                .ticks
                .iter()
                .map(|entry| (entry.tick, entry))
                .collect()
        });
    let recorded: BTreeMap<u64, u64> = replay.tick_hashes.iter().copied().collect();

    let mut next_command = 0usize;
    let mut checked = 0u64;
    let mut last_match: Option<u64> = None;
    for tick in replay.start_tick..replay.end_tick {
        while let Some(command) = replay.commands.get(next_command) {
            if command.tick != tick {
                break;
            }
            let record = CommandRecord {
                tick: command.tick,
                issuer: parva_sim::Issuer(command.issuer),
                seq: command.seq,
                kind: command.kind.clone(),
                payload: command.payload.clone(),
                outcome: parva_sim::CommandOutcome::Applied,
            };
            sim.submit_record(&record).map_err(|error| {
                CliError::new(
                    codes::REPLAY_START,
                    format!("command {next_command} of the log could not be queued: {error}"),
                )
            })?;
            next_command += 1;
        }
        let report = catch_sim(&mut sim, |sim| sim.step())?.map_err(|error| {
            CliError::new(codes::SIM_FAILED, format!("tick {tick} failed: {error}"))
                .with_details(serde_json::json!({ "tick": tick, "kind": "tick_error" }))
        })?;

        let (expected, tables) = match &trace_by_tick {
            Some(by_tick) => match by_tick.get(&tick) {
                Some(entry) => (Some(entry.hash.clone()), Some(&entry.tables)),
                None => (None, None),
            },
            None => (recorded.get(&tick).map(|value| hash(*value)), None),
        };
        let Some(expected) = expected else {
            continue;
        };
        checked += 1;
        let actual = hash(report.hash);
        if expected == actual {
            last_match = Some(tick);
            continue;
        }
        let window_start = last_match.map_or(replay.start_tick, |tick| tick + 1);
        let table_diffs = tables.map(|reference| diff_tables(reference, &sim));
        return Ok(BisectResult {
            game: GameInfo::of(game),
            file: path_text(&args.file),
            compared_against: compared_against(trace.is_some()),
            diverged: true,
            tick: Some(tick),
            window_start: Some(window_start),
            exact: Some(window_start == tick),
            expected_hash: Some(expected),
            actual_hash: Some(actual),
            tables: table_diffs,
            hashes_checked: checked - 1,
        });
    }
    Ok(BisectResult {
        game: GameInfo::of(game),
        file: path_text(&args.file),
        compared_against: compared_against(trace.is_some()),
        diverged: false,
        tick: None,
        window_start: None,
        exact: None,
        expected_hash: None,
        actual_hash: None,
        tables: None,
        hashes_checked: checked,
    })
}

fn compared_against(trace: bool) -> String {
    if trace { "trace" } else { "replay_hashes" }.to_owned()
}

/// The tables whose hash in `sim` differs from `reference`, by name.
fn diff_tables(reference: &BTreeMap<String, String>, sim: &parva_sim::Sim) -> Vec<TableDiff> {
    let actual: BTreeMap<String, String> = sim
        .world()
        .table_hashes()
        .into_iter()
        .map(|(name, value)| (name.to_owned(), hash(value)))
        .collect();
    let mut names: Vec<&String> = reference.keys().chain(actual.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter(|name| reference.get(*name) != actual.get(*name))
        .map(|name| TableDiff {
            table: name.clone(),
            expected_hash: reference.get(name).cloned(),
            actual_hash: actual.get(name).cloned(),
        })
        .collect()
}
