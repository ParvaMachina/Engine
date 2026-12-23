//! Save and load for the windowed client (ADR-018).
//!
//! The simulation lives on the host's thread, so a save stops the session, lends it the
//! simulation, and starts it again around the same state. A save needs a simulation with no
//! command waiting for its tick boundary; when the player gave an order while the game was
//! paused, the simulation is stepped one tick at a time until the order has been applied, and the
//! report says how many ticks that took. A load builds a new simulation around the restored world
//! and replaces the session's.
//!
//! The hash in the report is the world hash at the save's tick: it is what the HUD shows after a
//! save, and what it shows again after the file is loaded.

use std::path::Path;

use parva_app::HostHandle;
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_save::{
    Expect, Limits, SaveIdentity, SaveOptions, SimResume, encode_sim, load_save_file,
    write_save_file,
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

fn write_save(sim: &mut Sim, db: &ContentDb, path: &Path) -> Result<SaveReport, String> {
    let mut flushed = 0;
    while sim.pending_commands() > 0 {
        if flushed == MAX_FLUSH_TICKS {
            return Err("commands are still waiting; try again in a moment".to_owned());
        }
        sim.step()
            .map_err(|error| format!("the simulation failed while applying orders: {error}"))?;
        flushed += 1;
    }
    let registry = SandboxGame
        .content_registry(db)
        .map_err(|error| error.to_string())?;
    let bytes = encode_sim(sim, &identity(db), &registry, &SaveOptions::default())
        .map_err(|error| error.to_string())?;
    write_save_file(path, &bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(SaveReport {
        tick: sim.tick(),
        hash: sim.world().hash(),
        flushed_ticks: flushed,
    })
}

/// Saves the running game to `path`.
///
/// # Errors
///
/// The reason in words: the session could not be stopped or restarted, an order would not apply,
/// or the file could not be written. A failure after the session stopped still restarts it.
pub fn save_game(host: &mut HostHandle, db: &ContentDb, path: &Path) -> Result<SaveReport, String> {
    host.swap(|sim| write_save(sim, db, path))
        .map_err(|error| error.to_string())?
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
) -> Result<SaveReport, String> {
    let registry = SandboxGame
        .content_registry(db)
        .map_err(|error| error.to_string())?;
    let loaded = load_save_file(path, &registry, &expectation(db), &Limits::default())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let resume: SimResume = loaded.resume.clone();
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
    Ok(report)
}
