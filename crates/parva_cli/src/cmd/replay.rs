//! `replay`: re-run a replay and verify every recorded hash.
//!
//! A replay holds the seed, the start (a scenario or an embedded save), every
//! command that reached a tick boundary, and the world hash after the recorded
//! ticks. Running it again on the same game and content must reproduce every
//! hash; the first one that differs is where the simulation diverged (exit 6).
//! A replay longer than `run` accepts is refused (`state.tick_out_of_range`).

use std::path::{Path, PathBuf};

use clap::Args;
use parva_save::replay::{SwapReplayError, verify_replay_with};
use parva_save::{
    Expect, Limits, Replay, ReplayError, ReplayStart, SaveError, load_save, read_replay_file,
};
use parva_sim::Sim;
use schemars::JsonSchema;
use serde::Serialize;

use super::playback::{ReplaySwaps, swap_error};
use super::run::{RowFailuresOut, render_row_failures, row_failures};
use super::state::check_playable;
use super::{
    ContentArgs, ContentInfo, GameInfo, ThreadsArgs, hash, hex32, load_content, path_text,
    save_error,
};
use crate::codes;
use crate::game::{Game, SimStart};
use crate::guard::catch_sim;
use crate::output::{CliError, Done, Render};

/// Arguments of `replay`.
#[derive(Args, Clone, Debug)]
pub struct ReplayArgs {
    /// The replay file.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// The threads of the decide systems.
    #[command(flatten)]
    pub threads: ThreadsArgs,
    /// Run even when the replay was recorded with other content or another map.
    #[arg(long)]
    pub ignore_identity: bool,
}

/// Who recorded a replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct IdentityOut {
    /// Game id.
    pub game_id: String,
    /// Game version.
    pub game_version: String,
    /// Content fingerprint (hex).
    pub content_fingerprint: String,
    /// Map fingerprint (hex).
    pub map_fingerprint: String,
}

/// Where a replay diverged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DivergenceOut {
    /// The first tick whose hash differs.
    pub tick: u64,
    /// The recorded hash.
    pub expected_hash: String,
    /// The hash of the replayed tick.
    pub actual_hash: String,
}

/// Result of `replay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReplayResult {
    /// The game.
    pub game: GameInfo,
    /// The replay file.
    pub file: String,
    /// Who recorded it.
    pub recorded_by: IdentityOut,
    /// The content the replay ran on.
    pub content: ContentInfo,
    /// The seed of the run.
    pub seed: u64,
    /// `scenario` or `save`.
    pub start: String,
    /// Whether every recorded hash and command was reproduced.
    pub verified: bool,
    /// Tick the replay starts at.
    pub start_tick: u64,
    /// Tick the replay ends at.
    pub end_tick: u64,
    /// Ticks run.
    pub ticks_run: u64,
    /// Recorded hashes compared.
    pub hashes_checked: u64,
    /// Commands replayed.
    pub commands_replayed: u64,
    /// Content swaps of the recording that were redone.
    pub content_swaps: u64,
    /// World hash at the end of the replay; absent when it diverged.
    pub final_hash: Option<String>,
    /// Where it diverged, when it did.
    pub divergence: Option<DivergenceOut>,
    /// The row systems with rows that failed while the replay was played, up
    /// to where it ended; empty when none did.
    pub row_failures: Vec<RowFailuresOut>,
}

impl Render for ReplayResult {
    fn text(&self) -> String {
        let mut text = match &self.divergence {
            Some(divergence) => format!(
                "{} diverged at tick {}: recorded {}, got {}",
                self.file, divergence.tick, divergence.expected_hash, divergence.actual_hash
            ),
            None => format!(
                "{}: {} tick(s) reproduced ({} hashes, {} commands), final hash {}",
                self.file,
                self.ticks_run,
                self.hashes_checked,
                self.commands_replayed,
                self.final_hash.as_deref().unwrap_or("-"),
            ),
        };
        render_row_failures(&self.row_failures, &mut text);
        text
    }
}

pub(crate) struct Prepared {
    pub(crate) replay: Replay,
    pub(crate) sim: Sim,
    pub(crate) content: ContentInfo,
}

impl Prepared {
    pub(crate) fn identity_out(&self) -> IdentityOut {
        identity_out(&self.replay)
    }

    pub(crate) fn start_kind(&self) -> &'static str {
        match self.replay.start {
            ReplayStart::Scenario { .. } => "scenario",
            ReplayStart::Save(_) => "save",
        }
    }
}

fn identity_out(replay: &Replay) -> IdentityOut {
    IdentityOut {
        game_id: replay.identity.game_id.clone(),
        game_version: replay.identity.game_version.clone(),
        content_fingerprint: hex32(&replay.identity.content_fingerprint),
        map_fingerprint: hex32(&replay.identity.map_fingerprint),
    }
}

/// Reads a replay, builds the content, checks who recorded it, and builds the
/// simulation at the replay's start.
pub(crate) fn prepare(
    game: &dyn Game,
    file: &Path,
    content_args: &ContentArgs,
    ignore_identity: bool,
) -> Result<Prepared, CliError> {
    let replay =
        read_replay_file(file, &Limits::default()).map_err(|error| save_error(file, error))?;
    let loaded = load_content(game, content_args)?;

    let mismatch = |what: &str, recorded: String, running: String| {
        CliError::new(
            codes::IDENTITY_MISMATCH,
            format!(
                "{}: recorded with {what} {recorded}, running {running}; pass --ignore-identity to run anyway",
                file.display()
            ),
        )
    };
    if replay.identity.game_id != game.id() {
        return Err(CliError::new(
            codes::IDENTITY_MISMATCH,
            format!(
                "{}: recorded by game `{}`, this is `{}`",
                file.display(),
                replay.identity.game_id,
                game.id()
            ),
        ));
    }
    if !ignore_identity {
        let content = *loaded.db.fingerprint().as_bytes();
        if replay.identity.content_fingerprint != content {
            return Err(mismatch(
                "content",
                hex32(&replay.identity.content_fingerprint),
                hex32(&content),
            ));
        }
        let map = game.map_fingerprint();
        if replay.identity.map_fingerprint != map {
            return Err(mismatch(
                "map",
                hex32(&replay.identity.map_fingerprint),
                hex32(&map),
            ));
        }
    }

    let setup_error = |error: &dyn std::fmt::Display| {
        CliError::new(
            codes::GAME_SETUP,
            format!("building the simulation: {error}"),
        )
    };
    let sim = match &replay.start {
        ReplayStart::Scenario { id } => game
            .build_sim(&loaded.db, replay.seed, SimStart::New { scenario: id })
            .map_err(|error| setup_error(&error))?,
        ReplayStart::Save(bytes) => {
            let registry = game.content_registry(&loaded.db).map_err(|error| {
                CliError::new(codes::GAME_SETUP, format!("save registry: {error}"))
            })?;
            // The same expectation `run --from-save` had: the recorded run may
            // have resumed a save of other content by its ids.
            let expect = Expect {
                content_fingerprint: (!ignore_identity)
                    .then(|| *loaded.db.fingerprint().as_bytes()),
                ..Expect::default()
            };
            let save = load_save(bytes.clone(), &registry, &expect, &Limits::default()).map_err(
                |error| {
                    let code = match error {
                        SaveError::MissingContentId { .. } => codes::SAVE_MISSING_CONTENT,
                        SaveError::UnmappableCommand { .. } => codes::SAVE_UNMAPPABLE_COMMAND,
                        _ => codes::SAVE_INVALID,
                    };
                    CliError::new(
                        code,
                        format!("{}: the embedded save: {error}", file.display()),
                    )
                },
            )?;
            let mut sim = game
                .build_sim(
                    &loaded.db,
                    save.resume.seed,
                    SimStart::Loaded { world: save.world },
                )
                // A game refuses the size of a table as the loader does: the
                // file is at fault, not the game.
                .map_err(|error| match error.downcast_ref::<SaveError>() {
                    Some(error @ SaveError::RowCount { .. }) => CliError::new(
                        codes::SAVE_INVALID,
                        format!("{}: the embedded save: {error}", file.display()),
                    ),
                    _ => setup_error(&error),
                })?;
            save.resume.apply_to(&mut sim);
            sim
        }
    };
    Ok(Prepared {
        replay,
        sim,
        content: ContentInfo::of(&loaded.db),
    })
}

/// Maps a replay error to a command error.
pub(crate) fn replay_error(file: &Path, error: &ReplayError) -> CliError {
    let code = match error {
        ReplayError::Diverged { .. } => codes::REPLAY_DIVERGED,
        ReplayError::CommandMismatch { .. } => codes::REPLAY_COMMANDS,
        ReplayError::Tick(_) => codes::SIM_FAILED,
        ReplayError::Incomplete { .. } => codes::REPLAY_INCOMPLETE_LOG,
        ReplayError::StartMismatch { .. }
        | ReplayError::SeedMismatch { .. }
        | ReplayError::Submit { .. } => codes::REPLAY_START,
    };
    CliError::new(code, format!("{}: {error}", file.display()))
}

/// Runs `replay`.
pub fn run(game: &dyn Game, args: &ReplayArgs) -> Done<ReplayResult> {
    let mut prepared = match prepare(game, &args.file, &args.content, args.ignore_identity) {
        Ok(prepared) => prepared,
        Err(error) => return Done::failed(error),
    };
    if let Err(error) = check_playable(
        &args.file,
        prepared.replay.start_tick,
        prepared.replay.end_tick,
        "there is no way to verify a replay that long",
    ) {
        return Done::failed(error);
    }
    if let Err(error) = args.threads.apply_to(&mut prepared.sim) {
        return Done::failed(error);
    }
    let base = ReplayResult {
        game: GameInfo::of(game),
        file: path_text(&args.file),
        recorded_by: prepared.identity_out(),
        content: prepared.content.clone(),
        seed: prepared.replay.seed,
        start: prepared.start_kind().to_owned(),
        verified: false,
        start_tick: prepared.replay.start_tick,
        end_tick: prepared.replay.end_tick,
        ticks_run: 0,
        hashes_checked: 0,
        commands_replayed: 0,
        content_swaps: 0,
        final_hash: None,
        divergence: None,
        row_failures: Vec::new(),
    };
    let replay = &prepared.replay;
    let mut swaps = ReplaySwaps::new(game);
    let verified = catch_sim(&mut prepared.sim, |sim| {
        verify_replay_with(sim, replay, &mut swaps)
    });
    // However the replay ended, these are the rows that failed until then.
    let base = ReplayResult {
        row_failures: row_failures(&prepared.sim),
        ..base
    };
    let verified = match verified {
        Ok(verified) => verified,
        Err(panic) => return Done::failed_with(base, panic),
    };
    match verified {
        Ok(report) => Done::ok(ReplayResult {
            verified: true,
            ticks_run: report.ticks_run,
            hashes_checked: report.hashes_checked,
            commands_replayed: report.commands_replayed,
            content_swaps: prepared.replay.swaps.len() as u64,
            final_hash: Some(hash(prepared.sim.world().hash())),
            ..base
        }),
        Err(swap @ SwapReplayError::Swap { .. }) => {
            let failure = swaps
                .panic_error()
                .unwrap_or_else(|| swap_error(&args.file, &swap));
            Done::failed_with(base, failure)
        }
        Err(SwapReplayError::Replay(error)) => {
            let divergence = match &error {
                ReplayError::Diverged {
                    tick,
                    expected,
                    actual,
                } => Some(DivergenceOut {
                    tick: *tick,
                    expected_hash: hash(*expected),
                    actual_hash: hash(*actual),
                }),
                _ => None,
            };
            let failure = replay_error(&args.file, &error);
            Done::failed_with(ReplayResult { divergence, ..base }, failure)
        }
    }
}
