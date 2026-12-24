//! The files a command is about to write: none of them is replaced unless
//! `--force` says so.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use super::path_text;
use crate::codes;
use crate::output::CliError;

/// A file a command would write (`--dry-run`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlannedFile {
    /// What it would hold: `replay`, `save`, `trace` or `map`.
    pub kind: String,
    /// Where.
    pub path: String,
    /// Whether a file is there already (then `--force` was given).
    pub exists: bool,
}

/// The file `path` names, however it is spelled: its directory resolved (`.`,
/// `..`, links) and the file name. The name itself is not resolved: writing
/// replaces a link, it does not follow it.
fn target(path: &Path) -> PathBuf {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    match (std::fs::canonicalize(directory), path.file_name()) {
        (Ok(directory), Some(name)) => directory.join(name),
        // A directory that is not there: nothing can be written to it.
        _ => path.to_path_buf(),
    }
}

/// Checks the output files of a command before it does any work.
///
/// # Errors
///
/// `io.would_overwrite` for a file that exists without `force`,
/// `usage.invalid_arguments` when two outputs name the same file.
pub(crate) fn check(
    outputs: &[(&'static str, &Path)],
    force: bool,
) -> Result<Vec<PlannedFile>, CliError> {
    let mut planned = Vec::with_capacity(outputs.len());
    let targets: Vec<PathBuf> = outputs.iter().map(|(_, path)| target(path)).collect();
    for (index, (kind, path)) in outputs.iter().enumerate() {
        let same = targets[..index]
            .iter()
            .position(|other| *other == targets[index]);
        if let Some(other) = same.map(|at| outputs[at].0) {
            return Err(CliError::new(
                codes::USAGE_INVALID,
                format!(
                    "{}: the {other} and the {kind} output name the same file",
                    path.display()
                ),
            ));
        }
        // A dangling link counts: writing would replace it.
        let exists = path.symlink_metadata().is_ok();
        if exists && !force {
            return Err(CliError::new(
                codes::IO_OVERWRITE,
                format!(
                    "{}: the file exists; pass --force to replace it",
                    path.display()
                ),
            )
            .with_details(serde_json::json!({ "path": path_text(path), "kind": kind })));
        }
        planned.push(PlannedFile {
            kind: (*kind).to_owned(),
            path: path_text(path),
            exists,
        });
    }
    Ok(planned)
}
