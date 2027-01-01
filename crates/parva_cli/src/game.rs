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

use std::collections::BTreeMap;
use std::path::PathBuf;

use parva_content::{ContentCompiler, ContentDb, Location};
use parva_rules::ExplainNode;
use parva_save::{SaveError, TableRegistry};
use parva_sim::{ContentSwap, Sim, Snapshot, World};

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

/// Gives `registry` the ids, with their aliases, of every content kind it
/// declares, as `content` numbers them. A kind the content does not have gets an
/// empty id table. The kind the content's events are compiled from also gets
/// their option ids, when something stores its options. A [`Game`] that overrides
/// [`content_registry`](Game::content_registry) calls it once it has declared
/// everything.
///
/// # Errors
///
/// The registry refuses the ids (an id listed twice).
pub fn set_content_ids(registry: &mut TableRegistry, content: &ContentDb) -> Result<(), SaveError> {
    for kind in registry.declared_content_kinds() {
        let mut ids = Vec::new();
        let mut aliases = BTreeMap::new();
        if let Some(table) = content.kind(&kind) {
            for definition in table.iter() {
                ids.push(definition.id().to_owned());
                for alias in definition.aliases() {
                    aliases.insert(alias.clone(), definition.id().to_owned());
                }
            }
        }
        registry.set_content_ids(&kind, ids, aliases)?;
    }
    set_option_ids(registry, content)
}

/// Gives the option ids of every event of `content` for the kinds whose options
/// a save refers to, so that a load follows an option by its id.
fn set_option_ids(registry: &mut TableRegistry, content: &ContentDb) -> Result<(), SaveError> {
    let Some(set) = content.events() else {
        return Ok(());
    };
    for kind in registry.option_content_kinds() {
        // The event set does not carry the name of its kind: the event kind is
        // the one whose definitions are the events, in their order. For another
        // one nothing is given, and a save of other content that refers to its
        // options is refused.
        let is_event_kind = content.kind(&kind).is_some_and(|table| {
            table
                .iter()
                .map(|definition| definition.id())
                .eq(set.events().iter().map(|event| event.id()))
        });
        if !is_event_kind {
            continue;
        }
        let options = set
            .events()
            .iter()
            .map(|event| {
                let ids = event.options().iter().map(|option| option.id().to_owned());
                ids.collect()
            })
            .collect();
        registry.set_option_ids(&kind, options)?;
    }
    Ok(())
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

    /// The table types the game's saves hold, with no content at hand. The
    /// commands that only look at a save read it with this registry
    /// ([`TableRegistry::for_inspection`]).
    fn table_registry(&self) -> Result<TableRegistry, BoxError>;

    /// The registry a session on `content` writes and loads its saves with: what
    /// [`table_registry`](Self::table_registry) declares, plus the ids of the
    /// content kinds. Saves carry those ids, so that a later content can follow
    /// them; `run`, `replay` and hosted runs (autosave, crash bundle) all build
    /// their registry here.
    ///
    /// The default sets the ids ([`set_content_ids`]) of the kinds
    /// `table_registry` declares. A game whose declarations depend on the content
    /// (event payload layouts, say) overrides it.
    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        let mut registry = self.table_registry()?;
        set_content_ids(&mut registry, content)?;
        Ok(registry)
    }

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

    /// How the value of the cell at slot `row` of `column` in `table` comes
    /// about, item by item: what `explain --why` prints. The caller has checked
    /// that the row is live.
    ///
    /// The root of the tree is the value of the cell, worked out again from what
    /// `snapshot` holds: its tables and the resources bound from the content. A
    /// derivation therefore reads only what keeps its value between the tick
    /// that wrote the cell and the tick asked about.
    ///
    /// `None` for a cell the game does not explain, which is every cell by
    /// default.
    fn derivation(
        &self,
        snapshot: &Snapshot,
        table: &str,
        column: &str,
        row: u32,
    ) -> Option<ExplainNode> {
        let _ = (snapshot, table, column, row);
        None
    }

    /// Builds a simulation: the world from `content` (or the loaded world) with
    /// the game's systems, handlers, commands and invariants, seeded with `seed`.
    ///
    /// For a loaded world this is where a game refuses one that `content` cannot
    /// run (it names something by a key the content no longer has): an error
    /// that is a [`SaveError`] is reported by `run --from-save` under that
    /// error's code.
    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError>;
}
