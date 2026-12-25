//! `bisect`: find where a run diverges, as narrowly as what is known allows.
//!
//! A replay run on a build that behaves differently from the one that recorded
//! it stops matching its recorded hashes. `bisect` re-runs the replay and
//! reports where. How far down it can say depends on what it can compare with:
//!
//! - **the replay's own hashes** (nothing else given): the first tick whose
//!   world hash differs. The replay keeps every `--hash-interval`-th hash, so
//!   when it keeps fewer than all of them the answer is a window
//!   (`window_start..=tick`) rather than one tick, and `exact` is `false`.
//! - **a trace** (`--trace`, written by `run --trace-out` on the reference
//!   build; `parva-trace-2`): the first tick, the tables whose hash differs, the
//!   columns whose root differs and, in each, the chunks whose leaf differs
//!   with the rows they cover. The reference build's cells are not in a trace,
//!   so the rows are a range, not a row.
//! - **a second replay** (`--against`): both replays are played here, tick by
//!   tick, so the reference's cells exist too. The answer is the first tick, the
//!   tables, and the cells that differ: table, row, column and both values. The
//!   two are compared as this build plays them, so each is also checked against
//!   its own hashes: one that this build does not reproduce is named, with the
//!   first tick whose hash differs, since it is then no reference for the run
//!   that recorded it.
//!
//! A replay with content swaps is played with its swaps. Finding a divergence
//! is the command's result, so it exits `0`; `diverged: false` says the run
//! reproduced.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Args;
use parva_save::ReplayStart;
use parva_sim::{Sim, TickReport, diff};
use schemars::JsonSchema;
use serde::Serialize;

use super::columns::{ColumnDiff, ColumnHashes, ReferenceColumns};
use super::diff::ChangeOut;
use super::playback::Player;
use super::replay::{Prepared, prepare};
use super::run::{MAX_TICKS, TRACE_FORMAT, Trace, TraceTick};
use super::state::check_playable;
use super::{ContentArgs, GameInfo, hash, path_text, read_file};
use crate::codes;
use crate::game::Game;
use crate::output::{CliError, Done, Render};

/// Most bytes a trace file may hold.
const MAX_TRACE_BYTES: u64 = 1 << 30;

/// Most cell differences `--limit` accepts.
pub const MAX_BISECT_LIMIT: u32 = 1_000;

/// Arguments of `bisect`.
#[derive(Args, Clone, Debug)]
pub struct BisectArgs {
    /// The replay file.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    /// A trace from the reference build (`run --trace-out`); adds the table,
    /// column and chunk levels.
    #[arg(long, value_name = "FILE", conflicts_with = "against")]
    pub trace: Option<PathBuf>,
    /// A second replay to play next to the first, from the same start tick;
    /// adds the cell level: the rows and both values.
    #[arg(long, value_name = "FILE")]
    pub against: Option<PathBuf>,
    /// Content layers of the second replay (default: the same as the first).
    #[arg(
        long = "against-content",
        value_name = "DIR",
        requires = "against",
        // `requires` alone is waived beside `--trace`, which excludes `--against`.
        conflicts_with = "trace"
    )]
    pub against_content: Vec<PathBuf>,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// Run even when a replay was recorded with other content or another map.
    #[arg(long)]
    pub ignore_identity: bool,
    /// With `--against`: most cell differences to list (1 to 1000).
    #[arg(
        long,
        default_value_t = 16,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_BISECT_LIMIT))
    )]
    pub limit: u32,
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

/// With `--against`: a replay that this build does not play the way it was
/// recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NotReproduced {
    /// The replay file.
    pub file: String,
    /// The first recorded tick whose hash differs, or the tick that could not be
    /// played.
    pub tick: u64,
    /// First tick that can be the divergence: the tick after the last matching
    /// hash. Equals `tick` when the replay keeps a hash of every tick.
    pub window_start: u64,
    /// The hash the replay recorded for `tick`; `null` when `tick` could not be
    /// played.
    pub recorded_hash: Option<String>,
    /// This build's hash at `tick`; `null` when `tick` could not be played.
    pub actual_hash: Option<String>,
    /// Why `tick` could not be played, after the comparison had ended; `null`
    /// for a differing hash.
    pub error: Option<String>,
}

/// Result of `bisect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BisectResult {
    /// The game.
    pub game: GameInfo,
    /// The replay file.
    pub file: String,
    /// `trace` when a trace was compared, `replay` when a second replay was
    /// played, `replay_hashes` when the replay's own hashes were.
    pub compared_against: String,
    /// The second replay, with `--against`.
    pub against: Option<String>,
    /// Whether the run diverged.
    pub diverged: bool,
    /// The first tick whose hash differs.
    pub tick: Option<u64>,
    /// First tick that can be the divergence: the tick after the last matching
    /// hash. Equals `tick` when `exact`.
    pub window_start: Option<u64>,
    /// Whether `tick` is the first diverging tick, not just the first one checked.
    pub exact: Option<bool>,
    /// The finest level the answer reaches: `tick`, `table`, `column`, `chunk`
    /// or `cell`; `null` when the run did not diverge.
    pub level: Option<String>,
    /// The reference's world hash at `tick`.
    pub expected_hash: Option<String>,
    /// This run's world hash at `tick`.
    pub actual_hash: Option<String>,
    /// Tables that differ at `tick`; `null` without a trace or a second replay.
    pub tables: Option<Vec<TableDiff>>,
    /// Columns that differ at `tick`, with the rows of the chunks that differ;
    /// `null` without a trace.
    pub columns: Option<Vec<ColumnDiff>>,
    /// What differs at `tick`, cell by cell (`before` is the second replay,
    /// `after` this one); `null` without a second replay.
    pub changes: Option<Vec<ChangeOut>>,
    /// Whether there are more differences than `--limit` listed.
    pub changes_truncated: Option<bool>,
    /// Hashes compared before the divergence (or in all, when none).
    pub hashes_checked: u64,
    /// With `--against`: the replays that do not reproduce their own recorded
    /// hashes, the first one first; empty when both do. `null` otherwise.
    pub not_reproduced: Option<Vec<NotReproduced>>,
}

impl Render for BisectResult {
    fn text(&self) -> String {
        let mut text = self.comparison_text();
        for replay in self.not_reproduced.iter().flatten() {
            text.push('\n');
            text.push_str(&replay.text());
        }
        text
    }
}

impl NotReproduced {
    fn text(&self) -> String {
        let how = match &self.error {
            Some(error) => format!("tick {} could not be played: {error}", self.tick),
            None => {
                let mut how = format!(
                    "first differing hash at tick {} (recorded {}, got {})",
                    self.tick,
                    self.recorded_hash.as_deref().unwrap_or("-"),
                    self.actual_hash.as_deref().unwrap_or("-")
                );
                if self.window_start < self.tick {
                    how.push_str(&format!(
                        "; the run can have diverged from tick {} on",
                        self.window_start
                    ));
                }
                how
            }
        };
        format!(
            "warning: {} does not reproduce its own recording: {how}",
            self.file
        )
    }
}

impl BisectResult {
    fn comparison_text(&self) -> String {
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
            None => text.push_str("\n(pass --trace or --against for more)"),
        }
        for column in self.columns.iter().flatten() {
            text.push_str(&format!("\ncolumn {}.{}", column.table, column.column));
            for chunk in &column.chunks {
                text.push_str(&format!(
                    "\n  chunk {}: rows {}..{}",
                    chunk.chunk, chunk.row_start, chunk.row_end
                ));
            }
            let listed = column.chunks.len() as u32;
            if column.chunks_differing > listed {
                text.push_str(&format!(
                    "\n  ... and {} more chunk(s)",
                    column.chunks_differing - listed
                ));
            }
        }
        for change in self.changes.iter().flatten() {
            text.push_str("\n  ");
            text.push_str(&change.text());
        }
        if self.changes_truncated == Some(true) {
            text.push_str("\n  ... more differences than the limit");
        }
        text
    }
}

fn trace_invalid(path: &Path, reason: impl std::fmt::Display) -> CliError {
    CliError::new(
        codes::TRACE_INVALID,
        format!("{}: not a trace file: {reason}", path.display()),
    )
}

fn read_trace(path: &Path) -> Result<Trace, CliError> {
    let bytes = read_file(path, MAX_TRACE_BYTES)?;
    // The format tag first, so that a trace of another version says so instead
    // of failing on a field it does not have.
    #[derive(serde::Deserialize)]
    struct Tagged {
        format: String,
    }
    let tagged: Tagged =
        serde_json::from_slice(&bytes).map_err(|error| trace_invalid(path, error))?;
    if tagged.format != TRACE_FORMAT {
        return Err(CliError::new(
            codes::TRACE_INVALID,
            format!(
                "{}: trace format `{}`, this build reads `{TRACE_FORMAT}`; record the reference run again with `run --trace-out`",
                path.display(),
                tagged.format
            ),
        ));
    }
    let trace: Trace =
        serde_json::from_slice(&bytes).map_err(|error| trace_invalid(path, error))?;
    // The entries are folded one after the other, so they must come one after the other.
    for (offset, entry) in trace.ticks.iter().enumerate() {
        if trace.start_tick.checked_add(offset as u64) != Some(entry.tick) {
            return Err(trace_invalid(
                path,
                format!(
                    "entry {offset} is for tick {}, the trace starts at {} and must have one entry per tick",
                    entry.tick, trace.start_tick
                ),
            ));
        }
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
    let prepared = prepare(game, &args.file, &args.content, args.ignore_identity)?;
    match &args.against {
        Some(other) => against(game, args, prepared, other),
        None => against_hashes(game, args, prepared),
    }
}

/// The tables whose hash differs between two simulations, by name.
fn diff_tables(reference: &BTreeMap<String, String>, sim: &Sim) -> Vec<TableDiff> {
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

fn table_hashes(sim: &Sim) -> BTreeMap<String, String> {
    sim.world()
        .table_hashes()
        .into_iter()
        .map(|(name, value)| (name.to_owned(), hash(value)))
        .collect()
}

fn compared_against(trace: bool) -> String {
    if trace { "trace" } else { "replay_hashes" }.to_owned()
}

/// A result with nothing found yet.
fn clean_result(
    game: &dyn Game,
    args: &BisectArgs,
    compared_against: String,
    checked: u64,
) -> BisectResult {
    BisectResult {
        game: GameInfo::of(game),
        file: path_text(&args.file),
        compared_against,
        against: args.against.as_deref().map(path_text),
        diverged: false,
        tick: None,
        window_start: None,
        exact: None,
        level: None,
        expected_hash: None,
        actual_hash: None,
        tables: None,
        columns: None,
        changes: None,
        changes_truncated: None,
        hashes_checked: checked,
        not_reproduced: None,
    }
}

/// The checks that say whether `trace` is of the run `prepared` is the replay of.
fn check_trace(
    game: &dyn Game,
    args: &BisectArgs,
    trace: &Trace,
    prepared: &Prepared,
) -> Result<(), CliError> {
    let replay = &prepared.replay;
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
    match &replay.start {
        ReplayStart::Scenario { id } => {
            if &trace.scenario != id {
                return Err(mismatch("scenario", trace.scenario.clone(), id.clone()));
            }
        }
        ReplayStart::Save(_) => {
            // A replay from a save is the run that resumed one: no scenario, and
            // the world it began from is the save's, whatever the build.
            if !trace.scenario.is_empty() {
                return Err(mismatch(
                    "start",
                    format!("scenario `{}`", trace.scenario),
                    "an embedded save".to_owned(),
                ));
            }
            let start = hash(prepared.sim.world().hash());
            if trace.start.hash != start {
                return Err(mismatch(
                    "start state",
                    trace.start.hash.clone(),
                    format!("{start} (the embedded save)"),
                ));
            }
        }
    }
    if !args.ignore_identity && trace.content_fingerprint != prepared.content.fingerprint {
        return Err(mismatch(
            "content",
            trace.content_fingerprint.clone(),
            prepared.content.fingerprint.clone(),
        ));
    }
    Ok(())
}

/// Plays the replay and compares each tick with the replay's own hashes, or
/// with a trace.
fn against_hashes(
    game: &dyn Game,
    args: &BisectArgs,
    prepared: Prepared,
) -> Result<BisectResult, CliError> {
    let trace = args.trace.as_deref().map(read_trace).transpose()?;
    if let Some(trace) = &trace {
        check_trace(game, args, trace, &prepared)?;
    }
    let by_tick: Option<BTreeMap<u64, &TraceTick>> = trace.as_ref().map(|trace| {
        trace
            .ticks
            .iter()
            .map(|entry| (entry.tick, entry))
            .collect()
    });
    let mut reference = ReferenceColumns::default();
    if let Some(trace) = &trace {
        for column in &trace.start.columns {
            reference
                .apply(column)
                .map_err(|bad| trace_invalid(args.trace.as_deref().unwrap_or(&args.file), bad.0))?;
        }
    }

    let (start_tick, end_tick) = (prepared.replay.start_tick, prepared.replay.end_tick);
    check_playable(
        &args.file,
        start_tick,
        end_tick,
        "this replay is not one a command can play to its end",
    )?;
    let mut player = Player::new(game, prepared);
    let mut checked = 0u64;
    let mut last_match: Option<u64> = None;
    // The recorded hashes are in tick order: the next one to meet.
    let mut next_recorded = 0usize;
    for tick in start_tick..end_tick {
        let report = player.step()?;
        let recorded = player
            .replay
            .tick_hashes
            .get(next_recorded)
            .filter(|&(recorded_tick, _)| recorded_tick == tick)
            .map(|(_, recorded)| recorded);
        next_recorded += usize::from(recorded.is_some());
        let sim = &player.sim;

        let (expected, tables) = match &by_tick {
            Some(by_tick) => match by_tick.get(&tick) {
                Some(entry) => {
                    // Fold in the tick's changes whether or not it matches: the
                    // next tick's reference builds on them.
                    for column in &entry.columns {
                        reference.apply(column).map_err(|bad| {
                            trace_invalid(args.trace.as_deref().unwrap_or(&args.file), bad.0)
                        })?;
                    }
                    (Some(entry.hash.clone()), Some(&entry.tables))
                }
                None => (None, None),
            },
            None => (recorded.map(hash), None),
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
        let window_start = last_match.map_or(start_tick, |tick| tick + 1);
        let table_diffs = tables.map(|reference| diff_tables(reference, sim));
        let columns = table_diffs.as_ref().map(|tables| {
            let names: Vec<String> = tables.iter().map(|table| table.table.clone()).collect();
            reference.compare(&ColumnHashes::capture(sim.world()), &names)
        });
        let level = match (&columns, &table_diffs) {
            (Some(columns), _) if columns.iter().any(|column| !column.chunks.is_empty()) => "chunk",
            (Some(columns), _) if !columns.is_empty() => "column",
            (_, Some(tables)) if !tables.is_empty() => "table",
            _ => "tick",
        };
        return Ok(BisectResult {
            diverged: true,
            tick: Some(tick),
            window_start: Some(window_start),
            exact: Some(window_start == tick),
            level: Some(level.to_owned()),
            expected_hash: Some(expected),
            actual_hash: Some(actual),
            tables: table_diffs,
            columns,
            hashes_checked: checked - 1,
            ..clean_result(game, args, compared_against(trace.is_some()), 0)
        });
    }
    Ok(clean_result(
        game,
        args,
        compared_against(trace.is_some()),
        checked,
    ))
}

/// A replay being played next to another, and what is known about whether this
/// build plays it the way it was recorded.
struct Checked<'a> {
    player: Player<'a>,
    file: String,
    /// Recorded hashes compared so far: the index of the next one.
    next_hash: usize,
    last_match: Option<u64>,
    mismatch: Option<NotReproduced>,
}

impl<'a> Checked<'a> {
    fn new(game: &'a dyn Game, prepared: Prepared, file: &Path) -> Checked<'a> {
        Checked {
            player: Player::new(game, prepared),
            file: path_text(file),
            next_hash: 0,
            last_match: None,
            mismatch: None,
        }
    }

    /// Plays the next tick and, until a first one differs, compares its hash with
    /// the one the replay recorded for it.
    fn step(&mut self) -> Result<TickReport, CliError> {
        let tick = self.player.sim.tick();
        let report = self.player.step()?;
        let replay = &self.player.replay;
        if self.mismatch.is_none()
            && let Some((recorded_tick, recorded)) = replay.tick_hashes.get(self.next_hash)
            && recorded_tick == tick
        {
            self.next_hash += 1;
            if recorded == report.hash {
                self.last_match = Some(tick);
            } else {
                self.mismatch = Some(NotReproduced {
                    recorded_hash: Some(hash(recorded)),
                    actual_hash: Some(hash(report.hash)),
                    ..self.not_reproduced(tick)
                });
            }
        }
        Ok(report)
    }

    fn not_reproduced(&self, tick: u64) -> NotReproduced {
        NotReproduced {
            file: self.file.clone(),
            tick,
            window_start: self
                .last_match
                .map_or(self.player.replay.start_tick, |tick| tick + 1),
            recorded_hash: None,
            actual_hash: None,
            error: None,
        }
    }

    /// Plays on, past where the comparison of the two replays ended, to the last
    /// recorded hash (at most [`MAX_TICKS`] from the start). A tick that cannot be
    /// played does not undo the comparison: the replay is then one this build
    /// does not reproduce.
    fn finish(mut self) -> Option<NotReproduced> {
        let replay = &self.player.replay;
        let end = replay
            .tick_hashes
            .last()
            .map_or(replay.start_tick, |(tick, _)| tick.saturating_add(1))
            .min(replay.start_tick.saturating_add(MAX_TICKS));
        while self.mismatch.is_none() && self.player.sim.tick() < end {
            let tick = self.player.sim.tick();
            if let Err(error) = self.step() {
                self.mismatch = Some(NotReproduced {
                    error: Some(error.message),
                    ..self.not_reproduced(tick)
                });
            }
        }
        self.mismatch
    }
}

/// Plays two replays side by side and compares their worlds after every tick,
/// then each one to its end against its own hashes.
fn against(
    game: &dyn Game,
    args: &BisectArgs,
    first: Prepared,
    other: &Path,
) -> Result<BisectResult, CliError> {
    let content = if args.against_content.is_empty() {
        args.content.clone()
    } else {
        ContentArgs {
            content: args.against_content.clone(),
        }
    };
    let second = prepare(game, other, &content, args.ignore_identity)?;
    if first.replay.start_tick != second.replay.start_tick {
        return Err(CliError::new(
            codes::USAGE_INVALID,
            format!(
                "the replays start at different ticks ({} and {}); they can only be played side by side from the same one",
                first.replay.start_tick, second.replay.start_tick
            ),
        ));
    }
    let start_tick = first.replay.start_tick;
    let end_tick = first.replay.end_tick.min(second.replay.end_tick);
    check_playable(
        &args.file,
        start_tick,
        end_tick,
        "the shorter of the two replays is not one a command can play to its end",
    )?;
    let mut mine = Checked::new(game, first, &args.file);
    let mut reference = Checked::new(game, second, other);

    let mut checked = 0u64;
    let mut result = None;
    for tick in start_tick..end_tick {
        let actual = mine.step()?;
        let expected = reference.step()?;
        checked += 1;
        if actual.hash == expected.hash {
            continue;
        }
        let (ours, theirs) = (&mine.player.sim, &reference.player.sim);
        let found = diff(theirs.world(), ours.world(), args.limit);
        let tables = diff_tables(&table_hashes(theirs), ours);
        let changes: Vec<ChangeOut> = found.changes.iter().map(ChangeOut::of).collect();
        let level = if found.cells().next().is_some() {
            "cell"
        } else if tables.is_empty() {
            "tick"
        } else {
            "table"
        };
        result = Some(BisectResult {
            diverged: true,
            tick: Some(tick),
            window_start: Some(tick),
            exact: Some(true),
            level: Some(level.to_owned()),
            expected_hash: Some(hash(expected.hash)),
            actual_hash: Some(hash(actual.hash)),
            tables: Some(tables),
            changes: Some(changes),
            changes_truncated: Some(found.truncated),
            hashes_checked: checked - 1,
            ..clean_result(game, args, "replay".to_owned(), 0)
        });
        break;
    }
    Ok(BisectResult {
        not_reproduced: Some(
            [mine.finish(), reference.finish()]
                .into_iter()
                .flatten()
                .collect(),
        ),
        ..result.unwrap_or_else(|| clean_result(game, args, "replay".to_owned(), checked))
    })
}
