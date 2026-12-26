//! Output: the envelope every command prints, and how it is rendered.
//!
//! With `--format json` a command prints exactly one JSON document on stdout
//! and nothing on stderr, success or failure:
//!
//! ```text
//! { "schema_version": 1, "command": "validate", "ok": false,
//!   "result": { ... },                       // what the command found, when it got that far
//!   "error":  { "code": "content.invalid", "exit_code": 4, "message": "...", "details": ... } }
//! ```
//!
//! `ok` is `true` exactly when the process exits `0`. `result` and `error` can
//! both be present: a failed validation still reports its findings. The shape
//! of the document is published: `schema output <command>` prints its JSON
//! Schema, generated from the same Rust types that serialize it, so schema and
//! output cannot drift apart.
//!
//! With `--format text` (the default) the result is printed for people on
//! stdout and an error on stderr as `error[<code>]: <message>`, followed by
//! `; <hint>` when the error has one.
//!
//! A hint names what to do about an error on the command line, a flag for
//! instance. It is no part of the message: the document carries it as
//! `error.details.hint`, so that a caller which offers no command line (`mcp`)
//! can put its own there.

use std::io::Write;

use clap::ValueEnum;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::codes::{self, ErrorCode};
use crate::exit;

/// Version of the envelope and of the result shapes. Bumped on any change that
/// is not backwards compatible.
pub const SCHEMA_VERSION: u32 = 1;

/// How a command prints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// For people.
    #[default]
    Text,
    /// One JSON document, for programs and agents.
    Json,
}

/// Where a command prints: the two output streams.
pub struct Io<'a> {
    /// Standard output.
    pub out: &'a mut dyn Write,
    /// Standard error.
    pub err: &'a mut dyn Write,
}

/// The error part of an envelope.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct ErrorBody {
    /// A code of the catalogue (`schema errors` lists them).
    pub code: String,
    /// The exit code the process ends with.
    pub exit_code: u8,
    /// What went wrong, for people.
    pub message: String,
    /// Structured detail, shaped by the code.
    pub details: Option<Value>,
}

/// The document every command prints with `--format json`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Envelope<T> {
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// The command that produced the document.
    pub command: String,
    /// Whether the process exits `0`.
    pub ok: bool,
    /// What the command found or produced.
    pub result: Option<T>,
    /// Why the command failed.
    pub error: Option<ErrorBody>,
}

/// An error a command ends with.
#[derive(Clone, Debug)]
pub struct CliError {
    /// The catalogue entry.
    pub code: ErrorCode,
    /// What went wrong.
    pub message: String,
    /// Structured detail.
    pub details: Option<Value>,
    /// What to do about it on the command line; see the [module docs](self).
    pub hint: Option<String>,
}

impl CliError {
    /// An error with `code` and `message`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> CliError {
        CliError {
            code,
            message: message.into(),
            details: None,
            hint: None,
        }
    }

    /// The same error with structured detail.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> CliError {
        self.details = Some(details);
        self
    }

    /// The same error with a hint. Its `details` must be an object or absent.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> CliError {
        self.hint = Some(hint.into());
        self
    }

    fn body(&self) -> ErrorBody {
        let mut details = self.details.clone();
        if let Some(hint) = &self.hint {
            let details = details.get_or_insert_with(|| Value::Object(serde_json::Map::new()));
            debug_assert!(
                details.is_object(),
                "{}: a hint needs `details` to be an object or absent",
                self.code.code
            );
            if let Value::Object(details) = details {
                details.insert("hint".to_owned(), Value::String(hint.clone()));
            }
        }
        ErrorBody {
            code: self.code.code.to_owned(),
            exit_code: self.code.exit,
            message: self.message.clone(),
            details,
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.code, self.message)
    }
}

impl std::error::Error for CliError {}

/// What a command produced: findings, a failure, or both.
#[derive(Debug)]
pub struct Done<T> {
    /// What it found or made, when it got that far.
    pub result: Option<T>,
    /// Why it failed.
    pub error: Option<CliError>,
}

impl<T> Done<T> {
    /// A success.
    pub fn ok(result: T) -> Done<T> {
        Done {
            result: Some(result),
            error: None,
        }
    }

    /// A failure with nothing to show.
    pub fn failed(error: CliError) -> Done<T> {
        Done {
            result: None,
            error: Some(error),
        }
    }

    /// A failure that still has findings to show.
    pub fn failed_with(result: T, error: CliError) -> Done<T> {
        Done {
            result: Some(result),
            error: Some(error),
        }
    }
}

impl<T> From<CliError> for Done<T> {
    fn from(error: CliError) -> Done<T> {
        Done::failed(error)
    }
}

/// A result that can be printed for people.
pub trait Render {
    /// The text form, without a trailing newline.
    fn text(&self) -> String;
}

/// Prints `done` as the output of `command` and returns the exit code.
pub fn emit<T>(command: &str, format: Format, done: Done<T>, io: &mut Io<'_>) -> u8
where
    T: Serialize + Render,
{
    let exit_code = done
        .error
        .as_ref()
        .map_or(exit::OK, |error| error.code.exit);
    match format {
        Format::Json => {
            let envelope = Envelope {
                schema_version: SCHEMA_VERSION,
                command: command.to_owned(),
                ok: done.error.is_none(),
                result: done.result,
                error: done.error.as_ref().map(CliError::body),
            };
            match serde_json::to_string(&envelope) {
                Ok(line) => {
                    let _ = writeln!(io.out, "{line}");
                    exit_code
                }
                Err(error) => {
                    // Serializing plain data cannot fail; if it does, say so in
                    // the same shape, built by hand.
                    let fallback = CliError::new(codes::INTERNAL, error.to_string());
                    let _ = writeln!(
                        io.out,
                        "{}",
                        serde_json::json!({
                            "schema_version": SCHEMA_VERSION,
                            "command": command,
                            "ok": false,
                            "result": null,
                            "error": fallback.body(),
                        })
                    );
                    fallback.code.exit
                }
            }
        }
        Format::Text => {
            if let Some(result) = &done.result {
                let _ = writeln!(io.out, "{}", result.text());
            }
            if let Some(error) = &done.error {
                let _ = write!(io.err, "error[{}]: {}", error.code.code, error.message);
                if let Some(hint) = &error.hint {
                    let _ = write!(io.err, "; {hint}");
                }
                let _ = writeln!(io.err);
            }
            exit_code
        }
    }
}

/// Prints an error that happened before a command's result type was known
/// (a bad command line).
pub fn emit_error(command: &str, format: Format, error: CliError, io: &mut Io<'_>) -> u8 {
    emit::<Nothing>(command, format, Done::failed(error), io)
}

/// The result type of an error with nothing to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Nothing {}

impl Render for Nothing {
    fn text(&self) -> String {
        String::new()
    }
}

/// Hex text of 8 bytes of a 64-bit hash: `0x` and 16 digits.
pub fn hash_text(hash: u64) -> String {
    format!("{hash:#018x}")
}

/// Lower-case hex text of bytes.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
