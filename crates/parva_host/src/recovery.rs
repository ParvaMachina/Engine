//! Failure isolation and the crash bundle.
//!
//! # Atomicity without a backup (TA-B)
//!
//! A tick that fails (an error or a panic) leaves the world half-applied. The
//! host keeps no copy of the world to go back to; instead it never lets the
//! half-applied state out: a frame that halted publishes nothing, a halted
//! simulation is never saved ([`PersistError::Halted`]), and recovery starts
//! from the last state that **was** published, a complete tick boundary, which
//! the host remembers (a [`Snapshot`] is a pointer copy, so remembering one is
//! free) together with the idempotency marks of that tick.
//!
//! # The crash bundle (CP-A)
//!
//! When a tick fails and the host has a [`RecoveryConfig`], it writes one
//! directory, `crash-<sequence>-t<tick>-<hash8>`, into the configured directory:
//!
//! | File | What it is |
//! |---|---|
//! | `recovery.prvs` | the last published state, as an ordinary save |
//! | `replay.prvr` | a replay from that save to the failed tick: the commands the simulation ran since, its tick hashes, and the failing tick as the last one to run (not for an injected fault) |
//! | `manifest.json` | build id, game, content and map fingerprints, seed, the failure (message, backtrace), the files |
//! | `metrics.json` | the host's metrics, among them the time of every system stage |
//! | `log-tail.json` | the last commands and tick hashes the simulation logged |
//!
//! Loading `recovery.prvs` into a simulation built from the same game and
//! content, and verifying `replay.prvr` on it, runs the same ticks and fails the
//! same way: the replay is the reproduction.
//!
//! A simulation with a bounded command log
//! ([`SimConfig::command_log_limit`](parva_sim::SimConfig::command_log_limit))
//! that dropped records gets a bundle **without** `replay.prvr`; the `replay`
//! entry of its manifest holds `refused` with the reason.
//!
//! A fault injected on purpose ([`Host::inject_fault`](crate::Host::inject_fault))
//! is raised in place of its tick, so there is nothing of the simulation to
//! reproduce: the replay of its bundle ends before that tick and verifies cleanly.
//!
//! The directory name carries no wall time (ADR-010): the sequence is the next
//! number after the highest one in the directory, `tick` is the tick that
//! failed and `hash8` the first 32 bits of the world hash of the recovery
//! save. The bundle is written under a `.tmp` name and renamed when complete,
//! so a name without `.tmp` is a whole bundle.
//!
//! A headless run has no published snapshot: [`write_headless_bundle`] takes the
//! start the run began from (a save, or a scenario the game can build again) and
//! the replay begins there.
//!
//! The `backtrace` of a panic is captured by a panic hook the host installs once
//! per process (it calls the hook that was there before) and arms only for the
//! thread and the span of a tick (`RecoveryConfig::capture_backtrace`).

use std::backtrace::Backtrace;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use parva_save::replay::ReplaySwap;
use parva_save::{
    Replay, ReplayStart, SaveError, SimResume, encode_replay, encode_snapshot, write_atomic,
};
use parva_sim::{CommandOutcome, Sim, Snapshot};

use crate::fault::FaultPlan;
use crate::headless::HeadlessError;
use crate::json::{self, Object};
use crate::metrics::{MetricsSnapshot, TimeStats};
use crate::persist::{PersistError, SaveContext};
use crate::session::HaltReason;

/// Version of the `manifest.json` layout.
pub const MANIFEST_FORMAT: u64 = 1;

/// Settings of the crash bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryConfig {
    /// Where bundles go. Created when the first one is written.
    pub directory: PathBuf,
    /// Identifies the build that crashed (the manifest says so).
    pub build_id: String,
    /// Whether to capture the backtrace of a panic (see the module docs).
    pub capture_backtrace: bool,
    /// How many of the last commands and tick hashes `log-tail.json` keeps.
    pub log_tail: usize,
}

impl RecoveryConfig {
    /// Bundles in `directory`, for build `build_id`, with the backtrace captured
    /// and the last 64 log entries kept.
    pub fn new(directory: impl Into<PathBuf>, build_id: impl Into<String>) -> RecoveryConfig {
        RecoveryConfig {
            directory: directory.into(),
            build_id: build_id.into(),
            capture_backtrace: true,
            log_tail: 64,
        }
    }
}

/// A bundle that was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashBundle {
    /// The bundle's directory.
    pub directory: PathBuf,
    /// Its number among the bundles of the directory.
    pub sequence: u64,
    /// The tick that failed.
    pub failed_tick: u64,
    /// The tick of the state `recovery.prvs` holds.
    pub recovery_tick: u64,
    /// Its world hash.
    pub recovery_hash: u64,
}

impl CrashBundle {
    /// Path of `recovery.prvs`.
    pub fn recovery_path(&self) -> PathBuf {
        self.directory.join(RECOVERY_FILE)
    }

    /// Path of `replay.prvr`. A simulation whose bounded command log had
    /// dropped records has no replay to write: the file is then not there, and
    /// the manifest says why.
    pub fn replay_path(&self) -> PathBuf {
        self.directory.join(REPLAY_FILE)
    }

    /// Path of `manifest.json`.
    pub fn manifest_path(&self) -> PathBuf {
        self.directory.join(MANIFEST_FILE)
    }
}

pub(crate) const RECOVERY_FILE: &str = "recovery.prvs";
pub(crate) const REPLAY_FILE: &str = "replay.prvr";
pub(crate) const MANIFEST_FILE: &str = "manifest.json";
pub(crate) const METRICS_FILE: &str = "metrics.json";
pub(crate) const LOG_TAIL_FILE: &str = "log-tail.json";
const BUNDLE_PREFIX: &str = "crash-";
const TEMP_SUFFIX: &str = ".tmp";
/// How many numbers a writer tries before it gives up on finding a free name.
const MAX_NAME_ATTEMPTS: u32 = 16;

/// The last complete tick boundary the host published.
#[derive(Clone, Debug)]
pub(crate) struct Boundary {
    pub(crate) snapshot: Snapshot,
    pub(crate) resume: SimResume,
}

impl Boundary {
    /// The state `sim` is in now; take it at a tick boundary.
    pub(crate) fn of(sim: &Sim, snapshot: Snapshot) -> Boundary {
        Boundary {
            snapshot,
            resume: SimResume::of(sim),
        }
    }
}

/// What failed.
struct Failure<'a> {
    kind: &'static str,
    tick: u64,
    message: &'a str,
    backtrace: Option<&'a str>,
}

impl<'a> Failure<'a> {
    /// The tick the replay ends at (exclusive). A failing tick is the last to
    /// run; an injected fault took the place of its tick, which therefore never
    /// ran and must not run in the replay either (it would derive commands the
    /// recording does not have).
    fn replay_end_tick(&self) -> u64 {
        let plan = if self.kind == "panic" {
            FaultPlan::panic_at(self.tick)
        } else {
            FaultPlan::error_at(self.tick)
        };
        if self.message == plan.message() {
            self.tick
        } else {
            self.tick.saturating_add(1)
        }
    }

    fn of(reason: &'a HaltReason, backtrace: Option<&'a str>) -> Failure<'a> {
        match reason {
            HaltReason::TickFailed { tick, message } => Failure {
                kind: "error",
                tick: *tick,
                message,
                backtrace,
            },
            HaltReason::Panicked { tick, message } => Failure {
                kind: "panic",
                tick: *tick,
                message,
                backtrace,
            },
        }
    }
}

/// Where the run the bundle describes started.
struct Start {
    /// The container the replay embeds, or the scenario to build.
    replay_start: ReplayStart,
    tick: u64,
    /// World hash at the start.
    hash: u64,
    /// Whether the start is also written out as `recovery.prvs`.
    write_recovery_file: bool,
    /// The source bundles of the contents the run swapped to, for the replay.
    contents: Vec<([u8; 32], Arc<[u8]>)>,
}

/// Writes the bundle of a failed tick of a running host: the recovery point is
/// the last published `boundary`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_host_bundle(
    config: &RecoveryConfig,
    context: &SaveContext,
    boundary: &Boundary,
    sim: &Sim,
    reason: &HaltReason,
    backtrace: Option<&str>,
    metrics: &MetricsSnapshot,
    contents: Vec<([u8; 32], Arc<[u8]>)>,
) -> Result<CrashBundle, PersistError> {
    let bytes = encode_snapshot(
        &boundary.snapshot,
        &boundary.resume,
        &context.identity,
        &context.registry,
        &context.quick_options(),
    )?;
    let start = Start {
        tick: boundary.snapshot.tick(),
        hash: boundary.snapshot.hash(),
        replay_start: ReplayStart::Save(bytes),
        write_recovery_file: true,
        contents,
    };
    write_bundle(
        config,
        context,
        sim,
        &start,
        &Failure::of(reason, backtrace),
        Some(metrics),
        "session",
    )
}

/// Writes the bundle of a headless run that failed.
///
/// A headless run publishes nothing, so the recovery point is where the run
/// began: `start` (a save, which is also written out as `recovery.prvs`, or a
/// scenario the game can build again) at `start_tick`, whose world hash was
/// `start_hash`. The replay runs from there to the failed tick. A run that
/// saved checkpoints (`--checkpoint-every`) passes the last one.
///
/// # Errors
///
/// [`PersistError`] when a file cannot be encoded or written.
pub fn write_headless_bundle(
    config: &RecoveryConfig,
    context: &SaveContext,
    sim: &Sim,
    start: ReplayStart,
    start_tick: u64,
    start_hash: u64,
    error: &HeadlessError,
) -> Result<CrashBundle, PersistError> {
    let (reason, backtrace) = match error {
        HeadlessError::Tick { tick, source } => (
            HaltReason::TickFailed {
                tick: *tick,
                message: source.to_string(),
            },
            None,
        ),
        HeadlessError::Panic { tick, message } => (
            HaltReason::Panicked {
                tick: *tick,
                message: message.clone(),
            },
            None::<&str>,
        ),
    };
    let write_recovery_file = matches!(start, ReplayStart::Save(_));
    let start = Start {
        replay_start: start,
        tick: start_tick,
        hash: start_hash,
        write_recovery_file,
        contents: Vec::new(),
    };
    write_bundle(
        config,
        context,
        sim,
        &start,
        &Failure::of(&reason, backtrace),
        None,
        "headless",
    )
}

/// Makes the content swaps of the replay start where the replay does.
///
/// The recovery point is a state that already carries the content of the last
/// swap before it, and a replay that ran from there would be rebuilt with the
/// game's own content. So the swaps up to the start collapse into one at the
/// start tick, to the content that was current then, and the swaps after it stay;
/// every content a swap names is embedded when the host kept its bundle, which is
/// what lets the replay of a crash run on another machine.
fn carry_swaps(replay: &mut Replay, start: &Start) {
    let before = replay.swaps.partition_point(|swap| swap.tick <= start.tick);
    if before > 0 {
        let current = replay.swaps[before - 1].fingerprint;
        replay.swaps.drain(..before);
        replay.swaps.insert(
            0,
            ReplaySwap {
                tick: start.tick,
                fingerprint: current,
            },
        );
    }
    for (fingerprint, bundle) in &start.contents {
        replay.embed_content(*fingerprint, bundle.to_vec());
    }
}

fn write_bundle(
    config: &RecoveryConfig,
    context: &SaveContext,
    sim: &Sim,
    start: &Start,
    failure: &Failure<'_>,
    metrics: Option<&MetricsSnapshot>,
    mode: &str,
) -> Result<CrashBundle, PersistError> {
    std::fs::create_dir_all(&config.directory).map_err(|source| {
        PersistError::io(
            format!("could not create `{}`", config.directory.display()),
            source,
        )
    })?;
    let claimed = claim_directory(
        &config.directory,
        next_sequence(&config.directory),
        failure.tick,
        start.hash,
    )?;
    let (sequence, final_dir, temp_dir) = (claimed.sequence, claimed.final_dir, claimed.temp_dir);

    let written = write_files(
        &temp_dir, config, context, sim, start, failure, metrics, mode,
    )
    .and_then(|()| {
        std::fs::rename(&temp_dir, &final_dir).map_err(|source| {
            PersistError::io(
                format!("could not move the bundle to `{}`", final_dir.display()),
                source,
            )
        })
    });
    if let Err(error) = written {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return Err(error);
    }
    tracing::error!(
        bundle = %final_dir.display(),
        failed_tick = failure.tick,
        recovery_tick = start.tick,
        "a crash bundle was written"
    );
    Ok(CrashBundle {
        directory: final_dir,
        sequence,
        failed_tick: failure.tick,
        recovery_tick: start.tick,
        recovery_hash: start.hash,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_files(
    directory: &Path,
    config: &RecoveryConfig,
    context: &SaveContext,
    sim: &Sim,
    start: &Start,
    failure: &Failure<'_>,
    metrics: Option<&MetricsSnapshot>,
    mode: &str,
) -> Result<(), PersistError> {
    let options = context.quick_options();
    let put = |file: &str, bytes: &[u8]| -> Result<(), PersistError> {
        write_atomic(&directory.join(file), bytes).map_err(PersistError::from)
    };

    // The replay: from the start to the failing tick (`Failure::replay_end_tick`).
    let mut replay = Replay::record(
        sim,
        context.identity.clone(),
        start.replay_start.clone(),
        start.tick,
        1,
    );
    replay.commands.retain(|command| command.tick >= start.tick);
    replay
        .derived
        .retain(|derived| derived.command.tick >= start.tick);
    replay.tick_hashes.retain(|(tick, _)| tick >= start.tick);
    carry_swaps(&mut replay, start);
    replay.end_tick = failure.replay_end_tick();
    // A bounded command log that dropped records is no recording of the run.
    // The bundle is worth keeping without a replay, and says why it has none.
    let replay_bytes = match encode_replay(&replay, &options) {
        Ok(bytes) => Ok(bytes),
        Err(error @ SaveError::IncompleteCommandLog { .. }) => {
            tracing::warn!(%error, "the crash bundle has no replay");
            Err(error.to_string())
        }
        Err(error) => return Err(error.into()),
    };

    if start.write_recovery_file
        && let ReplayStart::Save(bytes) = &start.replay_start
    {
        put(RECOVERY_FILE, bytes)?;
    }
    if let Ok(bytes) = &replay_bytes {
        put(REPLAY_FILE, bytes)?;
    }
    put(METRICS_FILE, metrics_json(metrics).as_bytes())?;
    put(
        LOG_TAIL_FILE,
        log_tail_json(sim, config.log_tail).as_bytes(),
    )?;

    let identity = &context.identity;
    let (start_kind, scenario) = match &start.replay_start {
        ReplayStart::Save(_) => ("save", None),
        ReplayStart::Scenario { id } => ("scenario", Some(id.as_str())),
    };
    let mut files = Vec::new();
    if replay_bytes.is_ok() {
        files.push(json::string(REPLAY_FILE));
    }
    if start.write_recovery_file {
        files.insert(0, json::string(RECOVERY_FILE));
    }
    files.extend([
        json::string(METRICS_FILE),
        json::string(LOG_TAIL_FILE),
        json::string(MANIFEST_FILE),
    ]);
    let replay_entry = match &replay_bytes {
        Ok(_) => Object::new()
            .num("start_tick", replay.start_tick)
            .num("end_tick", replay.end_tick)
            .num("commands", replay.commands.len() as u64)
            .num("derived_commands", replay.derived.len() as u64)
            .num("tick_hashes", replay.tick_hashes.len() as u64),
        Err(refused) => Object::new().str("refused", refused),
    };
    let manifest = Object::new()
        .num("format", MANIFEST_FORMAT)
        .str("build_id", &config.build_id)
        .str("mode", mode)
        .str("game_id", &identity.game_id)
        .str("game_version", &identity.game_version)
        .str(
            "content_fingerprint",
            &json::hex(&identity.content_fingerprint),
        )
        .str("map_fingerprint", &json::hex(&identity.map_fingerprint))
        .num("seed", sim.config().seed)
        .raw(
            "failure",
            Object::new()
                .str("kind", failure.kind)
                .num("tick", failure.tick)
                .str("message", failure.message)
                .opt_str("backtrace", failure.backtrace)
                .render(1),
        )
        .raw(
            "recovery",
            Object::new()
                .num("tick", start.tick)
                .hex64("world_hash", start.hash)
                .str("start", start_kind)
                .opt_str("scenario", scenario)
                .render(1),
        )
        .raw("replay", replay_entry.render(1))
        .raw("files", json::array(&files, 1))
        .render(0);
    put(MANIFEST_FILE, format!("{manifest}\n").as_bytes())
}

/// A bundle's place in the directory: the number it got and the two names it
/// is known by, `temp_dir` while it is written and `final_dir` once it is whole.
#[derive(Debug)]
struct Claimed {
    sequence: u64,
    final_dir: PathBuf,
    temp_dir: PathBuf,
}

/// Makes the `.tmp` directory of a bundle, starting at number `first`.
///
/// Another writer may pick the same number at the same moment (two processes
/// sharing a directory, failing alike). A `.tmp` directory that exists is
/// theirs and is left alone, and so is a finished bundle of that name; this
/// writer takes the next number, up to [`MAX_NAME_ATTEMPTS`] times.
fn claim_directory(
    directory: &Path,
    first: u64,
    failed_tick: u64,
    hash: u64,
) -> Result<Claimed, PersistError> {
    let mut sequence = first;
    let mut attempts = 0u32;
    loop {
        let name = format!(
            "{BUNDLE_PREFIX}{sequence:06}-t{failed_tick}-{:08x}",
            hash >> 32
        );
        let final_dir = directory.join(&name);
        let temp_dir = directory.join(format!("{name}{TEMP_SUFFIX}"));
        if !final_dir.exists() {
            match std::fs::create_dir(&temp_dir) {
                Ok(()) => {
                    return Ok(Claimed {
                        sequence,
                        final_dir,
                        temp_dir,
                    });
                }
                // Taken: fall through to the next number.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(PersistError::io(
                        format!("could not create `{}`", temp_dir.display()),
                        source,
                    ));
                }
            }
        }
        if attempts >= MAX_NAME_ATTEMPTS {
            return Err(PersistError::io(
                format!("no free bundle name after {} tries", attempts + 1),
                std::io::Error::from(std::io::ErrorKind::AlreadyExists),
            ));
        }
        attempts += 1;
        sequence = sequence.saturating_add(1);
    }
}

/// The number after the highest bundle number in `directory` (counting
/// unfinished `.tmp` ones, so a name is never reused).
fn next_sequence(directory: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 1;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let rest = name.to_str()?.strip_prefix(BUNDLE_PREFIX)?;
            let (digits, _) = rest.split_once('-')?;
            digits.parse::<u64>().ok()
        })
        .max()
        .map_or(1, |highest| highest.saturating_add(1))
}

fn time_stats_json(stats: &TimeStats) -> String {
    Object::new()
        .num("count", stats.count)
        .num("p50_ns", stats.p50_ns)
        .num("p99_ns", stats.p99_ns)
        .num("max_ns", stats.max_ns)
        .num("mean_ns", stats.mean_ns)
        .num("last_ns", stats.last_ns)
        .render(2)
}

fn metrics_json(metrics: Option<&MetricsSnapshot>) -> String {
    let Some(metrics) = metrics else {
        return format!("{}\n", Object::new().raw("available", "false").render(0));
    };
    let systems: Vec<String> = metrics
        .systems
        .iter()
        .map(|system| {
            Object::new()
                .num("system", u64::from(system.system))
                .str("name", system.name)
                .str("stage", &format!("{:?}", system.stage))
                .raw("time", time_stats_json(&system.time))
                .render(2)
        })
        .collect();
    let body = Object::new()
        .raw("available", "true")
        .num("ticks", metrics.ticks)
        .raw("tick_time", time_stats_json(&metrics.tick_time))
        .num("commands_applied", metrics.commands_applied)
        .num("commands_rejected", metrics.commands_rejected)
        .num("events_run", metrics.events_run)
        .num("effects_applied", metrics.effects_applied)
        .num("queue_depth", u64::from(metrics.queue_depth))
        .num("queue_peak_depth", u64::from(metrics.queue_peak_depth))
        .num("submissions_refused", metrics.submissions_refused)
        .num("frames", metrics.frames)
        .num("frames_over_budget", metrics.frames_over_budget)
        .num("ticks_dropped", metrics.ticks_dropped)
        .raw("systems", json::array(&systems, 1))
        .render(0);
    format!("{body}\n")
}

fn log_tail_json(sim: &Sim, keep: usize) -> String {
    let records = sim.command_log().records();
    let commands: Vec<String> = records[records.len().saturating_sub(keep)..]
        .iter()
        .map(|record| {
            let outcome = match &record.outcome {
                CommandOutcome::Applied => "applied".to_owned(),
                CommandOutcome::Rejected { key } => format!("rejected: {key}"),
            };
            Object::new()
                .num("tick", record.tick)
                .num("issuer", u64::from(record.issuer.0))
                .num("seq", record.seq)
                .str("kind", &record.kind)
                .str("outcome", &outcome)
                .render(2)
        })
        .collect();
    let entries = sim.hash_log().entries();
    let hashes: Vec<String> = entries[entries.len().saturating_sub(keep)..]
        .iter()
        .map(|entry| {
            Object::new()
                .num("tick", entry.tick)
                .hex64("hash", entry.hash)
                .render(2)
        })
        .collect();
    let body = Object::new()
        .raw("commands", json::array(&commands, 1))
        .raw("tick_hashes", json::array(&hashes, 1))
        .render(0);
    format!("{body}\n")
}

// --- the backtrace of a panic ---------------------------------------------------

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static CAPTURED: RefCell<Option<String>> = const { RefCell::new(None) };
}

static HOOK: Once = Once::new();

/// Arms the capture for the calling thread: a panic from here to
/// [`take_backtrace`] leaves its backtrace behind.
pub(crate) fn arm_backtrace() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let armed = ARMED.try_with(Cell::get).unwrap_or(false);
            if armed {
                let text = Backtrace::force_capture().to_string();
                let _ = CAPTURED.try_with(|slot| *slot.borrow_mut() = Some(text));
            }
            previous(info);
        }));
    });
    let _ = CAPTURED.try_with(|slot| *slot.borrow_mut() = None);
    ARMED.with(|armed| armed.set(true));
}

/// Disarms the capture and returns what a panic left behind.
pub(crate) fn take_backtrace() -> Option<String> {
    ARMED.with(|armed| armed.set(false));
    CAPTURED.try_with(|slot| slot.borrow_mut().take()).ok()?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory of its own, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path = std::env::temp_dir()
                .join(format!("parva-host-claim-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn taken_tmp(directory: &Path, sequence: u64) -> PathBuf {
        let path = directory.join(format!("crash-{sequence:06}-t5-0000abcd.tmp"));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("half.prvs"), b"theirs").unwrap();
        path
    }

    #[test]
    fn a_name_another_writer_holds_is_skipped_and_what_they_wrote_stays() {
        let scratch = Scratch::new("skip");
        // Two writers computed number 5 together; the other one got there first,
        // and a third has already finished 6.
        let theirs = taken_tmp(&scratch.0, 5);
        std::fs::create_dir(scratch.0.join("crash-000006-t5-0000abcd")).unwrap();

        let claimed = claim_directory(&scratch.0, 5, 5, 0xabcd << 32).unwrap();
        assert_eq!(claimed.sequence, 7);
        assert!(claimed.temp_dir.is_dir());
        assert_eq!(std::fs::read(theirs.join("half.prvs")).unwrap(), b"theirs");
        assert!(!claimed.final_dir.exists(), "not final until it is whole");
    }

    #[test]
    fn a_free_name_is_taken_as_it_is() {
        let scratch = Scratch::new("free");
        let claimed = claim_directory(&scratch.0, 1, 9, 0x1234_5678 << 32).unwrap();
        assert_eq!(claimed.sequence, 1);
        assert_eq!(
            claimed.final_dir.file_name().unwrap().to_str().unwrap(),
            "crash-000001-t9-12345678"
        );
    }

    #[test]
    fn the_search_for_a_free_name_gives_up() {
        let scratch = Scratch::new("exhausted");
        for sequence in 1..=u64::from(MAX_NAME_ATTEMPTS) + 1 {
            taken_tmp(&scratch.0, sequence);
        }
        let error = claim_directory(&scratch.0, 1, 5, 0xabcd << 32).unwrap_err();
        assert!(matches!(error, PersistError::Io { .. }), "{error}");
    }
}
