//! A log file that rotates by size.
//!
//! [`RotatingFile`] is an [`io::Write`] sink for a `tracing` subscriber (the
//! subscriber itself is a layer-4 concern; the host only depends on `tracing`).
//! It writes `parva.log`; when the next write would take the file past
//! [`LogFileConfig::max_bytes`] it moves the file to `parva.log.1` (pushing the
//! older ones to `.2`, `.3`, ...), keeps the newest [`LogFileConfig::keep`] of
//! them and deletes the rest, and starts a fresh file.
//!
//! Rotation depends on size only. File names carry no date or time: the host
//! reads no wall clock for them, and two runs of a test produce the same names.
//! A write never makes a file larger than the ceiling: a line that does not fit
//! the room left goes to the next file whole, and a line longer than the whole
//! ceiling is split across files.
//!
//! [`LogFile`] is the cloneable, thread-safe handle a subscriber's writer
//! factory hands out.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The smallest size ceiling accepted, in bytes.
pub const MIN_LOG_BYTES: u64 = 1024;

/// The most rotated files that may be kept.
pub const MAX_LOG_KEEP: usize = 100;

/// The default file name.
pub const DEFAULT_LOG_FILE_NAME: &str = "parva.log";

/// Settings of a rotating log file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFileConfig {
    /// The directory the files live in. Created when the log is opened.
    pub directory: PathBuf,
    /// The name of the active file; the rotated ones add `.1`, `.2`, ...
    pub file_name: String,
    /// The size no file passes, in bytes ([`MIN_LOG_BYTES`] at least).
    pub max_bytes: u64,
    /// How many rotated files to keep besides the active one (`0` to [`MAX_LOG_KEEP`]).
    pub keep: usize,
}

impl LogFileConfig {
    /// `parva.log` in `directory`, rotating at `max_bytes` and keeping `keep` old files.
    pub fn new(directory: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> LogFileConfig {
        LogFileConfig {
            directory: directory.into(),
            file_name: DEFAULT_LOG_FILE_NAME.to_owned(),
            max_bytes,
            keep,
        }
    }

    fn check(&self) -> Result<(), LogFileError> {
        let invalid = |reason: &'static str| Err(LogFileError::InvalidConfig(reason));
        if self.max_bytes < MIN_LOG_BYTES {
            return invalid("max_bytes must be at least 1024");
        }
        if self.keep > MAX_LOG_KEEP {
            return invalid("keep must be at most 100");
        }
        let name = &self.file_name;
        if name.is_empty()
            || name.len() > 100
            || name == "."
            || name == ".."
            || name.contains(['/', '\\', '\0'])
        {
            return invalid("file_name must be a plain file name");
        }
        Ok(())
    }

    /// The path of rotated file `number` (`1` is the newest).
    pub fn rotated_path(&self, number: usize) -> PathBuf {
        self.directory.join(format!("{}.{number}", self.file_name))
    }

    /// The path of the active file.
    pub fn active_path(&self) -> PathBuf {
        self.directory.join(&self.file_name)
    }
}

/// Why a log file could not be opened or rotated.
#[derive(Debug, thiserror::Error)]
pub enum LogFileError {
    /// A setting is out of range.
    #[error("invalid log file configuration: {0}")]
    InvalidConfig(&'static str),
    /// The active file exists and is not a regular file (a link, a directory).
    #[error("`{0}` exists and is not a regular file")]
    NotAFile(PathBuf),
    /// A file or directory could not be used.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// The error.
        #[source]
        source: io::Error,
    },
}

impl LogFileError {
    fn io(what: impl Into<String>, source: io::Error) -> LogFileError {
        LogFileError::Io {
            what: what.into(),
            source,
        }
    }
}

/// A file that rotates by size. See the [module docs](self).
#[derive(Debug)]
pub struct RotatingFile {
    config: LogFileConfig,
    /// `None` between a failed rotation and the next successful open.
    file: Option<File>,
    size: u64,
}

impl RotatingFile {
    /// Opens the active file for appending, creating the directory and the file.
    ///
    /// # Errors
    ///
    /// [`LogFileError`] for an invalid setting, a file that is not a regular
    /// file, or an I/O failure.
    pub fn open(config: LogFileConfig) -> Result<RotatingFile, LogFileError> {
        config.check()?;
        std::fs::create_dir_all(&config.directory).map_err(|source| {
            LogFileError::io(
                format!("cannot create `{}`", config.directory.display()),
                source,
            )
        })?;
        let (file, size) = open_active(&config.active_path())?;
        Ok(RotatingFile {
            config,
            file: Some(file),
            size,
        })
    }

    /// The settings.
    pub fn config(&self) -> &LogFileConfig {
        &self.config
    }

    /// Bytes in the active file.
    pub fn len(&self) -> u64 {
        self.size
    }

    /// Whether the active file is empty.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Moves the active file to `.1`, ages the others, drops the ones past
    /// [`LogFileConfig::keep`] and starts a fresh file.
    ///
    /// # Errors
    ///
    /// An I/O failure; the next write tries to open a file again.
    pub fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        let keep = self.config.keep;
        // Files past `keep` from an earlier run with a larger setting go too.
        self.prune_beyond_keep()?;
        if keep > 0 {
            for number in (1..keep).rev() {
                let from = self.config.rotated_path(number);
                if from.exists() {
                    std::fs::rename(&from, self.config.rotated_path(number + 1))?;
                }
            }
            std::fs::rename(self.config.active_path(), self.config.rotated_path(1))?;
        } else {
            remove_if_present(&self.config.active_path())?;
        }
        let (file, size) =
            open_active(&self.config.active_path()).map_err(|error| match error {
                LogFileError::Io { source, .. } => source,
                other => io::Error::other(other.to_string()),
            })?;
        self.file = Some(file);
        self.size = size;
        Ok(())
    }

    /// Deletes the rotated files numbered above [`LogFileConfig::keep`].
    fn prune_beyond_keep(&self) -> io::Result<()> {
        let prefix = format!("{}.", self.config.file_name);
        for entry in std::fs::read_dir(&self.config.directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(digits) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
                continue;
            };
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let beyond = digits
                .parse::<usize>()
                .map_or(true, |number| number > self.config.keep);
            if beyond && entry.file_type()?.is_file() {
                remove_if_present(&entry.path())?;
            }
        }
        Ok(())
    }

    fn ensure_open(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            let (file, size) = open_active(&self.config.active_path())
                .map_err(|error| io::Error::other(error.to_string()))?;
            self.file = Some(file);
            self.size = size;
        }
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("the log file is not open"))
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.ensure_open()?;
        let max = self.config.max_bytes;
        let wanted = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        // A line that fits an empty file but not the room left starts a new file.
        if self.size >= max || (self.size > 0 && wanted > max - self.size) {
            self.rotate()?;
        }
        let room = max.saturating_sub(self.size);
        let take = usize::try_from(room.min(wanted)).unwrap_or(buf.len());
        let written = self.ensure_open()?.write(&buf[..take])?;
        self.size = self
            .size
            .saturating_add(u64::try_from(written).unwrap_or(0));
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

/// A [`RotatingFile`] that many threads can write to. Cheap to clone.
#[derive(Clone, Debug)]
pub struct LogFile {
    inner: Arc<Mutex<RotatingFile>>,
}

impl LogFile {
    /// Opens the log (see [`RotatingFile::open`]).
    pub fn open(config: LogFileConfig) -> Result<LogFile, LogFileError> {
        Ok(LogFile {
            inner: Arc::new(Mutex::new(RotatingFile::open(config)?)),
        })
    }

    fn file(&self) -> std::sync::MutexGuard<'_, RotatingFile> {
        // A panic while writing a log line must not silence every later line.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The path of the active file.
    pub fn active_path(&self) -> PathBuf {
        self.file().config.active_path()
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file().flush()
    }
}

impl Write for &LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file().flush()
    }
}

/// Opens `path` for appending and says how long it already is. A path that
/// exists and is not a regular file (a symbolic link, say) is refused: the log
/// directory is the user's, but a planted link must not redirect the writes.
fn open_active(path: &Path) -> Result<(File, u64), LogFileError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(LogFileError::NotAFile(path.to_path_buf()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(LogFileError::io(
                format!("cannot inspect `{}`", path.display()),
                error,
            ));
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| LogFileError::io(format!("cannot open `{}`", path.display()), error))?;
    let size = file
        .metadata()
        .map_err(|error| LogFileError::io(format!("cannot inspect `{}`", path.display()), error))?
        .len();
    Ok((file, size))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
