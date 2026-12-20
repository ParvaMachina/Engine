//! The error code catalogue.
//!
//! Every error a command reports carries one of these codes. Codes are stable:
//! a code is never reused for another meaning, and a removed code stays
//! retired. The code says *what kind* of thing went wrong; the message says
//! what exactly. Each code maps to a documented [exit code](crate::exit).
//!
//! Content problems keep their own catalogue (`content.*` and rule-language
//! codes of `parva_content`); they appear as diagnostics inside an error's
//! details, and `schema errors` lists both catalogues. `validate` adds two
//! diagnostics of its own on top of the content ones ([`DIAGNOSTICS`]).

use crate::exit;

/// One catalogue entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorCode {
    /// The stable code, `area.problem`.
    pub code: &'static str,
    /// The exit code the process ends with.
    pub exit: u8,
    /// What the code means.
    pub summary: &'static str,
}

const fn entry(code: &'static str, exit: u8, summary: &'static str) -> ErrorCode {
    ErrorCode {
        code,
        exit,
        summary,
    }
}

/// The command line is wrong (unknown flag, missing value, bad value).
pub const USAGE_INVALID: ErrorCode = entry(
    "usage.invalid_arguments",
    exit::USAGE,
    "the command line is not valid",
);
/// A command needs the game, and this binary has none.
pub const USAGE_REQUIRES_GAME: ErrorCode = entry(
    "usage.requires_game",
    exit::USAGE,
    "the command needs a game; run it through the game's binary",
);
/// A file could not be read.
pub const IO_READ: ErrorCode = entry("io.read_failed", exit::INPUT, "a file could not be read");
/// A file could not be written.
pub const IO_WRITE: ErrorCode = entry(
    "io.write_failed",
    exit::INPUT,
    "a file could not be written",
);
/// A content layer directory could not be opened.
pub const CONTENT_LAYER: ErrorCode = entry(
    "content.layer_unreadable",
    exit::INPUT,
    "a content layer directory could not be opened",
);
/// The content has errors.
pub const CONTENT_INVALID: ErrorCode = entry(
    "content.invalid",
    exit::CONTENT,
    "the content has errors; the diagnostics say where",
);
/// The game's own code panicked while setting up.
pub const GAME_PANICKED: ErrorCode = entry(
    "game.panicked",
    exit::FAILURE,
    "code the game provides (its simulation builder, content compiler, save registry) panicked; this is a bug in the game, not in the tool",
);
/// The game could not set itself up.
pub const GAME_SETUP: ErrorCode = entry(
    "game.setup_failed",
    exit::FAILURE,
    "the game could not build its simulation, content compiler or save registry",
);
/// A tick failed.
pub const SIM_FAILED: ErrorCode = entry(
    "sim.failed",
    exit::FAILURE,
    "a tick returned an error or panicked; the simulation halted",
);
/// A save or replay is not valid.
pub const SAVE_INVALID: ErrorCode = entry(
    "save.invalid",
    exit::CONTAINER,
    "a save or replay file is corrupt, truncated, above a limit or of an unsupported version",
);
/// A replay or save belongs to another game or other content.
pub const IDENTITY_MISMATCH: ErrorCode = entry(
    "save.identity_mismatch",
    exit::CONTAINER,
    "the replay or save was made by another game, content or map than the one running",
);
/// A trace file is not valid.
pub const TRACE_INVALID: ErrorCode = entry(
    "trace.invalid",
    exit::CONTAINER,
    "a trace file is malformed or from another run",
);
/// A replay could not be started or fed to the simulation.
pub const REPLAY_START: ErrorCode = entry(
    "replay.start_failed",
    exit::CONTAINER,
    "the replay could not be started from its recorded start state",
);
/// A replay diverged.
pub const REPLAY_DIVERGED: ErrorCode = entry(
    "replay.diverged",
    exit::DIVERGED,
    "a tick hash differs from the recording",
);
/// A replay ran commands differently than recorded.
pub const REPLAY_COMMANDS: ErrorCode = entry(
    "replay.commands_differ",
    exit::DIVERGED,
    "the commands that ran differ from the recorded log",
);
/// The map source is invalid.
pub const BAKE_REJECTED: ErrorCode = entry(
    "bake.rejected",
    exit::MAP,
    "the map source violates the source contract; no artifact was produced",
);
/// The map source could not be read.
pub const BAKE_SOURCE: ErrorCode = entry(
    "bake.source_unreadable",
    exit::INPUT,
    "the map source files could not be read",
);
/// A benchmark exceeded its budget.
pub const BENCH_BUDGET: ErrorCode = entry(
    "bench.budget_exceeded",
    exit::BUDGET,
    "the 99th percentile tick time is above the budget",
);
/// A bug in the tool.
pub const INTERNAL: ErrorCode = entry(
    "internal.error",
    exit::FAILURE,
    "an internal error; this is a bug in the tool itself (a panic in game code is `game.panicked`)",
);

/// Every code, sorted by name.
pub const CATALOGUE: &[ErrorCode] = &[
    BAKE_REJECTED,
    BAKE_SOURCE,
    BENCH_BUDGET,
    CONTENT_INVALID,
    CONTENT_LAYER,
    GAME_PANICKED,
    GAME_SETUP,
    INTERNAL,
    IO_READ,
    IO_WRITE,
    REPLAY_COMMANDS,
    REPLAY_DIVERGED,
    REPLAY_START,
    IDENTITY_MISMATCH,
    SAVE_INVALID,
    SIM_FAILED,
    TRACE_INVALID,
    USAGE_INVALID,
    USAGE_REQUIRES_GAME,
];

/// The catalogue entry called `code`.
pub fn find(code: &str) -> Option<&'static ErrorCode> {
    CATALOGUE.iter().find(|entry| entry.code == code)
}

/// A diagnostic `validate` reports besides the content compiler's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticCode {
    /// The stable code, `area.problem`.
    pub code: &'static str,
    /// `error` or `warning`.
    pub severity: &'static str,
    /// What the code means.
    pub summary: &'static str,
}

/// Content compiled, but the game cannot start a game from it
/// ([`Game::check_setup`](crate::Game::check_setup)).
pub const SETUP_INVALID: DiagnosticCode = DiagnosticCode {
    code: "setup.invalid",
    severity: "error",
    summary: "the content compiled but the game cannot start from it (a name the game's own data lacks, a value the simulation refuses)",
};
/// A content layer holds no content file.
pub const LAYER_EMPTY: DiagnosticCode = DiagnosticCode {
    code: "layer.empty",
    severity: "warning",
    summary: "a content layer holds no `.json` or `.jsonc` file, so it changes nothing",
};

/// The diagnostics `validate` adds to the content compiler's, sorted by code.
pub const DIAGNOSTICS: &[DiagnosticCode] = &[LAYER_EMPTY, SETUP_INVALID];
