//! Playing a replay one tick at a time.
//!
//! `replay` verifies a whole recording at once ([`verify_replay_with`]); the
//! commands that look into a run (`bisect`, `inspect`, `query`, `diff`,
//! `explain`) need to stop at a tick, or compare two runs tick by tick. A
//! [`Player`] does what `verify_replay_with` does at each boundary, in the same
//! order, so a run it plays is the run the replay recorded: the content swaps
//! of the boundary first, then the recorded commands, then the tick.
//!
//! The content of a swap comes out of the replay: [`ReplaySwaps`] hands it to
//! the host's [`ReplaySwapSource`], which decodes the bundle the replay embeds,
//! compiles it with the game's compiler and asks the game to bind it
//! ([`Game::bind_content`]). A replay recorded with `--replay-content
//! fingerprint` has no bundle, and this tool has no cache to find the content
//! in, so it is refused with `replay.swap_failed`.

use parva_content::{ContentCompiler, Limits as ContentLimits};
use parva_host::ReplaySwapSource;
use parva_save::replay::{SwapReplayError, SwapSource};
use parva_save::{Replay, ReplayError};
use parva_sim::{CommandOutcome, CommandRecord, ContentSwap, Issuer, Sim, TickReport};

use super::replay::{Prepared, replay_error};
use crate::codes;
use crate::game::Game;
use crate::guard::{Binder, catch_sim};
use crate::output::CliError;

/// The swap source of a replay played by this tool.
pub(crate) struct ReplaySwaps<'a> {
    game: &'a dyn Game,
    compiler: Option<ContentCompiler>,
    binder: Binder<'a>,
}

impl<'a> ReplaySwaps<'a> {
    pub(crate) fn new(game: &'a dyn Game) -> ReplaySwaps<'a> {
        ReplaySwaps {
            game,
            compiler: None,
            binder: Binder::new(game),
        }
    }

    /// `game.panicked`, when the game's `bind_content` panicked while a swap was
    /// being redone: that, and not the swap error, is what to report.
    pub(crate) fn panic_error(&self) -> Option<CliError> {
        self.binder.panic_error()
    }
}

impl SwapSource for ReplaySwaps<'_> {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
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
        // the content crate's ceilings. There is no local content cache.
        ReplaySwapSource::new(compiler, &self.binder, ContentLimits::default(), |_| None)
            .swap(fingerprint, bundle)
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
    swaps: ReplaySwaps<'a>,
    next_command: usize,
    next_swap: usize,
}

impl<'a> Player<'a> {
    /// A player for `prepared`, at the replay's start.
    pub(crate) fn new(game: &'a dyn Game, prepared: Prepared) -> Player<'a> {
        Player {
            replay: prepared.replay,
            sim: prepared.sim,
            swaps: ReplaySwaps::new(game),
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
