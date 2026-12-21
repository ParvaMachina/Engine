//! The run mode: development or release.
//!
//! The mode is a **run-time** setting, not a cargo feature (a modder may switch
//! development tools on in a release binary, to hot-reload content). Its default
//! follows the build: a debug build starts in [`Mode::Dev`], a release build in
//! [`Mode::Release`]. The configuration file and the command line override it
//! ([`EngineConfig`](crate::EngineConfig)).
//!
//! The development tools are the ones that observe or reshape a run without
//! changing what it computes: the timeline, write attribution, the causality
//! log, order shuffling, cache verification, fault injection and content swaps.
//! A host in release mode refuses them with [`ModeError`] (error code
//! [`ModeError::CODE`]). None of them ever reaches the world hash.

use std::fmt;

/// Whether the development tools are available.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Development tools are available.
    Dev,
    /// Development tools are refused.
    Release,
}

impl Mode {
    /// The mode of this build: [`Mode::Dev`] with debug assertions, else [`Mode::Release`].
    pub const fn for_build() -> Mode {
        if cfg!(debug_assertions) {
            Mode::Dev
        } else {
            Mode::Release
        }
    }

    /// `dev` or `release`, as written in the configuration and in manifests.
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Dev => "dev",
            Mode::Release => "release",
        }
    }

    /// The mode called `name` (`dev` or `release`).
    pub fn parse(name: &str) -> Option<Mode> {
        match name {
            "dev" => Some(Mode::Dev),
            "release" => Some(Mode::Release),
            _ => None,
        }
    }

    /// Whether this is [`Mode::Dev`].
    pub const fn is_dev(self) -> bool {
        matches!(self, Mode::Dev)
    }

    /// `Ok` in development mode; in release mode a [`ModeError`] naming `feature`.
    pub fn require_dev(self, feature: &'static str) -> Result<(), ModeError> {
        if self.is_dev() {
            Ok(())
        } else {
            Err(ModeError { feature })
        }
    }
}

impl Default for Mode {
    fn default() -> Mode {
        Mode::for_build()
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A development tool was asked for in release mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "{feature} is a development tool and the run mode is release; pass `--mode dev` or set `mode` to `dev`"
)]
pub struct ModeError {
    /// What was asked for (a flag or a setting, as the user wrote it).
    pub feature: &'static str,
}

impl ModeError {
    /// The stable error code of a refused development tool (exit code 2).
    pub const CODE: &'static str = "mode.dev_only";

    /// [`ModeError::CODE`].
    pub fn code(&self) -> &'static str {
        Self::CODE
    }
}
