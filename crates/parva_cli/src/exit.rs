//! Process exit codes.
//!
//! Every command ends with one of these. `0` means the command did what it was
//! asked to; anything else means it did not, and the JSON output (or stderr in
//! text mode) carries an error code from the [catalogue](crate::codes) that says
//! why. The mapping from error code to exit code is part of the catalogue, so a
//! script can branch on the number and an agent can read the code.

/// Success.
pub const OK: u8 = 0;
/// A failure that no other code names: the game could not set up, a tick or a
/// seed failed, an internal error, or a finding that has no code of its own (a
/// rule test or an expectation of the laboratory that does not hold).
pub const FAILURE: u8 = 1;
/// The command line is wrong.
pub const USAGE: u8 = 2;
/// A file or directory the command was pointed at cannot be read or written.
pub const INPUT: u8 = 3;
/// The content has errors.
pub const CONTENT: u8 = 4;
/// A save, replay or trace is corrupt, unsupported, or from another game or content.
pub const CONTAINER: u8 = 5;
/// A replay did not reproduce: the simulation diverged from the recording.
pub const DIVERGED: u8 = 6;
/// The map source was rejected.
pub const MAP: u8 = 7;
/// A performance or memory budget was exceeded, or a memory gate had nothing to
/// judge.
pub const BUDGET: u8 = 8;

/// One documented exit code: `(code, name, meaning)`.
pub type ExitInfo = (u8, &'static str, &'static str);

/// Every exit code a command can end with, in ascending order.
pub const DOCUMENTED: &[ExitInfo] = &[
    (OK, "ok", "the command did what it was asked to"),
    (
        FAILURE,
        "failure",
        "the game could not set up, a tick failed, a rule test or a lab expectation does not hold, or an internal error occurred",
    ),
    (USAGE, "usage", "the command line is wrong"),
    (
        INPUT,
        "input",
        "a file or directory could not be read or written",
    ),
    (CONTENT, "content", "the content has errors"),
    (
        CONTAINER,
        "container",
        "a save, replay or trace is corrupt, unsupported, or does not belong to this game or content",
    ),
    (
        DIVERGED,
        "diverged",
        "a replay did not reproduce: the simulation diverged from the recording",
    ),
    (MAP, "map", "the map source was rejected"),
    (
        BUDGET,
        "budget",
        "a performance or memory budget was exceeded, or a memory gate had nothing to judge",
    ),
];

/// Whether `code` is one of the [`DOCUMENTED`] exit codes.
pub fn is_documented(code: u8) -> bool {
    DOCUMENTED
        .iter()
        .any(|(documented, _, _)| *documented == code)
}
