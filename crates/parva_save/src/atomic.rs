//! Atomic file replacement.
//!
//! A save is written to a temporary file next to its destination, flushed to
//! disk, and only then renamed over the destination. A failure at any point
//! removes the temporary file and leaves the previous save exactly as it was.
//!
//! A process that is killed leaves its temporary file behind, and a later one
//! may have the same process id (in a container it always does). A name that is
//! taken is therefore skipped: what is there is not the caller's to replace or
//! to remove.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::SaveError;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// How many taken names of temporary files are skipped before the write fails.
const MAX_TAKEN_NAMES: u32 = 100_000;

/// Writes `bytes` to `path` atomically.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), SaveError> {
    write_atomic_with(path, |file| file.write_all(bytes))
}

/// Writes the file with `write` and atomically moves it to `path`. If `write`
/// fails, the temporary file is removed and `path` is untouched.
pub fn write_atomic_with<F>(path: &Path, write: F) -> Result<(), SaveError>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    let file_name = path.file_name().ok_or_else(|| {
        SaveError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the save path has no file name",
        ))
    })?;
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let (temp, file) = create_temp(file_name, directory).map_err(SaveError::Io)?;
    let result = write_and_rename(file, &temp, path, directory, write);
    if result.is_err() {
        // Best effort: the original error is the one worth reporting.
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(SaveError::Io)
}

/// Creates a temporary file for `file_name` under a name nothing has.
fn create_temp(file_name: &OsStr, directory: &Path) -> io::Result<(PathBuf, File)> {
    let mut taken = 0;
    loop {
        let mut temp_name = file_name.to_os_string();
        temp_name.push(format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = directory.join(temp_name);
        // `create_new` follows no link: a name that is one counts as taken.
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                taken += 1;
                if taken == MAX_TAKEN_NAMES {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn write_and_rename<F>(
    mut file: File,
    temp: &Path,
    path: &Path,
    directory: &Path,
    write: F,
) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    write(&mut file)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temp, path)?;
    // Make the rename itself durable. Not every platform can open a directory.
    if let Ok(dir) = File::open(directory) {
        let _ = dir.sync_all();
    }
    Ok(())
}
