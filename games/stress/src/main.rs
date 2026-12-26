//! The `stress` binary: the engine's command line bound to the stress world, after the
//! options that choose the world (`--map`, `--profile`, ...).

use std::process::ExitCode;

use parva_cli::Io;

fn main() -> ExitCode {
    // Not locked for the run, as in `parva_cli::game_main`: a worker thread that
    // writes to a stream the caller holds would wait for it, and the caller waits
    // for the worker.
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    ExitCode::from(stress::run(
        std::env::args_os(),
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    ))
}
