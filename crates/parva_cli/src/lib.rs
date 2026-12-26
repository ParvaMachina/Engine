//! Command line library: `run`, `validate`, `replay`, `bisect`, `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema`, `bench`, `lab`, `mcp`, `bake-map`, `gen-map` and `save-dump` (tool crate, ADR-022).
//!
//! A game cannot be driven by a game-independent binary: games are Rust code
//! linked statically (ADR-030). So this crate is a library. A game's binary
//! embeds the commands that need the game and gives them a [`Game`]:
//!
//! ```ignore
//! fn main() -> std::process::ExitCode {
//!     parva_cli::game_main(&MyGame)
//! }
//! ```
//!
//! giving `<game> run --headless`, `validate`, `replay`, `bisect`, `inspect`,
//! `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema`, `bench`,
//! `lab`, and `mcp`, which offers them to an agent over the Model Context
//! Protocol ([`cmd::mcp`]).
//! The commands that need no game, `bake-map`, `gen-map` and `save-dump`, live
//! in the `parva` binary of this crate ([`tools_main`]).
//!
//! # For agents and scripts
//!
//! Every command takes `--format text|json` and never prompts: a command that
//! would replace a file fails unless `--force` says so, and `--dry-run` checks
//! a command without writing anything.
//!
//! - **Output:** with `--format json` exactly one JSON document goes to stdout
//!   and nothing to stderr, on success and on failure ([`output::Envelope`]).
//!   Its shape is published per command: `schema output <command>`. `mcp` is
//!   the exception: its stdout carries the protocol, and it prints an envelope
//!   only when it cannot start.
//! - **Errors:** every failure carries a code of the [`codes`] catalogue
//!   (`schema errors` prints it) and the process exits with the code's
//!   documented [exit code](exit). Exit `0` always and only means success.
//! - **Determinism:** `run` with the same game, content, scenario and seed prints
//!   the same final hash everywhere; nothing in the output depends on the clock
//!   except timings, which are in fields of their own.
//!
//! The crate root keeps to the arithmetic rules of ADR-010; nothing here is
//! simulation state.

#![deny(clippy::float_arithmetic)]

pub mod cmd;
pub mod codes;
pub mod exit;
pub mod game;
mod guard;
mod lab;
pub mod output;

pub use cmd::schema::{OutputCommand, output_schema};
pub use cmd::{run_game, run_tools};
pub use game::{BoxError, ContentLayer, DEFAULT_SCENARIO, Game, SimStart};
pub use output::{Envelope, ErrorBody, Format, Io, SCHEMA_VERSION};

use std::process::ExitCode;

/// The whole of a game binary's `main`: runs its command line on the real
/// stdout and stderr.
pub fn game_main(game: &dyn Game) -> ExitCode {
    // Not locked for the run: other threads write them too, the log of a
    // command's workers and the answers of the `mcp` server.
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    ExitCode::from(run_game(
        game,
        std::env::args_os(),
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    ))
}

/// The whole of the `parva` binary's `main`.
pub fn tools_main() -> ExitCode {
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let (mut out, mut err) = (stdout.lock(), stderr.lock());
    ExitCode::from(run_tools(
        std::env::args_os(),
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    ))
}
