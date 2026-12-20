//! The `sandbox` binary: the engine's command line (`run`, `validate`, `replay`,
//! `bisect`, `schema`, `bench`) bound to the sandbox game, and, with the `client`
//! feature, the windowed client (no arguments, `--play`, `--smoke-offscreen`,
//! `--bench`).

use std::process::ExitCode;

use sandbox::SandboxGame;

fn main() -> ExitCode {
    #[cfg(feature = "client")]
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if sandbox::client::wants_client(&args) {
            return sandbox::client::main(&args);
        }
    }
    parva_cli::game_main(&SandboxGame)
}
