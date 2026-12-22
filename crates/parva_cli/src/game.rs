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

use parva_content::{ContentCompiler, ContentDb, Location};
use parva_save::TableRegistry;
use parva_sim::{ContentSwap, Sim, World};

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

/// A problem a game finds in content that compiled but cannot start a game:
/// a reference to the game's own data (a map, a table) that does not resolve, or
/// a value the simulation refuses. `validate` reports each as an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupFinding {
    /// What is wrong.
    pub message: String,
    /// The definition the problem is in, when it has a position.
    pub location: Option<Location>,
    /// A suggested fix.
    pub help: Option<String>,
}

impl SetupFinding {
    /// A finding without a position or help.
    pub fn new(message: impl Into<String>) -> SetupFinding {
        SetupFinding {
            message: message.into(),
            location: None,
            help: None,
        }
    }

    /// Points the finding at `location`.
    #[must_use]
    pub fn at(mut self, location: Option<Location>) -> SetupFinding {
        self.location = location;
        self
    }

    /// Adds a suggested fix.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> SetupFinding {
        self.help = Some(help.into());
        self
    }
}

/// What the commands need from a game.
///
/// A game is `Send + Sync`: the commands hand it to the host's content binder,
/// which a running session may call from its own thread.
pub trait Game: Send + Sync {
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

    /// The locale every message exists in, the end of every fallback chain.
    /// `validate` compares the other translations with it.
    fn base_locale(&self) -> &str {
        "en"
    }

    /// Checks that `content`, which compiled, can start a game of this game's
    /// default scenario: what the content names in the game's own data (a
    /// province on the map, say) exists, and what the simulation refuses is not
    /// asked of it. `validate` reports every finding as an error, so what
    /// validates here builds in `run`.
    ///
    /// The default finds nothing: a game with no such checks gains nothing from
    /// overriding it.
    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        let _ = content;
        Vec::new()
    }

    /// Turns compiled `content` into the resources the game's systems read, as a
    /// [`ContentSwap`] whose fingerprint is the content's
    /// (`ContentSwap::new(*content.fingerprint().as_bytes())`), with a value for
    /// every resource that depends on content.
    ///
    /// `replay` and `bisect` call it to redo a content swap that a recorded run
    /// made (a development run that picked up changed content): the content comes
    /// out of the replay, and this is how it reaches the simulation. The same
    /// binding is what the game gives a running host that swaps content.
    ///
    /// The default refuses: a game that never swaps content has nothing to bind,
    /// and a replay of a swapped run then fails with `replay.swap_failed`.
    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        let _ = content;
        Err("this game does not bind content for swaps".into())
    }

    /// Builds a simulation: the world from `content` (or the loaded world) with
    /// the game's systems, handlers, commands and invariants, seeded with `seed`.
    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError>;
}
