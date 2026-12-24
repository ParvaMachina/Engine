//! Where a game keeps its files on the user's machine.
//!
//! Four directories, one per kind of file: configuration, data (saves,
//! autosaves, crash bundles), cache (compiled content) and logs. They are found
//! by a small implementation of the platform conventions rather than a crate (the
//! engine needs four paths, and a dependency would be supply-chain surface for
//! that):
//!
//! | | config | data | cache | logs |
//! |---|---|---|---|---|
//! | Linux | `$XDG_CONFIG_HOME` | `$XDG_DATA_HOME` | `$XDG_CACHE_HOME` | `$XDG_STATE_HOME` |
//! | macOS | `~/Library/Application Support` | `~/Library/Application Support` | `~/Library/Caches` | `~/Library/Logs` |
//! | Windows | `%APPDATA%` | `%LOCALAPPDATA%` | `%LOCALAPPDATA%` | `%LOCALAPPDATA%` |
//!
//! each followed by `ParvaMachina/<game_id>` (and a `config`, `data`, `cache` or
//! `logs` level where several kinds share a base). The XDG variables fall back to
//! their usual places under `$HOME`, and a variable that is not an absolute path
//! is ignored, as the XDG specification says.
//!
//! Two things replace the base. `--data-dir <dir>` puts all four under `<dir>`
//! (`<dir>/config`, `<dir>/data`, `<dir>/cache`, `<dir>/logs`); so does a
//! **portable** install, a file named `portable` next to the executable (then
//! `<exe dir>/userdata` is the base). The command line wins over the marker.
//!
//! Everything here treats its input as untrusted: the game id becomes a path
//! segment, so it is held to `[a-z0-9][a-z0-9_-]*`; a data directory may not
//! climb out with `..`. Nothing is created until [`UserDirs::create_all`] is called.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Longest game id, in bytes.
pub const MAX_GAME_ID_LEN: usize = 64;

/// The name of the file whose presence next to the executable makes an install portable.
pub const PORTABLE_MARKER: &str = "portable";

/// The directory, next to the executable, a portable install keeps its files in.
pub const PORTABLE_DIR: &str = "userdata";

/// The vendor level of every path the engine derives on its own.
const VENDOR: &str = "ParvaMachina";

/// The platforms whose conventions are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// Linux and every other Unix that is not macOS (the XDG layout).
    Unix,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

impl Platform {
    /// The platform this build runs on.
    pub const fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Unix
        }
    }
}

/// Why the directories could not be resolved or created.
#[derive(Debug, thiserror::Error)]
pub enum DirsError {
    /// The game id would not be a safe path segment.
    #[error(
        "invalid game id `{0}`: use 1 to 64 characters of a-z, 0-9, `_` and `-`, starting with a letter or digit"
    )]
    InvalidGameId(String),
    /// `--data-dir` is empty or climbs out with `..`.
    #[error("invalid data directory `{path}`: {reason}")]
    InvalidDataDir {
        /// What was given.
        path: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The directory the platform keeps user files in is unknown.
    #[error(
        "cannot find the user directory: `{0}` is not set to an absolute path; pass `--data-dir`"
    )]
    NoHome(&'static str),
    /// A directory could not be created.
    #[error("cannot create `{path}`: {source}")]
    Create {
        /// The directory.
        path: PathBuf,
        /// The error.
        #[source]
        source: std::io::Error,
    },
}

impl DirsError {
    /// The stable error code (exit code 3): an input that is not valid, or one
    /// that cannot be used.
    pub fn code(&self) -> &'static str {
        match self {
            DirsError::InvalidGameId(_)
            | DirsError::InvalidDataDir { .. }
            | DirsError::NoHome(_) => crate::config::CODE_INVALID_VALUE,
            DirsError::Create { .. } => crate::config::CODE_IO_FAILED,
        }
    }
}

/// The four directories of a game. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserDirs {
    /// Configuration (`config.jsonc`).
    pub config: PathBuf,
    /// Saves, autosaves and crash bundles.
    pub data: PathBuf,
    /// Anything that can be built again (compiled content).
    pub cache: PathBuf,
    /// Log files.
    pub logs: PathBuf,
}

/// Whether `id` is a safe game id.
pub fn is_valid_game_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_GAME_ID_LEN
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

impl UserDirs {
    /// The directories of game `game_id` on this machine, from the real
    /// environment. `data_dir` is the `--data-dir` of the command line.
    ///
    /// # Errors
    ///
    /// [`DirsError`] for an invalid id or data directory, or when the platform's
    /// user directory is unknown.
    pub fn resolve(game_id: &str, data_dir: Option<&Path>) -> Result<UserDirs, DirsError> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        UserDirs::resolve_with(
            game_id,
            data_dir,
            Platform::current(),
            exe_dir.as_deref(),
            |name| std::env::var_os(name),
        )
    }

    /// As [`UserDirs::resolve`], for a platform, an executable directory and an
    /// environment the caller supplies (what the tests do).
    pub fn resolve_with(
        game_id: &str,
        data_dir: Option<&Path>,
        platform: Platform,
        exe_dir: Option<&Path>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Result<UserDirs, DirsError> {
        if !is_valid_game_id(game_id) {
            return Err(DirsError::InvalidGameId(game_id.to_owned()));
        }
        if let Some(dir) = data_dir {
            check_data_dir(dir)?;
            return Ok(UserDirs::under(dir));
        }
        if let Some(exe_dir) = exe_dir
            && exe_dir.join(PORTABLE_MARKER).is_file()
        {
            return Ok(UserDirs::under(&exe_dir.join(PORTABLE_DIR)));
        }
        let absolute = |name: &'static str| -> Option<PathBuf> {
            let value = PathBuf::from(var(name)?);
            value.is_absolute().then_some(value)
        };
        let require = |name: &'static str| absolute(name).ok_or(DirsError::NoHome(name));
        let game = |base: PathBuf| base.join(VENDOR).join(game_id);
        Ok(match platform {
            Platform::Unix => {
                let xdg = |name: &'static str, fallback: &[&str]| -> Result<PathBuf, DirsError> {
                    match absolute(name) {
                        Some(path) => Ok(path),
                        None => Ok(fallback
                            .iter()
                            .fold(require("HOME")?, |path, part| path.join(part))),
                    }
                };
                UserDirs {
                    config: game(xdg("XDG_CONFIG_HOME", &[".config"])?),
                    data: game(xdg("XDG_DATA_HOME", &[".local", "share"])?),
                    cache: game(xdg("XDG_CACHE_HOME", &[".cache"])?),
                    logs: game(xdg("XDG_STATE_HOME", &[".local", "state"])?).join("logs"),
                }
            }
            Platform::MacOs => {
                let library = require("HOME")?.join("Library");
                let support = game(library.join("Application Support"));
                UserDirs {
                    config: support.join("config"),
                    data: support.join("data"),
                    cache: game(library.join("Caches")),
                    logs: game(library.join("Logs")),
                }
            }
            Platform::Windows => {
                let roaming = game(require("APPDATA")?);
                let local = game(require("LOCALAPPDATA")?);
                UserDirs {
                    config: roaming.join("config"),
                    data: local.join("data"),
                    cache: local.join("cache"),
                    logs: local.join("logs"),
                }
            }
        })
    }

    /// The four directories under one `root`.
    fn under(root: &Path) -> UserDirs {
        UserDirs {
            config: root.join("config"),
            data: root.join("data"),
            cache: root.join("cache"),
            logs: root.join("logs"),
        }
    }

    /// The configuration file, `config.jsonc` in [`UserDirs::config`].
    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.jsonc")
    }

    /// Where saves the player asked for go.
    pub fn saves_dir(&self) -> PathBuf {
        self.data.join("saves")
    }

    /// Where autosaves and the exit save go (an
    /// [`AutosaveConfig::directory`](crate::AutosaveConfig::directory)).
    pub fn autosave_dir(&self) -> PathBuf {
        self.data.join("autosaves")
    }

    /// Where crash bundles go (a
    /// [`RecoveryConfig::directory`](crate::RecoveryConfig::directory)).
    pub fn crash_dir(&self) -> PathBuf {
        self.data.join("crashes")
    }

    /// Where the compiled-content cache goes.
    pub fn content_cache_dir(&self) -> PathBuf {
        self.cache.join("content")
    }

    /// Creates the four directories (and their parents) that do not exist yet.
    ///
    /// # Errors
    ///
    /// [`DirsError::Create`] for the first one that cannot be made.
    pub fn create_all(&self) -> Result<(), DirsError> {
        for path in [&self.config, &self.data, &self.cache, &self.logs] {
            std::fs::create_dir_all(path).map_err(|source| DirsError::Create {
                path: path.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

/// A data directory must name somewhere: not empty, and with no `..` step that
/// could climb out of a place the user meant.
fn check_data_dir(dir: &Path) -> Result<(), DirsError> {
    let invalid = |reason: &'static str| DirsError::InvalidDataDir {
        path: dir.display().to_string(),
        reason,
    };
    if dir.as_os_str().is_empty() {
        return Err(invalid("it is empty"));
    }
    if dir.components().any(|part| part == Component::ParentDir) {
        return Err(invalid("it contains `..`"));
    }
    if dir.as_os_str().to_string_lossy().contains('\0') {
        return Err(invalid("it contains a NUL byte"));
    }
    Ok(())
}
