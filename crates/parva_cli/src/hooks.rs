//! The game as the commands see it: every callback guarded, the newer hooks too.
//!
//! [`Guarded`] runs the callbacks the commands have always used under the panic
//! guard of [`crate::guard`]. A hook added to [`Game`] after it has to be
//! forwarded there as well, or the commands would see the trait's default
//! instead of the game's own. [`Hooked`] carries those newer hooks, so the guard
//! module stays as it is: everything else is [`Guarded`]'s. A panic in
//! `bind_content` is caught by its one caller (`GameSwaps`), which reports it as
//! `game.panicked`.

use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{ContentSwap, Sim};

use crate::game::{BoxError, ContentLayer, Game, SetupFinding, SimStart};
use crate::guard::Guarded;

/// A game whose callbacks are all guarded.
pub(crate) struct Hooked<'a> {
    guarded: &'a Guarded<'a>,
    raw: &'a dyn Game,
}

impl<'a> Hooked<'a> {
    /// `guarded` is `raw` under the panic guard.
    pub(crate) fn new(guarded: &'a Guarded<'a>, raw: &'a dyn Game) -> Hooked<'a> {
        Hooked { guarded, raw }
    }
}

impl Game for Hooked<'_> {
    fn id(&self) -> &str {
        self.guarded.id()
    }

    fn version(&self) -> &str {
        self.guarded.version()
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        self.guarded.content_compiler()
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        self.guarded.default_content_layers()
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        self.guarded.table_registry()
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        self.guarded.map_fingerprint()
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        self.guarded.check_setup(content)
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        // Not guarded here: the one caller, `GameSwaps`, catches a panic itself,
        // because it must report `game.panicked` and not a swap that failed.
        self.raw.bind_content(content)
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        self.guarded.build_sim(content, seed, start)
    }
}
