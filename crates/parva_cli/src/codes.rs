//! The error code catalogue.
//!
//! Every error a command reports carries one of these codes. Codes are stable:
//! a code is never reused for another meaning, and a removed code stays
//! retired. The code says *what kind* of thing went wrong; the message says
//! what exactly. Each code maps to a documented [exit code](crate::exit).
//!
//! Content problems keep their own catalogue (`content.*` and rule-language
//! codes of `parva_content`); they appear as diagnostics inside an error's
//! details, and `schema errors` lists both catalogues. `validate` adds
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
/// A command would replace a file and was not told it may.
pub const IO_OVERWRITE: ErrorCode = entry(
    "io.would_overwrite",
    exit::USAGE,
    "an output file exists already and is not replaced unasked; `details.hint` says how to go on",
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
/// A system used the event queue without declaring it, under order shuffling.
pub const SIM_UNDECLARED_EVENT_ACCESS: ErrorCode = entry(
    "sim.undeclared_event_access",
    exit::FAILURE,
    "with `--shuffle-order`, a system schedules, publishes or cancels events without declaring it, so its order cannot be shuffled safely",
);
/// A derived cache disagrees with its recomputation.
pub const SIM_CACHE_MISMATCH: ErrorCode = entry(
    "sim.cache_mismatch",
    exit::FAILURE,
    "with `--verify-caches`, a cache disagrees with its recomputation; the simulation halted",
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
    "the replay or save was made by another game or map than the one running, or with other content it cannot be read with",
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
/// A replay cannot be written: the command log it would be made from is not whole.
pub const REPLAY_INCOMPLETE_LOG: ErrorCode = entry(
    "replay.log_incomplete",
    exit::FAILURE,
    "the command log is bounded and had dropped records, so no replay of the run can be written",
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
/// A rule unit test did not hold.
pub const RULES_TEST_FAILED: ErrorCode = entry(
    "rules.test_failed",
    exit::FAILURE,
    "one or more rule tests did not hold; the result says which and why",
);
/// A rule test file cannot be used.
pub const RULES_TEST_INVALID: ErrorCode = entry(
    "rules.test_invalid",
    exit::INPUT,
    "a rule test file is not valid, too large, or no rule test was found",
);
/// A content swap whose content does not build.
pub const SWAP_BUILD_FAILED: ErrorCode = entry(
    "swap.build_failed",
    exit::CONTENT,
    "changed content did not build, so the run kept the old content",
);
/// A content swap that changes which rows exist.
pub const SWAP_NEEDS_RESTART: ErrorCode = entry(
    "swap.needs_restart",
    exit::CONTENT,
    "changed content adds, removes or reorders rows, which a running simulation cannot take; restart to use it",
);
/// A content swap whose content could not be bound or bundled.
pub const SWAP_BIND_FAILED: ErrorCode = entry(
    "swap.bind_failed",
    exit::CONTENT,
    "the game could not make resources of the changed content",
);
/// A content swap prepared against content that is not current any more.
pub const SWAP_STALE: ErrorCode = entry(
    "swap.stale",
    exit::CONTENT,
    "the content changed again while a swap was being prepared",
);
/// A content swap the simulation refused.
pub const SWAP_REJECTED: ErrorCode = entry(
    "swap.rejected",
    exit::FAILURE,
    "the simulation refused the content swap",
);
/// A configuration key that does not exist.
pub const CONFIG_UNKNOWN_KEY: ErrorCode = entry(
    "config.unknown_key",
    exit::INPUT,
    "a configuration key the engine does not have; the message names the nearest known key",
);
/// A configuration value that is wrong.
pub const CONFIG_INVALID_VALUE: ErrorCode = entry(
    "config.invalid_value",
    exit::INPUT,
    "a configuration value is of the wrong type or outside its range, or the file is not valid or too large",
);
/// A configuration file or directory that cannot be read or made.
pub const CONFIG_IO: ErrorCode = entry(
    "config.io_failed",
    exit::INPUT,
    "a configuration file or directory could not be read or made",
);
/// A development tool in release mode.
pub const MODE_DEV_ONLY: ErrorCode = entry(
    "mode.dev_only",
    exit::USAGE,
    "a development tool was asked for in release mode; pass `--mode dev` or set `mode` to `dev`",
);
/// An expression the rule language refuses.
pub const QUERY_EXPRESSION: ErrorCode = entry(
    "query.invalid_expression",
    exit::USAGE,
    "a `--where`, `--expr` or `--scope` expression does not compile or cannot be evaluated; the details say where",
);
/// A cell the game gives no derivation of.
pub const QUERY_NO_DERIVATION: ErrorCode = entry(
    "query.no_derivation",
    exit::USAGE,
    "the game explains no derivation of the cell `explain --why` names; `explain --cell` says what wrote it",
);
/// A question the world refuses.
pub const QUERY_REJECTED: ErrorCode = entry(
    "query.rejected",
    exit::USAGE,
    "the world refused the question: an unknown table, column or row, a value of the wrong kind, or a limit out of range",
);
/// A content swap of a replay could not be redone.
pub const REPLAY_SWAP: ErrorCode = entry(
    "replay.swap_failed",
    exit::CONTAINER,
    "a content swap of the replay could not be redone: its content is not embedded or does not build, or the game cannot bind it",
);
/// A save of an older schema with no way to the current one.
pub const SAVE_NO_MIGRATION: ErrorCode = entry(
    "save.no_migration_path",
    exit::CONTAINER,
    "the save is older than this build's save schema and no chain of migration steps leads to it",
);
/// A migration step or the content id remapping failed.
pub const SAVE_MIGRATION_FAILED: ErrorCode = entry(
    "save.migration_failed",
    exit::CONTAINER,
    "a migration step or the remapping of content ids failed, or a content item moved to another table",
);
/// A save refers to content that is gone.
pub const SAVE_MISSING_CONTENT: ErrorCode = entry(
    "save.missing_content_id",
    exit::CONTAINER,
    "the save refers to a content id the current content no longer has",
);
/// A queued command a load cannot carry over.
pub const SAVE_UNMAPPABLE_COMMAND: ErrorCode = entry(
    "save.unmappable_command",
    exit::CONTAINER,
    "a command waiting in the save's queue cannot be carried over to the changed content or rows",
);
/// An option that needs a replay was given a save.
pub const STATE_NEEDS_REPLAY: ErrorCode = entry(
    "state.needs_replay",
    exit::USAGE,
    "the option needs a replay to play (a save holds one state and no history)",
);
/// An actor that made no decision at the tick asked about.
pub const STATE_NO_DECISION: ErrorCode = entry(
    "state.no_decision",
    exit::USAGE,
    "the actor made no decision at the tick asked for; `details.decided_ticks` lists the latest ticks before it in which it did",
);
/// A tick the file does not span.
pub const STATE_TICK_RANGE: ErrorCode = entry(
    "state.tick_out_of_range",
    exit::USAGE,
    "the requested tick is outside the range the file spans, or too many ticks away for a command to play",
);
/// A report whose distributions are outside what the experiment expects.
pub const LAB_EXPECTATION_FAILED: ErrorCode = entry(
    "lab.expectation_failed",
    exit::FAILURE,
    "one or more expectations of the experiment do not hold; the result and the details say which",
);
/// An experiment file of the laboratory that cannot be used.
pub const LAB_INVALID_EXPERIMENT: ErrorCode = entry(
    "lab.invalid_experiment",
    exit::INPUT,
    "an experiment file is not valid; the message and the details say where",
);
/// A soak whose memory grows faster than the experiment allows.
pub const LAB_MEMORY_GATE_FAILED: ErrorCode = entry(
    "lab.memory_gate_failed",
    exit::BUDGET,
    "the memory gate of the experiment does not hold: the resident set grows faster than allowed, or the runs have no samples to judge; `result.memory` says which",
);
/// A laboratory's directory that cannot be used: other runs, or none.
pub const LAB_OUTPUT_MISMATCH: ErrorCode = entry(
    "lab.output_mismatch",
    exit::INPUT,
    "a laboratory directory cannot be used: it holds runs of another experiment, build or content, files that are no runs, or nothing to report or compare; only a laboratory's own directory can be started over, and `details.hint` says how to go on where it can",
);
/// A seed of a lab run that did not reach the end.
pub const LAB_SEED_FAILED: ErrorCode = entry(
    "lab.seed_failed",
    exit::FAILURE,
    "one or more seeds of a lab run failed; the result says which, at what tick and how to reproduce it",
);
/// `mcp` cannot serve the directories it was given.
pub const MCP_DIRECTORY: ErrorCode = entry(
    "mcp.directory_invalid",
    exit::INPUT,
    "a read root or the work directory of `mcp` cannot be used: it is not a directory, or the work directory is or holds a read root",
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
    CONFIG_INVALID_VALUE,
    CONFIG_IO,
    CONFIG_UNKNOWN_KEY,
    CONTENT_INVALID,
    CONTENT_LAYER,
    GAME_PANICKED,
    GAME_SETUP,
    INTERNAL,
    IO_READ,
    IO_OVERWRITE,
    IO_WRITE,
    LAB_EXPECTATION_FAILED,
    LAB_INVALID_EXPERIMENT,
    LAB_MEMORY_GATE_FAILED,
    LAB_OUTPUT_MISMATCH,
    LAB_SEED_FAILED,
    MCP_DIRECTORY,
    MODE_DEV_ONLY,
    QUERY_EXPRESSION,
    QUERY_NO_DERIVATION,
    QUERY_REJECTED,
    REPLAY_COMMANDS,
    REPLAY_DIVERGED,
    REPLAY_INCOMPLETE_LOG,
    REPLAY_START,
    REPLAY_SWAP,
    RULES_TEST_FAILED,
    RULES_TEST_INVALID,
    IDENTITY_MISMATCH,
    SAVE_INVALID,
    SAVE_MIGRATION_FAILED,
    SAVE_MISSING_CONTENT,
    SAVE_NO_MIGRATION,
    SAVE_UNMAPPABLE_COMMAND,
    SIM_CACHE_MISMATCH,
    SIM_FAILED,
    SIM_UNDECLARED_EVENT_ACCESS,
    STATE_NEEDS_REPLAY,
    STATE_NO_DECISION,
    STATE_TICK_RANGE,
    SWAP_BIND_FAILED,
    SWAP_BUILD_FAILED,
    SWAP_NEEDS_RESTART,
    SWAP_REJECTED,
    SWAP_STALE,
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
    summary: "a content layer holds no content file (`.json` or `.jsonc` besides its `layer.jsonc` manifest, or `.ftl` translations), so it changes nothing",
};
/// A translation file cannot be read.
pub const L10N_UNREADABLE: DiagnosticCode = DiagnosticCode {
    code: "l10n.unreadable",
    severity: "error",
    summary: "a translation file or directory cannot be read: a link, a name that is no locale, text that is not UTF-8, or a size or count above the limits",
};
/// A translation file does not parse.
pub const L10N_SYNTAX: DiagnosticCode = DiagnosticCode {
    code: "l10n.syntax",
    severity: "error",
    summary: "a Fluent file has a syntax error; the broken entry is skipped",
};
/// A message uses the rich-text tags wrongly.
pub const L10N_MARKUP: DiagnosticCode = DiagnosticCode {
    code: "l10n.markup",
    severity: "error",
    summary: "a message uses the rich-text tags wrongly (unknown, unbalanced or malformed)",
};
/// A translation lacks messages of the base locale.
pub const L10N_UNTRANSLATED: DiagnosticCode = DiagnosticCode {
    code: "l10n.untranslated",
    severity: "warning",
    summary: "a locale lacks messages the base locale has; the base text shows",
};
/// A translation has messages the base locale lacks.
pub const L10N_UNKNOWN_MESSAGE: DiagnosticCode = DiagnosticCode {
    code: "l10n.unknown_message",
    severity: "warning",
    summary: "a locale has messages the base locale lacks; nothing asks for them",
};

/// The diagnostics `validate` adds to the content compiler's, sorted by code.
pub const DIAGNOSTICS: &[DiagnosticCode] = &[
    L10N_MARKUP,
    L10N_SYNTAX,
    L10N_UNKNOWN_MESSAGE,
    L10N_UNREADABLE,
    L10N_UNTRANSLATED,
    LAYER_EMPTY,
    SETUP_INVALID,
];
