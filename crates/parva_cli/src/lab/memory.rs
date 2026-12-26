//! The memory of a soak: samples of the resident set of the process, and the
//! gate on how fast it grows.
//!
//! `lab run --sample-memory` plays its seeds on one thread and takes a
//! [`MemorySample`] of every sample year into `memory.json`. A measurement is
//! no result: it differs from call to call and from machine to machine, so it
//! is in a file of its own and `runs.jsonl` and `report.json` know nothing of
//! it. The resident set is read from `/proc/self/statm` and is `null` on a
//! system other than Linux.
//!
//! [`judge`] fits a line through the samples of every seed after the warm-up
//! and holds the steepest against the `memory` gate of the experiment. The
//! resident set itself is not gated: it depends on the content, the map and the
//! allocator, while growth that goes on is a leak or a log without a bound.
//! What the engine counts for its logs and its state is fitted the same way and
//! reported beside it, so that the growth of a log is not mistaken for a leak.

use std::collections::BTreeMap;
use std::path::Path;

use parva_sim::Sim;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MEMORY_FILE, Manifest, Runs, read_small};
use crate::cmd::write_file;
use crate::codes;
use crate::output::CliError;

/// Format tag of `memory.json`.
const MEMORY_FORMAT: &str = "parva-lab-memory-1";
/// Whether this system says what the resident set of a process is.
const SUPPORTED: bool = cfg!(target_os = "linux");
/// The most samples of one call, seeds times sample years: what keeps
/// `memory.json` within the size it is read with.
pub(crate) const MAX_MEMORY_SAMPLES: u64 = 100_000;
/// The fewest sample years after the warm-up a slope is fitted through.
pub(crate) const MIN_FIT_SAMPLES: usize = 3;
/// The hint for seeds that lack samples. A plain `--sample-memory` would not
/// do: it plays no seed that has a run already.
const SAMPLE_REMEDY: &str = "`lab run --force --sample-memory` samples every seed";

/// The resident set size of this process in bytes, `None` where the system
/// does not say.
#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    // Total, resident, ...: in pages.
    let pages: u64 = statm.split_ascii_whitespace().nth(1)?.parse().ok()?;
    pages.checked_mul(page_size()?)
}

#[cfg(not(target_os = "linux"))]
fn resident_bytes() -> Option<u64> {
    None
}

/// The page size the kernel gave this process: the `AT_PAGESZ` entry of its
/// auxiliary vector, pairs of machine words.
#[cfg(target_os = "linux")]
fn page_size() -> Option<u64> {
    const AT_PAGESZ: usize = 6;
    const WORD: usize = std::mem::size_of::<usize>();
    static SIZE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        let auxv = std::fs::read("/proc/self/auxv").ok()?;
        let (entries, _) = auxv.as_chunks::<{ 2 * WORD }>();
        entries.iter().find_map(|entry| {
            let (key, value) = entry.split_at(WORD);
            let word = |bytes: &[u8]| bytes.try_into().ok().map(usize::from_ne_bytes);
            (word(key)? == AT_PAGESZ)
                .then(|| word(value))
                .flatten()
                .and_then(|size| u64::try_from(size).ok())
        })
    })
}

/// What a simulation and its process hold at a sample year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemorySample {
    /// The years simulated.
    pub(crate) year: u32,
    /// Resident set of the process; `null` where the system does not say.
    pub(crate) rss_bytes: Option<u64>,
    /// The command log and the tick hash log, as the engine counts them.
    pub(crate) log_bytes: u64,
    /// The tables, indexes and event queue, as the engine counts them.
    pub(crate) state_bytes: u64,
}

impl MemorySample {
    /// The sample of `sim` after `year` years.
    pub(crate) fn take(year: u32, sim: &Sim) -> MemorySample {
        // Before the engine counts, which allocates.
        let rss_bytes = resident_bytes();
        let memory = sim.memory();
        MemorySample {
            year,
            rss_bytes,
            log_bytes: memory.logs.command_bytes + memory.logs.tick_hash_bytes,
            state_bytes: memory.world.total_bytes(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedMemory {
    seed: u64,
    samples: Vec<MemorySample>,
}

/// `memory.json`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryFile {
    format: String,
    /// Whether the system the samples were taken on says what the resident set is.
    supported: bool,
    seeds: Vec<SeedMemory>,
}

/// The samples of a directory by seed.
pub(crate) struct MemoryLog {
    supported: bool,
    seeds: BTreeMap<u64, Vec<MemorySample>>,
}

impl MemoryLog {
    pub(crate) fn new() -> MemoryLog {
        MemoryLog {
            supported: SUPPORTED,
            seeds: BTreeMap::new(),
        }
    }

    /// The samples `directory` holds: `None` without a `memory.json`, an error
    /// for one that is not the laboratory's.
    pub(crate) fn read(directory: &Path) -> Result<Option<MemoryLog>, CliError> {
        let Some(bytes) = read_small(&directory.join(MEMORY_FILE))? else {
            return Ok(None);
        };
        serde_json::from_slice::<MemoryFile>(&bytes)
            .ok()
            .filter(|file| file.format == MEMORY_FORMAT)
            .map(|file| {
                Some(MemoryLog {
                    supported: file.supported,
                    seeds: file
                        .seeds
                        .into_iter()
                        .map(|entry| (entry.seed, entry.samples))
                        .collect(),
                })
            })
            .ok_or_else(|| {
                super::mismatch(
                    directory,
                    &format!("its `{MEMORY_FILE}` is not one this build reads"),
                )
            })
    }

    /// Forgets the seeds that `is_stale` says are about to be played again.
    pub(crate) fn forget(&mut self, is_stale: impl Fn(u64) -> bool) {
        self.seeds.retain(|&seed, _| !is_stale(seed));
    }

    pub(crate) fn put(&mut self, seed: u64, samples: Vec<MemorySample>) {
        // What an earlier call sampled on another system says nothing here.
        if self.supported != SUPPORTED {
            self.supported = SUPPORTED;
            self.seeds.clear();
        }
        self.seeds.insert(seed, samples);
    }

    pub(crate) fn write(&self, directory: &Path) -> Result<(), CliError> {
        let file = MemoryFile {
            format: MEMORY_FORMAT.to_owned(),
            supported: self.supported,
            seeds: self
                .seeds
                .iter()
                .map(|(&seed, samples)| SeedMemory {
                    seed,
                    samples: samples.clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&file)
            .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))?;
        write_file(&directory.join(MEMORY_FILE), &bytes)
    }
}

/// How the memory of the runs grows, and the verdict of the gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemoryReportOut {
    /// The samples before this year are left out: `warmup_years` of the
    /// experiment's `memory` section, or a quarter of the run without one.
    pub warmup_years: u32,
    /// The most the resident set may grow in 100 years; `null` without a gate.
    pub max_bytes_per_century: Option<u64>,
    /// Seeds a slope was fitted for.
    pub seeds: u64,
    /// The seed whose resident set grows fastest.
    pub seed: Option<u64>,
    /// How fast it grows, in bytes per 100 years: the slope of the least squares
    /// line through its samples after the warm-up.
    pub bytes_per_century: Option<i64>,
    /// How fast the command and tick hash logs of that seed grow, as the engine
    /// counts them: a share of `bytes_per_century` that is no leak.
    pub log_bytes_per_century: Option<i64>,
    /// How fast its tables, indexes and event queue grow.
    pub state_bytes_per_century: Option<i64>,
    /// The greatest resident set of any sample, the warm-up included.
    pub peak_rss_bytes: Option<u64>,
    /// Whether the gate holds; `null` without a gate, and where the system
    /// does not say what the resident set is.
    pub holds: Option<bool>,
    /// Why there is no slope or no verdict.
    pub problem: Option<String>,
    /// What to do about `problem` on the command line; absent when there is
    /// nothing to add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The slope of the least squares line through `points` of years and bytes, in
/// bytes per 100 years, truncated toward zero. `None` for fewer than
/// [`MIN_FIT_SAMPLES`] points or points of one year only.
fn per_century(points: &[(u32, u64)]) -> Option<i64> {
    if points.len() < MIN_FIT_SAMPLES {
        return None;
    }
    let count = i128::try_from(points.len()).ok()?;
    let (mut x, mut y, mut xx, mut xy) = (0i128, 0i128, 0i128, 0i128);
    for &(year, bytes) in points {
        let (year, bytes) = (i128::from(year), i128::from(bytes));
        x = x.checked_add(year)?;
        y = y.checked_add(bytes)?;
        xx = xx.checked_add(year.checked_mul(year)?)?;
        xy = xy.checked_add(year.checked_mul(bytes)?)?;
    }
    let rise = count.checked_mul(xy)?.checked_sub(x.checked_mul(y)?)?;
    let run = count.checked_mul(xx)?.checked_sub(x.checked_mul(x)?)?;
    let slope = rise.checked_mul(100)?.checked_div(run)?;
    i64::try_from(slope).ok()
}

/// The slopes of one seed.
struct Slopes {
    seed: u64,
    rss: i64,
    logs: Option<i64>,
    state: Option<i64>,
}

/// The slopes of the samples of one seed from `warmup` to the end.
fn slopes(seed: u64, samples: &[MemorySample], warmup: u32, years: u32) -> Option<Slopes> {
    let fitted: Vec<&MemorySample> = samples
        .iter()
        .filter(|sample| (warmup..=years).contains(&sample.year))
        .collect();
    let line = |bytes: fn(&MemorySample) -> u64| {
        per_century(
            &fitted
                .iter()
                .map(|sample| (sample.year, bytes(sample)))
                .collect::<Vec<_>>(),
        )
    };
    let resident: Option<Vec<(u32, u64)>> = fitted
        .iter()
        .map(|sample| Some((sample.year, sample.rss_bytes?)))
        .collect();
    Some(Slopes {
        seed,
        rss: per_century(&resident?)?,
        logs: line(|sample| sample.log_bytes),
        state: line(|sample| sample.state_bytes),
    })
}

/// The warm-up of an experiment without a `memory` section.
fn default_warmup(manifest: &Manifest) -> u32 {
    manifest.experiment.years / 4
}

/// What the samples `log` of a directory say about the runs that ended; `None`
/// when nothing was sampled and the experiment asks for nothing.
pub(crate) fn judge(held: &Runs, log: Option<&MemoryLog>) -> Option<MemoryReportOut> {
    let experiment = &held.manifest.experiment;
    let gate = experiment.memory;
    if gate.is_none() && log.is_none() {
        return None;
    }
    let warmup = gate.map_or_else(|| default_warmup(&held.manifest), |gate| gate.warmup_years);
    let mut report = MemoryReportOut {
        warmup_years: warmup,
        max_bytes_per_century: gate.map(|gate| gate.max_bytes_per_century),
        seeds: 0,
        seed: None,
        bytes_per_century: None,
        log_bytes_per_century: None,
        state_bytes_per_century: None,
        peak_rss_bytes: None,
        holds: None,
        problem: None,
        hint: None,
    };
    // A gate that was asked for and has nothing to judge does not hold.
    let failed = gate.map(|_| false);
    let Some(log) = log else {
        report.holds = failed;
        report.problem = Some("no memory was sampled".to_owned());
        report.hint = Some(SAMPLE_REMEDY.to_owned());
        return Some(report);
    };
    if !log.supported {
        report.problem = Some("the resident set size is measured on Linux only".to_owned());
        return Some(report);
    }
    let ended: Vec<u64> = held
        .runs
        .iter()
        .filter(|run| run.error.is_none())
        .map(|run| run.seed)
        .collect();
    let fitted: Vec<Slopes> = ended
        .iter()
        .filter_map(|&seed| slopes(seed, log.seeds.get(&seed)?, warmup, experiment.years))
        .collect();
    report.seeds = fitted.len() as u64;
    report.peak_rss_bytes = ended
        .iter()
        .filter_map(|seed| log.seeds.get(seed))
        .flatten()
        .filter_map(|sample| sample.rss_bytes)
        .max();
    if let Some(steepest) = fitted.iter().max_by_key(|slopes| slopes.rss) {
        report.seed = Some(steepest.seed);
        report.bytes_per_century = Some(steepest.rss);
        report.log_bytes_per_century = steepest.logs;
        report.state_bytes_per_century = steepest.state;
    }
    if ended.is_empty() {
        report.holds = failed;
        report.problem = Some("no seed ran to the end".to_owned());
    } else if fitted.len() < ended.len() {
        report.holds = failed;
        report.problem = Some(format!(
            "{} of {} seed(s) lack the resident set at {MIN_FIT_SAMPLES} or more sample years from \
             year {warmup} on",
            ended.len() - fitted.len(),
            ended.len()
        ));
        report.hint = Some(SAMPLE_REMEDY.to_owned());
    } else {
        report.holds = gate
            .zip(report.bytes_per_century)
            .map(|(gate, slope)| i128::from(slope) <= i128::from(gate.max_bytes_per_century));
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slope_is_the_least_squares_line() {
        // 7 bytes a year, whatever the start.
        let straight: Vec<(u32, u64)> = (0..10)
            .map(|year| (year, 1_000 + 7 * u64::from(year)))
            .collect();
        assert_eq!(per_century(&straight), Some(700));
        let falling = [(0, 30), (10, 20), (20, 10)];
        assert_eq!(per_century(&falling), Some(-100));
        // A spike in the middle does not tilt the line.
        assert_eq!(per_century(&[(0, 5), (1, 500), (2, 5)]), Some(0));
        assert_eq!(per_century(&[(0, 1), (1, 2)]), None, "too few");
        assert_eq!(per_century(&[(5, 1), (5, 2), (5, 3)]), None, "one year");
        let huge = [(0, 0), (1, u64::MAX / 2), (2, u64::MAX)];
        assert_eq!(per_century(&huge), None, "a slope that does not fit");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_resident_set_is_read() {
        let size = page_size().unwrap();
        assert!(size.is_power_of_two() && size >= 4096, "{size}");
        let resident = resident_bytes().unwrap();
        assert!(resident >= size && resident < 1 << 40, "{resident}");
    }
}
