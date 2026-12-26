//! The `parva` binary: the commands that need no game (`bake-map`, `gen-map`, `save-dump`, `schema`).
//!
//! Commands that run a game (`run`, `validate`, `replay`, `bisect`, `bench`) are
//! in the game's own binary, which embeds `parva_cli` (ADR-022).

fn main() -> std::process::ExitCode {
    parva_cli::tools_main()
}
