//! `lab run`: the seeds of an experiment on a pool of threads, resumable.
//!
//! Every seed is a simulation of its own, built and stepped by one worker, so
//! the number of workers changes nothing a row holds. A row is appended to
//! `runs.jsonl` as soon as its seed ends; a run that is stopped, killed or out
//! of its time budget is continued by the same command, which plays only the
//! seeds that have no row.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use parva_content::ContentDb;
use parva_det::StableHasher;
use parva_host::metrics::Stopwatch;
use parva_sim::{CommandOutcome, CommandSource, Sim};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::experiment::{Document, Seeds};
use super::sample::Sampler;
use super::{
    DERIVED_FILES, FORMAT, FORMAT_FAMILY, MANIFEST_FILE, Manifest, RUNS_FILE, Row, RowError,
    TIMING_FILE, Tally, mismatch, read_rows, refused,
};
use crate::cmd::run::{tick_code, ticks_for_years};
use crate::cmd::{ContentArgs, ContentInfo, hash, hex32, load_content, write_file};
use crate::codes;
use crate::game::{DEFAULT_SCENARIO, Game, SimStart};
use crate::guard::{catch_sim, quietly};
use crate::output::CliError;

/// Commands the log of a lab simulation keeps. The lab counts them after every
/// tick, so the log only has to hold those of one tick.
const COMMAND_LOG_LIMIT: u32 = 1 << 16;
/// The stack of a worker: what a main thread usually has, so that a game that
/// runs under `run` runs here.
const WORKER_STACK: usize = 8 << 20;
/// The largest `manifest.json` or `timing.json` that is read.
const MAX_JSON_BYTES: u64 = 16 << 20;

/// What `lab run` is asked for.
pub(crate) struct Options<'a> {
    /// The experiment file.
    pub(crate) experiment: &'a Path,
    /// The output directory.
    pub(crate) out: &'a Path,
    /// The content layers.
    pub(crate) content: &'a ContentArgs,
    /// Worker threads.
    pub(crate) jobs: u32,
    /// After this long no further seed is started.
    pub(crate) max_seconds: Option<u64>,
    /// Discard what the directory holds.
    pub(crate) force: bool,
}

/// What `lab run` did.
pub(crate) struct Outcome {
    /// The content the runs used.
    pub(crate) content: ContentInfo,
    /// The experiment's name.
    pub(crate) name: String,
    /// Seeds of the experiment.
    pub(crate) total: u64,
    /// Seeds that have a row.
    pub(crate) done: u64,
    /// Seeds this invocation played.
    pub(crate) ran: u64,
    /// Every failed seed of the directory, in seed order.
    pub(crate) failures: Vec<(u64, RowError)>,
    /// Time this invocation took.
    pub(crate) wall_ms: u64,
}

/// How long the seeds of a directory took, over all invocations.
#[derive(Default, Serialize, Deserialize)]
struct Timing {
    wall_ms: u64,
    seeds: Vec<SeedTime>,
}

#[derive(Serialize, Deserialize)]
struct SeedTime {
    seed: u64,
    ms: u64,
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn write_failed(path: &Path, error: &std::io::Error) -> CliError {
    CliError::new(codes::IO_WRITE, format!("{}: {error}", path.display()))
}

/// The hash of the running executable.
fn build_id() -> Result<String, CliError> {
    static ID: OnceLock<u64> = OnceLock::new();
    if let Some(id) = ID.get() {
        return Ok(hash(*id));
    }
    let failed = |error: std::io::Error| {
        CliError::new(
            codes::IO_READ,
            format!("the executable, whose hash identifies the build, cannot be read: {error}"),
        )
    };
    let path = std::env::current_exe().map_err(failed)?;
    let mut file = File::open(path).map_err(failed)?;
    let mut hasher = StableHasher::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut buffer).map_err(failed)? {
            0 => break,
            read => hasher.write(&buffer[..read]),
        }
    }
    let id = hasher.finish();
    Ok(hash(*ID.get_or_init(|| id)))
}

/// What every worker reads.
struct Plan<'a> {
    game: &'a dyn Game,
    db: &'a ContentDb,
    sampler: Sampler,
    /// The tick of every sample, in order; the last is the end of a run.
    sample_ticks: Vec<u64>,
}

/// A row in the making.
struct Recorder {
    row: Row,
    /// Records of the command history that have been counted.
    counted: u64,
}

impl Recorder {
    fn new(seed: u64, sampler: &Sampler) -> Recorder {
        Recorder {
            row: Row {
                seed,
                ticks: 0,
                final_hash: None,
                events_run: 0,
                commands: BTreeMap::new(),
                series: sampler
                    .ids()
                    .map(|id| (id.to_owned(), Vec::new()))
                    .collect(),
                saturated: Vec::new(),
                error: None,
            },
            counted: 0,
        }
    }

    /// Counts the commands the last tick added to the log.
    fn count_commands(&mut self, sim: &Sim) -> Result<(), CliError> {
        let log = sim.command_log();
        let records = log.records();
        let total = log.dropped() + records.len() as u64;
        let first = usize::try_from(total - self.counted)
            .ok()
            .and_then(|new| records.len().checked_sub(new))
            .ok_or_else(|| {
                CliError::new(
                    codes::SIM_FAILED,
                    format!(
                        "one tick ran more than {COMMAND_LOG_LIMIT} commands, too many to count"
                    ),
                )
            })?;
        for (index, record) in records.iter().enumerate().skip(first) {
            if log.source(index) == Some(CommandSource::Engine) {
                continue;
            }
            let tally: &mut Tally = self.row.commands.entry(record.kind.clone()).or_default();
            match record.outcome {
                CommandOutcome::Applied => tally.applied += 1,
                CommandOutcome::Rejected { .. } => tally.rejected += 1,
            }
        }
        self.counted = total;
        Ok(())
    }

    fn sample(&mut self, sampler: &Sampler, sim: &Sim) {
        for sample in sampler.sample(sim) {
            if let Some(series) = self.row.series.get_mut(sample.id) {
                series.push(sample.value.map(|value| value.to_string()));
            }
            if sample.saturated && !self.row.saturated.iter().any(|id| id == sample.id) {
                self.row.saturated.push(sample.id.to_owned());
            }
        }
    }
}

impl Plan<'_> {
    fn build(&self, seed: u64) -> Result<Sim, CliError> {
        let start = SimStart::New {
            scenario: DEFAULT_SCENARIO,
        };
        self.game.build_sim(self.db, seed, start).map_err(|error| {
            CliError::new(
                codes::GAME_SETUP,
                format!("building the simulation: {error}"),
            )
        })
    }

    /// Plays one seed into `recorder`.
    fn play(&self, recorder: &mut Recorder) -> Result<(), CliError> {
        let mut sim = self.build(recorder.row.seed)?;
        sim.set_command_log_limit(Some(COMMAND_LOG_LIMIT));
        for &target in &self.sample_ticks {
            catch_sim(&mut sim, |sim| {
                while sim.tick() < target {
                    let report = sim.step().map_err(|error| {
                        CliError::new(tick_code(&error), error.to_string()).with_details(
                            serde_json::json!({ "tick": sim.tick(), "kind": "tick_error" }),
                        )
                    })?;
                    recorder.row.ticks += 1;
                    recorder.row.events_run += u64::from(report.events_run);
                    recorder.count_commands(sim)?;
                }
                Ok::<(), CliError>(())
            })??;
            recorder.sample(&self.sampler, &sim);
        }
        recorder.row.final_hash = Some(hash(sim.world().hash()));
        Ok(())
    }

    /// The row of `seed`. A run that fails is a row too: the other seeds go on.
    fn row(&self, seed: u64) -> Row {
        let mut recorder = Recorder::new(seed, &self.sampler);
        let failure = match quietly(|| self.play(&mut recorder)) {
            Ok(Ok(())) => None,
            Ok(Err(error)) | Err(error) => Some(error),
        };
        recorder.row.error = failure.map(|error| RowError {
            tick: recorder.row.ticks,
            code: error.code.code.to_owned(),
            message: error.message,
        });
        recorder.row
    }
}

/// The bytes of `path`, at most [`MAX_JSON_BYTES`] and one; `None` when there is no file.
fn read_small(path: &Path) -> Result<Option<Vec<u8>>, CliError> {
    let failed = |error: std::io::Error| {
        CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    Ok(Some(bytes))
}

fn remove(path: &Path) -> Result<(), CliError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(write_failed(path, &error))
        }
        _ => Ok(()),
    }
}

/// The names of the laboratory's files that `directory` has. Anything but a
/// plain file under one of them is refused: reading or writing through a link
/// would reach a file of someone else.
fn lab_files(directory: &Path) -> Result<Vec<&'static str>, CliError> {
    let names = [MANIFEST_FILE, TIMING_FILE, RUNS_FILE]
        .into_iter()
        .chain(DERIVED_FILES);
    let mut present = Vec::new();
    for name in names {
        let path = directory.join(name);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => present.push(name),
            Ok(_) => {
                return Err(refused(
                    directory,
                    &format!("its `{name}` is no plain file"),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(CliError::new(
                    codes::IO_READ,
                    format!("{}: {error}", path.display()),
                ));
            }
        }
    }
    Ok(present)
}

/// The manifest `directory` holds, `None` when there is none. One that is not
/// the laboratory's is an error: the directory then belongs to something else,
/// and nothing in it may be touched.
fn held_manifest(directory: &Path) -> Result<Option<Value>, CliError> {
    let bytes = match read_small(&directory.join(MANIFEST_FILE)) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error) => {
            return Err(refused(
                directory,
                &format!("its `{MANIFEST_FILE}` cannot be read ({})", error.message),
            ));
        }
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|held| {
            held["format"]
                .as_str()
                .is_some_and(|format| format.starts_with(FORMAT_FAMILY))
        })
        .map(Some)
        .ok_or_else(|| {
            refused(
                directory,
                &format!("its `{MANIFEST_FILE}` is not one of the laboratory"),
            )
        })
}

/// The names of the manifest's entries that decide what the rows are and that
/// differ. The expectations decide nothing: `lab run` records them and does not
/// evaluate them.
fn differences(held: &Value, wanted: &Value) -> Vec<String> {
    let of_runs = |manifest: &Value| {
        let mut entries = manifest.as_object().cloned().unwrap_or_default();
        if let Some(experiment) = entries.get_mut("experiment").and_then(Value::as_object_mut) {
            experiment.remove("expect");
        }
        entries
    };
    let (held, wanted) = (of_runs(held), of_runs(wanted));
    held.keys()
        .chain(wanted.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| held.get(*key) != wanted.get(*key))
        .cloned()
        .collect()
}

fn discard(directory: &Path, names: &[&str]) -> Result<(), CliError> {
    names
        .iter()
        .try_for_each(|name| remove(&directory.join(name)))
}

/// Makes `directory` the place of the runs of `manifest` and returns the rows it
/// holds already.
///
/// The manifest is the first file of a directory and is only ever replaced, so
/// a call that is killed at any point leaves a directory that is still known to
/// be the laboratory's.
fn open_output(
    directory: &Path,
    manifest: &Manifest,
    force: bool,
) -> Result<BTreeMap<u64, (Row, String)>, CliError> {
    fs::create_dir_all(directory).map_err(|error| write_failed(directory, &error))?;
    let internal = |error: serde_json::Error| CliError::new(codes::INTERNAL, error.to_string());
    let manifest_path = directory.join(MANIFEST_FILE);
    let mut bytes = serde_json::to_vec_pretty(manifest).map_err(internal)?;
    bytes.push(b'\n');

    let present = lab_files(directory)?;
    let Some(held) = held_manifest(directory)? else {
        if let Some(name) = present.first() {
            return Err(refused(
                directory,
                &format!("it has `{name}` but no `{MANIFEST_FILE}`"),
            ));
        }
        write_file(&manifest_path, &bytes)?;
        return Ok(BTreeMap::new());
    };
    if force {
        discard(directory, &DERIVED_FILES)?;
        discard(directory, &[TIMING_FILE, RUNS_FILE])?;
        write_file(&manifest_path, &bytes)?;
        return Ok(BTreeMap::new());
    }
    let wanted = serde_json::to_value(manifest).map_err(internal)?;
    let different = differences(&held, &wanted);
    if !different.is_empty() {
        return Err(mismatch(
            directory,
            &format!(
                "it holds the runs of something else (different: {})",
                different.join(", ")
            ),
        ));
    }
    let rows = read_rows(directory, manifest)?;
    if held != wanted {
        // Only the expectations changed. What was made from the rows was
        // judged by the old ones.
        discard(directory, &DERIVED_FILES)?;
        write_file(&manifest_path, &bytes)?;
    }
    Ok(rows)
}

fn joined<'a>(lines: impl Iterator<Item = &'a String>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    bytes
}

/// What is kept of a seed that was played.
struct Finished {
    seed: u64,
    /// Its line of `runs.jsonl`.
    line: String,
    error: Option<RowError>,
    ms: u64,
}

/// What rows are appended to: something that can be cut back.
trait Cut: Write {
    fn cut(&mut self, length: u64) -> std::io::Result<()>;
}

impl Cut for File {
    fn cut(&mut self, length: u64) -> std::io::Result<()> {
        self.set_len(length)
    }
}

/// Appends whole lines. After a write that failed nothing more is appended and
/// what it left is cut off: a half line that another line follows would be no
/// run, and the directory could not be resumed.
struct Appender<F> {
    file: F,
    /// Bytes of the whole lines in the file.
    length: u64,
    broken: bool,
}

impl<F: Cut> Appender<F> {
    fn new(file: F, length: u64) -> Appender<F> {
        Appender {
            file,
            length,
            broken: false,
        }
    }

    /// Appends `line`, which ends in a newline. `false` when an earlier write
    /// failed and the line was not written.
    fn append(&mut self, line: &[u8]) -> std::io::Result<bool> {
        if self.broken {
            return Ok(false);
        }
        match self.file.write_all(line).and_then(|()| self.file.flush()) {
            Ok(()) => {
                self.length += line.len() as u64;
                Ok(true)
            }
            Err(error) => {
                self.broken = true;
                Err(match self.file.cut(self.length) {
                    Ok(()) => error,
                    // The half line has no newline and is the last one, so
                    // the next call leaves it out.
                    Err(cut) => std::io::Error::new(
                        error.kind(),
                        format!("{error}; a half line stays ({cut}), the next call drops it"),
                    ),
                })
            }
        }
    }
}

/// Where the workers put what they finish.
struct Sink {
    runs: Appender<File>,
    finished: Vec<Finished>,
    failure: Option<CliError>,
}

/// Plays `pending` on `jobs` threads, appending each row to `runs` as it ends.
fn play_all(
    plan: &Plan<'_>,
    pending: &[u64],
    runs: &Path,
    options: &Options<'_>,
    clock: Stopwatch,
) -> Result<Vec<Finished>, CliError> {
    // Not in append mode, which on Windows does not allow cutting the file.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(runs)
        .map_err(|error| write_failed(runs, &error))?;
    let length = file
        .seek(SeekFrom::End(0))
        .map_err(|error| write_failed(runs, &error))?;
    let sink = Mutex::new(Sink {
        runs: Appender::new(file, length),
        finished: Vec::new(),
        failure: None,
    });
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let budget = options.max_seconds.map(Duration::from_secs);
    let lock = || sink.lock().unwrap_or_else(PoisonError::into_inner);
    let work = || {
        while !stop.load(Ordering::Relaxed) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&seed) = pending.get(index) else {
                break;
            };
            // The first seed always runs, so that every call makes progress.
            if index > 0 && budget.is_some_and(|budget| clock.elapsed() >= budget) {
                break;
            }
            let started = Stopwatch::start();
            let row = plan.row(seed);
            let ms = millis(started.elapsed());
            let written = serde_json::to_string(&row)
                .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))
                .and_then(|line| {
                    let mut bytes = line.clone().into_bytes();
                    bytes.push(b'\n');
                    let mut sink = lock();
                    let appended = sink
                        .runs
                        .append(&bytes)
                        .map_err(|error| write_failed(runs, &error))?;
                    if appended {
                        sink.finished.push(Finished {
                            seed,
                            line,
                            error: row.error,
                            ms,
                        });
                    }
                    Ok(())
                });
            if let Err(error) = written {
                lock().failure.get_or_insert(error);
                stop.store(true, Ordering::Relaxed);
            }
        }
    };
    let workers = (options.jobs as usize).min(pending.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let spawned = std::thread::Builder::new()
                .name("lab".to_owned())
                .stack_size(WORKER_STACK)
                .spawn_scoped(scope, work);
            if let Err(error) = spawned {
                stop.store(true, Ordering::Relaxed);
                lock().failure.get_or_insert(CliError::new(
                    codes::INTERNAL,
                    format!("a worker thread cannot be started: {error}"),
                ));
                break;
            }
        }
    });
    let sink = sink.into_inner().unwrap_or_else(PoisonError::into_inner);
    match sink.failure {
        Some(error) => Err(error),
        None => Ok(sink.finished),
    }
}

/// Adds what this invocation measured to `timing.json`.
fn record_timing(directory: &Path, wall_ms: u64, took: &[(u64, u64)]) -> Result<(), CliError> {
    let path = directory.join(TIMING_FILE);
    // Timings are no result: a file that cannot be read is replaced.
    let mut timing: Timing = read_small(&path)?
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut seeds: BTreeMap<u64, u64> = timing
        .seeds
        .iter()
        .map(|entry| (entry.seed, entry.ms))
        .collect();
    seeds.extend(took.iter().copied());
    timing.wall_ms = timing.wall_ms.saturating_add(wall_ms);
    timing.seeds = seeds
        .into_iter()
        .map(|(seed, ms)| SeedTime { seed, ms })
        .collect();
    let bytes = serde_json::to_vec(&timing)
        .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))?;
    write_file(&path, &bytes)
}

/// The tick after each of the sample years, counted from the start of `sim`.
fn sample_ticks(sim: &Sim, years: &[u32]) -> Result<Vec<u64>, CliError> {
    years
        .iter()
        .map(|&year| Ok(sim.tick() + ticks_for_years(sim, year)?))
        .collect()
}

/// The paths a `lab run` leaves in `directory`: manifest, runs and timing.
pub(crate) fn output_files(directory: &Path) -> [PathBuf; 3] {
    [MANIFEST_FILE, RUNS_FILE, TIMING_FILE].map(|name| directory.join(name))
}

/// Runs `lab run`.
pub(crate) fn execute(game: &dyn Game, options: &Options<'_>) -> Result<Outcome, CliError> {
    let clock = Stopwatch::start();
    // Everything that can be wrong with the request is found before the
    // directory is touched.
    let document = Document::read(options.experiment)?;
    let experiment = document.experiment.clone();
    let loaded = load_content(game, options.content)?;
    let seeds: Seeds = experiment.seeds;
    let start = SimStart::New {
        scenario: DEFAULT_SCENARIO,
    };
    // The first simulation gives the tables the expressions read and the
    // calendar that counts the years.
    let probe = game
        .build_sim(&loaded.db, seeds.from, start)
        .map_err(|error| {
            CliError::new(
                codes::GAME_SETUP,
                format!("building the simulation: {error}"),
            )
        })?;
    let sample_years = experiment.sample_years();
    let plan = Plan {
        game,
        db: &loaded.db,
        sampler: Sampler::compile(&document, probe.world())?,
        sample_ticks: sample_ticks(&probe, &sample_years)?,
    };
    drop(probe);
    let manifest = Manifest {
        format: FORMAT.to_owned(),
        game: game.id().to_owned(),
        game_version: game.version().to_owned(),
        build: build_id()?,
        content_fingerprint: loaded.db.fingerprint().to_hex(),
        map_fingerprint: hex32(&game.map_fingerprint()),
        sample_years,
        experiment,
    };

    let held = open_output(options.out, &manifest, options.force)?;
    let pending: Vec<u64> = seeds
        .iter()
        .filter(|seed| !held.contains_key(seed))
        .collect();
    let mut failures: BTreeMap<u64, RowError> = held
        .iter()
        .filter_map(|(&seed, (row, _))| Some((seed, row.error.clone()?)))
        .collect();
    let mut lines: BTreeMap<u64, String> = held
        .into_iter()
        .map(|(seed, (_, line))| (seed, line))
        .collect();

    // Without the half line an interrupted run may have left.
    let runs = options.out.join(RUNS_FILE);
    write_file(&runs, &joined(lines.values()))?;
    let finished = if pending.is_empty() {
        Vec::new()
    } else {
        play_all(&plan, &pending, &runs, options, clock)?
    };

    let ran = finished.len() as u64;
    let mut took = Vec::with_capacity(finished.len());
    for seed in finished {
        took.push((seed.seed, seed.ms));
        if let Some(error) = seed.error {
            failures.insert(seed.seed, error);
        }
        lines.insert(seed.seed, seed.line);
    }
    write_file(&runs, &joined(lines.values()))?;
    let wall_ms = millis(clock.elapsed());
    record_timing(options.out, wall_ms, &took)?;
    Ok(Outcome {
        content: ContentInfo::of(&loaded.db),
        name: manifest.experiment.name,
        total: seeds.count,
        done: lines.len() as u64,
        ran,
        failures: failures.into_iter().collect(),
        wall_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file on a disk with room for `room` more bytes.
    struct Disk {
        bytes: Vec<u8>,
        room: usize,
        can_cut: bool,
    }

    impl Write for Disk {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            let written = buffer.len().min(self.room);
            if written == 0 {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            self.room -= written;
            self.bytes.extend_from_slice(&buffer[..written]);
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Cut for Disk {
        fn cut(&mut self, length: u64) -> std::io::Result<()> {
            if !self.can_cut {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.bytes.truncate(usize::try_from(length).unwrap());
            Ok(())
        }
    }

    /// Appends lines to a disk that fills in the middle of the second one and
    /// has room again for the third.
    fn fill_up(can_cut: bool) -> (Vec<u8>, String) {
        let disk = Disk {
            bytes: b"held\n".to_vec(),
            room: 9,
            can_cut,
        };
        let mut runs = Appender::new(disk, 5);
        assert!(runs.append(b"first\n").unwrap());
        let error = runs.append(b"second\n").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        runs.file.room = 100;
        assert!(!runs.append(b"third\n").unwrap(), "nothing after a failure");
        (runs.file.bytes, error.to_string())
    }

    #[test]
    fn a_half_line_is_cut_off_and_nothing_follows_it() {
        let (bytes, _) = fill_up(true);
        assert_eq!(bytes, b"held\nfirst\n");
    }

    #[test]
    fn a_half_line_that_cannot_be_cut_off_stays_the_last_one() {
        let (bytes, message) = fill_up(false);
        assert_eq!(bytes, b"held\nfirst\nsec");
        assert!(message.contains("half line"), "{message}");
    }
}
