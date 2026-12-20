//! `save-dump`: print a save or replay file as JSON.
//!
//! The dump is self-describing and needs no game: every table's column names and
//! types are in the file. Every length and checksum is verified while reading, and
//! the default [`Limits`] for untrusted input apply.

use std::path::PathBuf;

use clap::Args;
use parva_save::{Limits, dump_json};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::{path_text, read_file, save_error};
use crate::output::{Done, Render};

/// Arguments of `save-dump`.
#[derive(Args, Clone, Debug)]
pub struct SaveDumpArgs {
    /// The save or replay file.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
}

/// Result of `save-dump`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SaveDumpResult {
    /// The file.
    pub file: String,
    /// `save` or `replay`.
    pub kind: String,
    /// The dump: header, tables (or commands) and events.
    pub dump: Value,
}

impl Render for SaveDumpResult {
    fn text(&self) -> String {
        serde_json::to_string_pretty(&self.dump).unwrap_or_default()
    }
}

/// Runs `save-dump`.
pub fn run(args: &SaveDumpArgs) -> Done<SaveDumpResult> {
    let limits = Limits::default();
    let bytes = match read_file(&args.file, limits.max_file_len) {
        Ok(bytes) => bytes,
        Err(error) => return Done::failed(error),
    };
    match dump_json(bytes, &limits) {
        Ok(dump) => {
            let kind = dump
                .pointer("/header/kind")
                .and_then(Value::as_str)
                .unwrap_or("save")
                .to_owned();
            Done::ok(SaveDumpResult {
                file: path_text(&args.file),
                kind,
                dump,
            })
        }
        Err(error) => Done::failed(save_error(&args.file, error)),
    }
}
