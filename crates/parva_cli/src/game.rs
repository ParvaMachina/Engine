//! What a game provides to the shared commands.
//!
//! `parva_cli` is a library (ADR-022): the game's binary embeds the commands and
//! hands them a [`Game`]. The commands never learn the game's tables, systems or
//! kinds; they ask the game to build things and run what comes back.
//!
//! A game's binary is typically:
//!
//! ```ignore
//! fn main() -> std::process::ExitCode {
//!     parva_cli::game_main(&MyGame)
//! }
//! ```

use std::path::PathBuf;

use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{Sim, World};

/// A boxed error, for the game's own failures.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The scenario a run starts from when none is named. A game treats it as its
/// ordinary new game.
pub const DEFAULT_SCENARIO: &str = "default";

/// A content layer on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentLayer {
    /// Layer name: `A-Z a-z 0-9 _ - .`, 1-64 characters, not starting with a dot.
    pub name: String,
    /// The directory.
    pub path: PathBuf,
}

/// Where a simulation starts.
#[derive(Debug)]
pub enum SimStart<'a> {
    /// A new game of this scenario ([`DEFAULT_SCENARIO`] for the ordinary one).
    New {
        /// Scenario identifier, as written into a replay.
        scenario: &'a str,
    },
    /// A world restored from a save: build the simulation around it with the
    /// systems and commands registered, resuming at the world's tick.
    Loaded {
        /// The restored world.
        world: World,
    },
}

/// What the commands need from a game.
pub trait Game {
    /// Identifier of the game, as written into saves and replays.
    fn id(&self) -> &str;

    /// Version of the game (semver text), as written into saves and replays.
    fn version(&self) -> &str;

    /// The content compiler: the game's kinds and rule schema.
    fn content_compiler(&self) -> Result<ContentCompiler, BoxError>;

    /// The content layers used when the command line names none, base first.
    fn default_content_layers(&self) -> Vec<ContentLayer>;

    /// The table types the game's saves hold.
    fn table_registry(&self) -> Result<TableRegistry, BoxError>;

    /// Fingerprint of the baked map the game runs on (all zeroes for none).
    fn map_fingerprint(&self) -> [u8; 32];

    /// Builds a simulation: the world from `content` (or the loaded world) with
    /// the game's systems, handlers, commands and invariants, seeded with `seed`.
    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError>;
}
