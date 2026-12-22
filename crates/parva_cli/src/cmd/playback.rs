//! Playing a replay one tick at a time.
//!
//! `replay` verifies a whole recording at once ([`verify_replay_with`]); the
//! commands that look into a run (`bisect`, `inspect`, `query`, `diff`,
//! `explain`) need to stop at a tick, or compare two runs tick by tick. A
//! [`Player`] does what `verify_replay_with` does at each boundary, in the same
//! order, so a run it plays is the run the replay recorded: the content swaps
//! of the boundary first, then the recorded commands, then the tick.
//!
//! The content of a swap comes out of the replay: [`GameSwaps`] decodes the
//! bundle the replay embeds, compiles it with the game's compiler and asks the
//! game to bind it ([`Game::bind_content`]). A replay recorded with
//! `--replay-content fingerprint` has no bundle, and this tool has no cache to
//! find the content in, so it is refused with `replay.swap_failed`.

use parva_content::{ContentBundle, ContentCompiler, Limits as ContentLimits};
use parva_save::replay::{SwapReplayError, SwapSource};
use parva_save::{Replay, ReplayError};
use parva_sim::{CommandOutcome, CommandRecord, ContentSwap, Issuer, Sim, TickReport};

use super::replay::{Prepared, replay_error};
use crate::codes;
use crate::game::Game;
use crate::guard::catch_sim;
use crate::output::CliError;

/// Rebuilds the content of a recorded swap from the replay's embedded bundle.
pub(crate) struct GameSwaps<'a> {
    game: &'a dyn Game,
    compiler: Option<ContentCompiler>,
    /// The text of a panic in the game's `bind_content`, which the swap error
    /// that came of it cannot carry: a panic is the game's bug, not the replay's.
    panicked: Option<String>,
}

impl<'a> GameSwaps<'a> {
    pub(crate) fn new(game: &'a dyn Game) -> GameSwaps<'a> {
        GameSwaps {
            game,
            compiler: None,
            panicked: None,
        }
    }

    /// `game.panicked`, when the game's `bind_content` panicked while a swap was
    /// being redone: that, and not the swap error, is what to report.
    pub(crate) fn panic_error(&self) -> Option<CliError> {
        self.panicked.as_ref().map(|message| {
            CliError::new(
                codes::GAME_PANICKED,
                format!("the game panicked in `bind_content`: {message}"),
            )
            .with_details(serde_json::json!({ "callback": "bind_content" }))
        })
    }
}

impl SwapSource for GameSwaps<'_> {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
        let wanted = parva_content::Fingerprint::from_bytes(*fingerprint);
        let Some(bytes) = bundle else {
            return Err(format!(
                "content {} is not embedded in the replay (it was recorded without its bundle)",
                wanted.to_hex()
            ));
        };
        if self.compiler.is_none() {
            self.compiler = Some(
                self.game
                    .content_compiler()
                    .map_err(|error| format!("content compiler: {error}"))?,
            );
        }
        let Some(compiler) = &self.compiler else {
            return Err("no content compiler".to_owned());
        };
        // The bundle is input from the replay file: decoded and compiled under
        // the content crate's ceilings.
        let limits = ContentLimits::default();
        let bundle = ContentBundle::decode(bytes, &limits)
            .map_err(|error| format!("the embedded content is not a bundle: {error}"))?;
        let build = compiler
            .build_bundle(&bundle, &limits)
            .map_err(|error| format!("the embedded content does not build: {error}"))?;
        if build.db.fingerprint() != wanted {
            return Err(format!(
                "the embedded content builds to {}, not to the recorded {}",
                build.db.fingerprint().to_hex(),
                wanted.to_hex()
            ));
        }
        // The command's panic guard is on (`contain`), so nothing is printed.
        let bound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.game.bind_content(&build.db)
        }));
        let swap = match bound {
            Ok(bound) => bound.map_err(|error| error.to_string())?,
            Err(payload) => {
                let message = crate::guard::panic_text(payload.as_ref());
                self.panicked = Some(message.clone());
                return Err(format!("the game panicked in `bind_content`: {message}"));
            }
        };
        if swap.fingerprint() != *fingerprint {
            return Err("the game bound the content to another fingerprint".to_owned());
        }
        Ok(swap)
    }
}

/// The error for swap number `index`, at the boundary of `tick`, that could not be redone.
fn swap_failed(index: usize, tick: u64, reason: &str) -> CliError {
    CliError::new(
        codes::REPLAY_SWAP,
        format!("content swap {index} (tick {tick}) could not be redone: {reason}"),
    )
    .with_details(serde_json::json!({ "swap": index, "tick": tick }))
}

/// The error of a replay verified with content swaps.
pub(crate) fn swap_error(file: &std::path::Path, error: &SwapReplayError) -> CliError {
    match error {
        SwapReplayError::Replay(error) => replay_error(file, error),
        SwapReplayError::Swap {
            index,
            tick,
            reason,
        } => {
            let mut failure = swap_failed(*index, *tick, reason);
            failure.message = format!("{}: {}", file.display(), failure.message);
            failure
        }
    }
}

/// A replay being played: the simulation at its start, and where in the log
/// the next boundary is.
pub(crate) struct Player<'a> {
    pub(crate) replay: Replay,
    pub(crate) sim: Sim,
    swaps: GameSwaps<'a>,
    next_command: usize,
    next_swap: usize,
}

impl<'a> Player<'a> {
    /// A player for `prepared`, at the replay's start.
    pub(crate) fn new(game: &'a dyn Game, prepared: Prepared) -> Player<'a> {
        Player {
            replay: prepared.replay,
            sim: prepared.sim,
            swaps: GameSwaps::new(game),
            next_command: 0,
            next_swap: 0,
        }
    }

    /// Applies the content swaps recorded for the boundary at `tick`.
    fn apply_swaps(&mut self, tick: u64) -> Result<(), CliError> {
        while let Some(recorded) = self.replay.swaps.get(self.next_swap) {
            if recorded.tick != tick {
                break;
            }
            let index = self.next_swap;
            let fail = |reason: String| swap_failed(index, tick, &reason);
            let bundle = self
                .replay
                .contents
                .iter()
                .find(|content| content.fingerprint == recorded.fingerprint)
                .map(|content| content.bundle.as_slice());
            let swap = self
                .swaps
                .swap(&recorded.fingerprint, bundle)
                .map_err(|reason| self.swaps.panic_error().unwrap_or_else(|| fail(reason)))?;
            self.sim
                .apply_content_swap(swap)
                .map_err(|error| fail(error.to_string()))?;
            self.next_swap += 1;
        }
        Ok(())
    }

    /// Plays the next tick: the swaps of its boundary, its recorded commands,
    /// the tick. Returns the tick's report.
    ///
    /// # Errors
    ///
    /// `replay.swap_failed` for a swap that cannot be redone, `replay.start_failed`
    /// for a command that cannot be queued, `sim.failed` for a tick that fails
    /// or panics.
    pub(crate) fn step(&mut self) -> Result<TickReport, CliError> {
        let tick = self.sim.tick();
        self.apply_swaps(tick)?;
        while let Some(command) = self.replay.commands.get(self.next_command) {
            if command.tick != tick {
                break;
            }
            let record = CommandRecord {
                tick: command.tick,
                issuer: Issuer(command.issuer),
                seq: command.seq,
                kind: command.kind.clone(),
                payload: command.payload.clone(),
                outcome: CommandOutcome::Applied,
            };
            self.sim.submit_record(&record).map_err(|error| {
                let failure = ReplayError::Submit {
                    index: self.next_command,
                    source: error,
                };
                CliError::new(codes::REPLAY_START, failure.to_string())
            })?;
            self.next_command += 1;
        }
        catch_sim(&mut self.sim, |sim| sim.step())?.map_err(|error| {
            CliError::new(codes::SIM_FAILED, format!("tick {tick} failed: {error}"))
                .with_details(serde_json::json!({ "tick": tick, "kind": "tick_error" }))
        })
    }

    /// Plays until the simulation is at `tick`, and applies the swaps recorded
    /// for the boundary there when it is the end of the replay (as
    /// [`verify_replay_with`](parva_save::replay::verify_replay_with) does).
    pub(crate) fn play_to(&mut self, tick: u64) -> Result<(), CliError> {
        while self.sim.tick() < tick {
            self.step()?;
        }
        if self.sim.tick() == self.replay.end_tick {
            let end = self.replay.end_tick;
            self.apply_swaps(end)?;
        }
        Ok(())
    }
}
