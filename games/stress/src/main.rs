//! The `stress` binary: the engine's command line bound to the stress world, after the
//! options that choose the world (`--map`, `--profile`, ...).

use std::process::ExitCode;

use parva_cli::Io;

fn main() -> ExitCode {
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let (mut out, mut err) = (stdout.lock(), stderr.lock());
    ExitCode::from(stress::run(
        std::env::args_os(),
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    ))
}
