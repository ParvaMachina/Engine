//! The `sandbox` binary: the engine's command line (`run`, `validate`, `replay`,
//! `bisect`, `schema`, `bench`) bound to the sandbox game.

use std::process::ExitCode;

use sandbox::SandboxGame;

fn main() -> ExitCode {
    parva_cli::game_main(&SandboxGame)
}
