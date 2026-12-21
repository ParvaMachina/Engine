//! Saves written while the simulation runs: autosaves with rotation, the exit
//! save, and the background thread that writes them.
//!
//! # Autosave (AR-A)
//!
//! A host with an [`AutosaveConfig`] saves every `interval_ticks` ticks into a
//! directory, as numbered files: `autosave-000001.prvs`, `autosave-000002.prvs`,
//! and so on. The number is a counter that goes on from the highest one found in
//! the directory, not the tick, so it grows even when the player loads an older
//! game. After each successful write the oldest files are deleted until `keep`
//! remain; each file is written atomically ([`parva_save::write_atomic`]), so a
//! crash while writing leaves the previous ones as they were. A clean shutdown
//! writes `exit.prvs` ([`exit_save_path`]) beside them.
//!
//! The interval is counted in ticks, which is a day for a game whose calendar
//! ticks daily.
//!
//! # Background saves (BG-A)
//!
//! The simulation never waits for a file. At a tick boundary the host takes a
//! [`Snapshot`] (a pointer copy, the world is copy-on-write) together with the
//! idempotency marks of that tick, and a thread of its own encodes and writes
//! it while the simulation runs on. The file carries the tick and the hash of
//! the moment the snapshot was taken, whatever the simulation did since. One
//! save runs at a time: asking for another while one is in flight answers
//! [`PersistError::InProgress`] (an autosave that finds the thread busy simply
//! waits for the next frame).
//!
//! A save does not carry the commands that were accepted but have not reached
//! their tick boundary: they are not part of the world.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use parva_save::{SimResume, encode_snapshot, write_atomic};
use parva_sim::Snapshot;

use crate::fault::SaveStall;
use crate::persist::{PersistError, SaveContext};
use crate::session::panic_message;

/// Most outcomes kept for [`HostView::take_save_outcomes`](crate::HostView::take_save_outcomes);
/// the oldest are dropped.
pub(crate) const OUTCOME_LOG_CAPACITY: usize = 64;

const AUTOSAVE_PREFIX: &str = "autosave-";
const SAVE_SUFFIX: &str = ".prvs";

/// Settings of the autosave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutosaveConfig {
    /// Where the files go. Created when the autosave is switched on.
    pub directory: PathBuf,
    /// How many autosaves to keep (the newest); at least 1.
    pub keep: usize,
    /// Ticks between two autosaves; at least 1.
    pub interval_ticks: u64,
}

impl AutosaveConfig {
    /// Autosaves in `directory`, one every `interval_ticks` ticks, the newest `keep` kept.
    pub fn new(directory: impl Into<PathBuf>, keep: usize, interval_ticks: u64) -> AutosaveConfig {
        AutosaveConfig {
            directory: directory.into(),
            keep,
            interval_ticks,
        }
    }

    pub(crate) fn check(&self) -> Result<(), &'static str> {
        if self.keep == 0 {
            return Err("autosave keep must be at least 1");
        }
        if self.interval_ticks == 0 {
            return Err("autosave interval_ticks must be at least 1");
        }
        Ok(())
    }
}

/// The path of the file a clean shutdown writes into `directory`.
pub fn exit_save_path(directory: &Path) -> PathBuf {
    directory.join("exit.prvs")
}

/// The file name of autosave number `number`.
pub fn autosave_file_name(number: u64) -> String {
    format!("{AUTOSAVE_PREFIX}{number:06}{SAVE_SUFFIX}")
}

/// The number in an autosave file name; `None` for any other name.
pub fn autosave_number(file_name: &str) -> Option<u64> {
    let digits = file_name
        .strip_prefix(AUTOSAVE_PREFIX)?
        .strip_suffix(SAVE_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The autosaves in `directory`, oldest first. A directory that does not exist has none.
pub fn list_autosaves(directory: &Path) -> Vec<(u64, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut found: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = autosave_number(name.to_str()?)?;
            Some((number, entry.path()))
        })
        .collect();
    found.sort();
    found
}

/// Deletes the oldest autosaves of `directory` until `keep` remain.
fn rotate(directory: &Path, keep: usize) {
    let found = list_autosaves(directory);
    let excess = found.len().saturating_sub(keep);
    for (number, path) in found.into_iter().take(excess) {
        if let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!(number, %error, "could not delete an old autosave");
        }
    }
}

/// The running state of a host's autosave.
#[derive(Debug)]
pub(crate) struct AutosaveState {
    pub(crate) config: AutosaveConfig,
    /// Number the next autosave gets.
    pub(crate) next_number: u64,
    /// The tick at or after which the next autosave is due.
    pub(crate) next_tick: u64,
}

impl AutosaveState {
    /// Switches the autosave on: makes the directory and continues the numbering
    /// from what it already holds.
    pub(crate) fn start(config: AutosaveConfig, tick: u64) -> Result<AutosaveState, PersistError> {
        std::fs::create_dir_all(&config.directory).map_err(|source| {
            PersistError::io(
                format!("could not create `{}`", config.directory.display()),
                source,
            )
        })?;
        let next_number = list_autosaves(&config.directory)
            .last()
            .map_or(1, |(number, _)| number.saturating_add(1));
        let next_tick = tick.saturating_add(config.interval_ticks);
        Ok(AutosaveState {
            config,
            next_number,
            next_tick,
        })
    }
}

/// What kind of file a save is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    /// Asked for by hand.
    Manual,
    /// An autosave.
    Autosave,
    /// The save of a clean shutdown (`exit.prvs`).
    Exit,
}

/// What became of a background save.
#[derive(Debug)]
pub struct SaveOutcome {
    /// What kind of save it was.
    pub kind: SaveKind,
    /// The file.
    pub path: PathBuf,
    /// The tick of the state it holds.
    pub tick: u64,
    /// The world hash of that state.
    pub world_hash: u64,
    /// The size written, or why nothing was.
    pub result: Result<u64, PersistError>,
}

/// The finished saves nobody has taken yet.
pub(crate) type Outcomes = Arc<Mutex<VecDeque<SaveOutcome>>>;

pub(crate) fn push_outcome(outcomes: &Outcomes, outcome: SaveOutcome) {
    let mut log = outcomes.lock().unwrap_or_else(PoisonError::into_inner);
    while log.len() >= OUTCOME_LOG_CAPACITY {
        log.pop_front();
    }
    log.push_back(outcome);
}

/// A save to write: a snapshot, what a resumed run needs, and where it goes.
pub(crate) struct SaveJob {
    pub(crate) kind: SaveKind,
    pub(crate) snapshot: Snapshot,
    pub(crate) resume: SimResume,
    pub(crate) context: Arc<SaveContext>,
    pub(crate) path: PathBuf,
    /// Autosaves to keep in `path`'s directory after the write, when rotating.
    pub(crate) rotate_to: Option<usize>,
    pub(crate) stall: Option<SaveStall>,
}

impl SaveJob {
    /// Encodes the snapshot and writes it atomically. Returns the bytes written.
    pub(crate) fn write(&self) -> Result<u64, PersistError> {
        let options = match self.kind {
            SaveKind::Manual => self.context.manual_options(),
            SaveKind::Autosave | SaveKind::Exit => self.context.quick_options(),
        };
        let bytes = encode_snapshot(
            &self.snapshot,
            &self.resume,
            &self.context.identity,
            &self.context.registry,
            &options,
        )?;
        write_atomic(&self.path, &bytes)?;
        Ok(bytes.len() as u64)
    }
}

/// Resets the busy flag when the thread ends, however it ends.
struct BusyReset(Arc<AtomicBool>);

impl Drop for BusyReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The thread that writes saves, one at a time.
#[derive(Debug)]
pub(crate) struct BackgroundSaver {
    busy: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    outcomes: Outcomes,
}

impl BackgroundSaver {
    pub(crate) fn new(outcomes: Outcomes) -> BackgroundSaver {
        BackgroundSaver {
            busy: Arc::new(AtomicBool::new(false)),
            handle: None,
            outcomes,
        }
    }

    /// Whether a save is in flight.
    pub(crate) fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Starts `job` on a thread of its own.
    ///
    /// # Errors
    ///
    /// [`PersistError::InProgress`] when a save is already running;
    /// [`PersistError::Spawn`] when the thread cannot start.
    pub(crate) fn start(&mut self, job: SaveJob) -> Result<(), PersistError> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PersistError::InProgress);
        }
        // The thread of the previous job has cleared the flag; collect it.
        if let Some(finished) = self.handle.take() {
            let _ = finished.join();
        }
        let outcomes = Arc::clone(&self.outcomes);
        let reset = BusyReset(Arc::clone(&self.busy));
        let spawned = std::thread::Builder::new()
            .name("parva-save".to_owned())
            .spawn(move || {
                let _reset = reset;
                run_job(&job, &outcomes);
            });
        match spawned {
            Ok(handle) => {
                self.handle = Some(handle);
                Ok(())
            }
            // The closure, and the reset inside it, is dropped with the error.
            Err(source) => Err(PersistError::Spawn(source)),
        }
    }

    /// Waits for the save in flight, if any.
    pub(crate) fn wait(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_job(job: &SaveJob, outcomes: &Outcomes) {
    if let Some(stall) = &job.stall {
        stall.wait();
    }
    let result = catch_unwind(AssertUnwindSafe(|| job.write())).unwrap_or_else(|payload| {
        Err(PersistError::io(
            "the save thread panicked",
            std::io::Error::other(panic_message(payload.as_ref())),
        ))
    });
    match &result {
        Ok(bytes) => {
            tracing::info!(tick = job.snapshot.tick(), bytes, path = %job.path.display(), "saved");
            if let (Some(keep), Some(directory)) = (job.rotate_to, job.path.parent()) {
                rotate(directory, keep);
            }
        }
        Err(error) => {
            tracing::error!(path = %job.path.display(), %error, "a background save failed");
        }
    }
    push_outcome(
        outcomes,
        SaveOutcome {
            kind: job.kind,
            path: job.path.clone(),
            tick: job.snapshot.tick(),
            world_hash: job.snapshot.hash(),
            result,
        },
    );
}
