//! The identity of the build that is running.
//!
//! It needs no build script: the engine version comes from cargo, the commit
//! from the `PARVA_BUILD_COMMIT` environment variable that CI sets while it
//! builds (a plain local build has none), and the target and profile from `cfg`.
//! The container the engine is developed in has no `git`, so reading the
//! repository at build time would not be repeatable there.
//!
//! The identity goes into crash-bundle manifests ([`RecoveryConfig::build_id`](crate::RecoveryConfig::build_id))
//! and reports. It is never part of the world hash.

use std::fmt;

/// What is running. See the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildId {
    /// Version of the engine (`parva_host`'s own package version).
    pub engine: &'static str,
    /// Version of the game, as the game says.
    pub game: &'static str,
    /// The commit the binary was built from, when CI said so.
    pub commit: Option<&'static str>,
    /// Architecture and operating system, such as `aarch64-macos`.
    pub target: &'static str,
    /// Whether this is a build with debug assertions.
    pub debug: bool,
    /// Container format version of saves and replays this build writes.
    pub save_format: u16,
    /// Container format version of replays this build writes.
    pub replay_format: u16,
}

/// The commit CI built the engine from, if it said.
const COMMIT: Option<&str> = option_env!("PARVA_BUILD_COMMIT");

/// Architecture and operating system of this build.
pub const TARGET: &str = if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
    "x86_64-linux"
} else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
    "aarch64-linux"
} else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
    "x86_64-macos"
} else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
    "aarch64-macos"
} else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
    "x86_64-windows"
} else if cfg!(all(target_arch = "aarch64", target_os = "windows")) {
    "aarch64-windows"
} else {
    "unknown"
};

impl BuildId {
    /// The identity of this build, for a game at version `game`.
    pub const fn current(game: &'static str) -> BuildId {
        BuildId {
            engine: env!("CARGO_PKG_VERSION"),
            game,
            commit: match COMMIT {
                Some(commit) if !commit.is_empty() => Some(commit),
                _ => None,
            },
            target: TARGET,
            debug: cfg!(debug_assertions),
            save_format: parva_save::FORMAT_VERSION,
            replay_format: parva_save::FORMAT_VERSION,
        }
    }
}

impl fmt::Display for BuildId {
    /// One line: `engine 0.0.0, game 1.2.3, commit abc123, aarch64-macos, debug, save v2, replay v2`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "engine {}, game {}", self.engine, self.game)?;
        if let Some(commit) = self.commit {
            write!(f, ", commit {commit}")?;
        }
        write!(
            f,
            ", {}, {}, save v{}, replay v{}",
            self.target,
            if self.debug { "debug" } else { "release" },
            self.save_format,
            self.replay_format
        )
    }
}
