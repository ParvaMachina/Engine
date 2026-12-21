//! What the host needs to write files: who is writing ([`SaveContext`]) and
//! what can go wrong ([`PersistError`]).
//!
//! Three things write files from a host: a crash bundle
//! ([`recovery`](crate::recovery)), autosaves and the exit save
//! ([`autosave`](crate::autosave)), and a save asked for by hand
//! ([`Host::save_in_background`](crate::Host::save_in_background)). All of them
//! encode a [`Snapshot`](parva_sim::Snapshot) with `parva_save` and need the same
//! three things: the identity of the game, the registry of its tables and the
//! ceilings the container must respect. A host is given them once.

use std::sync::Arc;

use parva_save::{Codec, Limits, SaveIdentity, SaveOptions, TableRegistry};

/// The game's identity, its table registry and the ceilings a written file must
/// respect: what every file the host writes is encoded with.
#[derive(Clone, Debug)]
pub struct SaveContext {
    /// Who writes the files (game id and version, content and map fingerprints).
    pub identity: SaveIdentity,
    /// The tables of the game.
    pub registry: Arc<TableRegistry>,
    /// Ceilings of the written containers.
    pub limits: Limits,
}

impl SaveContext {
    /// A context with the default ceilings.
    pub fn new(identity: SaveIdentity, registry: TableRegistry) -> SaveContext {
        SaveContext {
            identity,
            registry: Arc::new(registry),
            limits: Limits::default(),
        }
    }

    /// Options for a file the player asked for: zstd, the smallest.
    pub(crate) fn manual_options(&self) -> SaveOptions {
        SaveOptions {
            codec: Codec::Zstd,
            limits: self.limits.clone(),
        }
    }

    /// Options for a file written without anybody waiting for it (autosave,
    /// exit save, crash bundle): lz4, the fastest.
    pub(crate) fn quick_options(&self) -> SaveOptions {
        SaveOptions {
            limits: self.limits.clone(),
            ..SaveOptions::autosave()
        }
    }
}

/// Why a file could not be written.
#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    /// The host was not given a [`SaveContext`].
    #[error("the host has no save context; call `set_save_context` first")]
    NoContext,
    /// The feature the call needs is not switched on.
    #[error("{0} is not enabled on this host")]
    NotEnabled(&'static str),
    /// The host halted: a stopped simulation is never saved, its world may be half-applied.
    #[error("the host is halted; a halted simulation is not saved")]
    Halted,
    /// A background save is already running; only one runs at a time.
    #[error("a background save is already running")]
    InProgress,
    /// Encoding or writing a container failed.
    #[error(transparent)]
    Save(#[from] parva_save::SaveError),
    /// A file or directory could not be written.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The background thread could not be started.
    #[error("could not start the save thread: {0}")]
    Spawn(#[source] std::io::Error),
}

impl PersistError {
    pub(crate) fn io(what: impl Into<String>, source: std::io::Error) -> PersistError {
        PersistError::Io {
            what: what.into(),
            source,
        }
    }
}
