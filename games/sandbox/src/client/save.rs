//! Save and load for the windowed client (ADR-018).
//!
//! The simulation lives on the host's thread, so a save stops the session, lends it the
//! simulation, and starts it again around the same state. A save needs a simulation with no
//! command waiting for its tick boundary; when the player gave an order while the game was
//! paused, the simulation is stepped one tick at a time until the order has been applied, and the
//! report says how many ticks that took.
//!
//! One order is not the player's: the client itself says who plays when a world does not
//! ([`OwnOrder`]). While that is all that waits, the world is saved as it stands, without a day
//! passing; the order stays queued in the running game, and a game loaded from the file is given
//! it again. A load builds a new simulation around the restored world
//! and replaces the session's.
//!
//! The hash in the report is the world hash at the save's tick: it is what the HUD shows after a
//! save, and what it shows again after the file is loaded.

use std::path::Path;

use parva_app::HostHandle;
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_l10n::{Arg, MessageRef};
use parva_save::{
    Expect, Limits, ManifestEntry, SaveIdentity, SaveOptions, SimResume, encode_sim,
    encode_snapshot, load_save_file, write_save_file,
};
use parva_sim::Sim;

use super::commands::CommandPort;
use crate::SandboxGame;

/// Ticks a save will step to apply waiting commands before it gives up.
const MAX_FLUSH_TICKS: u32 = 8;

/// What a save or a load did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveReport {
    /// The tick of the saved state.
    pub tick: u64,
    /// The world hash of the saved state.
    pub hash: u64,
    /// Ticks stepped to apply waiting commands (a save only).
    pub flushed_ticks: u32,
}

/// The order the client gave on its own to say which country the player plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnOrder {
    /// The tick it was given at.
    pub tick: u64,
    /// Its sequence number.
    pub seq: u64,
}

impl OwnOrder {
    /// Whether this order is all that waits in `sim`: no tick ran since it was given, `port`
    /// handed out no number after it, and one command waits.
    fn is_all_that_waits(self, sim: &Sim, port: &CommandPort) -> bool {
        sim.pending_commands() == 1 && sim.tick() == self.tick && port.last_seq() == self.seq
    }
}

/// What a load changed to bring a save made with other content up to date.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentChanges {
    /// How many changes were made.
    pub changes: usize,
    /// The options that no longer exist and were forgotten from past events, as
    /// `definition/option`.
    pub forgotten: Vec<String>,
}

/// What a load did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadOutcome {
    /// The loaded state.
    pub report: SaveReport,
    /// What was changed, when the save was not made with this content.
    pub changes: Option<ContentChanges>,
}

fn identity(db: &ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    }
}

fn expectation(db: &ContentDb) -> Expect {
    Expect {
        game_id: Some(SandboxGame.id().to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    }
}

/// Why a game was not saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// Orders were still waiting after every tick the save may take.
    Busy,
    /// The simulation failed while applying the waiting orders.
    Orders(String),
    /// What the engine or the file system said.
    Other(String),
}

impl SaveError {
    /// The reason as a message argument, in the player's language where the client words it.
    pub fn reason(&self) -> Arg {
        match self {
            SaveError::Busy => Arg::Key(MessageRef::new("save-failed-busy")),
            SaveError::Orders(error) => Arg::Key(
                MessageRef::new("save-failed-orders").with("error", Arg::Text(error.clone())),
            ),
            SaveError::Other(why) => Arg::Text(why.clone()),
        }
    }
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Busy => f.write_str("commands are still waiting"),
            SaveError::Orders(error) => {
                write!(f, "the simulation failed while applying orders: {error}")
            }
            SaveError::Other(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SaveError {}

fn write_save(
    sim: &mut Sim,
    db: &ContentDb,
    path: &Path,
    own_order_only: bool,
) -> Result<SaveReport, SaveError> {
    let mut flushed = 0;
    while !own_order_only && sim.pending_commands() > 0 {
        if flushed == MAX_FLUSH_TICKS {
            return Err(SaveError::Busy);
        }
        sim.step()
            .map_err(|error| SaveError::Orders(error.to_string()))?;
        flushed += 1;
    }
    let registry = SandboxGame
        .content_registry(db)
        .map_err(|error| SaveError::Other(error.to_string()))?;
    let options = SaveOptions::default();
    let bytes = if own_order_only {
        // The waiting order is no part of the world, and the load gives it again.
        encode_snapshot(
            &sim.snapshot(),
            &SimResume::of(sim),
            &identity(db),
            &registry,
            &options,
        )
    } else {
        encode_sim(sim, &identity(db), &registry, &options)
    }
    .map_err(|error| SaveError::Other(error.to_string()))?;
    write_save_file(path, &bytes)
        .map_err(|error| SaveError::Other(format!("{}: {error}", path.display())))?;
    Ok(SaveReport {
        tick: sim.tick(),
        hash: sim.world().hash(),
        flushed_ticks: flushed,
    })
}

/// Saves the running game to `path`. `own` is the client's own order when it may still wait, with
/// the port it was numbered by.
///
/// # Errors
///
/// The session could not be stopped or restarted, an order would not apply, or the file could
/// not be written. A failure after the session stopped still restarts it.
pub fn save_game(
    host: &mut HostHandle,
    db: &ContentDb,
    path: &Path,
    own: Option<(OwnOrder, &CommandPort)>,
) -> Result<SaveReport, SaveError> {
    host.swap(|sim| {
        let own_order_only = own.is_some_and(|(order, port)| order.is_all_that_waits(sim, port));
        write_save(sim, db, path, own_order_only)
    })
    .map_err(|error| SaveError::Other(error.to_string()))?
}

/// Loads the game saved at `path` and starts it in place of the running one.
///
/// # Errors
///
/// The reason in words: the file is unreadable, damaged, from another map, or refers to content
/// this content no longer has; the running game is left alone in every one of those cases. A save
/// of other content that only reorders or adds definitions loads.
pub fn load_game(
    host: &mut HostHandle,
    db: &ContentDb,
    port: &CommandPort,
    path: &Path,
) -> Result<LoadOutcome, String> {
    let registry = SandboxGame
        .content_registry(db)
        .map_err(|error| error.to_string())?;
    let loaded = load_save_file(path, &registry, &expectation(db), &Limits::default())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let resume: SimResume = loaded.resume.clone();
    let changes = loaded.migration.as_ref().map(|migration| ContentChanges {
        changes: migration.manifest.len(),
        forgotten: migration
            .manifest
            .iter()
            .filter_map(|entry| match entry {
                ManifestEntry::OptionsForgotten { options, .. } => Some(options.clone()),
                _ => None,
            })
            .flatten()
            .collect(),
    });
    let mut sim = SandboxGame
        .build_sim(
            db,
            resume.seed,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .map_err(|error| error.to_string())?;
    resume.apply_to(&mut sim);
    let report = SaveReport {
        tick: sim.tick(),
        hash: sim.world().hash(),
        flushed_ticks: 0,
    };
    for (_, seq) in &resume.applied_seqs {
        port.raise_above(*seq);
    }
    host.replace(sim).map_err(|error| error.to_string())?;
    Ok(LoadOutcome { report, changes })
}
