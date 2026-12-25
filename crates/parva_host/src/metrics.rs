//! Host metrics: tick time, queue depth, change counts.
//!
//! Metrics describe the *host's* work, so they use wall-clock time, which the
//! simulation crates may not touch (ADR-010). The clock stays inside
//! [`Stopwatch`]: a measured duration is only ever stored in a metric, never
//! handed to the simulation, so it cannot influence the state hash.
//!
//! Percentiles are exact over the most recent samples (nearest rank), computed
//! in integers. A live host keeps [`SAMPLE_WINDOW`] of them so a percentile
//! stays cheap enough to publish every frame; a measured run
//! ([`Metrics::for_run`]) keeps [`RUN_SAMPLE_WINDOW`], enough for a hundred
//! simulated years.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use parva_sim::{Boundary, ChunkHashes, Snapshot, Stage, SystemSpan, TickObserver, TickReport};

/// Tick-time samples a live host keeps for percentiles; older ones are overwritten.
pub const SAMPLE_WINDOW: usize = 1 << 12;

/// Tick-time samples a measured run keeps.
pub const RUN_SAMPLE_WINDOW: usize = 1 << 20;

/// A wall-clock stopwatch. The only user of the clock in this crate.
#[allow(
    clippy::disallowed_types,
    reason = "host metrics and pacing measure wall time; the value never reaches the simulation (ADR-010 bans it in sim crates, not in the run host)"
)]
#[derive(Clone, Copy, Debug)]
pub struct Stopwatch {
    started: std::time::Instant,
}

#[allow(
    clippy::disallowed_types,
    reason = "see `Stopwatch`: wall time is a host concern"
)]
impl Stopwatch {
    /// Starts a stopwatch now.
    pub fn start() -> Stopwatch {
        Stopwatch {
            started: std::time::Instant::now(),
        }
    }

    /// Time since the stopwatch started.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Time since the stopwatch started (or was last lapped); restarts it.
    pub fn lap(&mut self) -> Duration {
        let now = Stopwatch::start();
        let elapsed = now.started.saturating_duration_since(self.started);
        *self = now;
        elapsed
    }
}

/// Saturating nanoseconds of a duration.
pub fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Summary of the tick-time samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeStats {
    /// Ticks measured since the start (not capped by the window).
    pub count: u64,
    /// Median of the retained samples, nanoseconds.
    pub p50_ns: u64,
    /// 99th percentile of the retained samples, nanoseconds.
    pub p99_ns: u64,
    /// Longest tick since the start, nanoseconds.
    pub max_ns: u64,
    /// Mean over every tick since the start, nanoseconds.
    pub mean_ns: u64,
    /// The most recent tick, nanoseconds.
    pub last_ns: u64,
}

/// Summary of a series of counts (the changed-chunk count per tick or frame).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountStats {
    /// Values recorded.
    pub count: u64,
    /// Median of the retained values.
    pub p50: u64,
    /// 99th percentile of the retained values.
    pub p99: u64,
    /// Largest value.
    pub max: u64,
    /// Mean over every value.
    pub mean: u64,
    /// The most recent value.
    pub last: u64,
}

/// Collects tick durations (or any series of `u64` samples).
#[derive(Clone, Debug)]
pub struct DurationStats {
    window: usize,
    ring: Vec<u64>,
    next: usize,
    count: u64,
    sum: u128,
    max: u64,
    last: u64,
}

impl Default for DurationStats {
    fn default() -> DurationStats {
        DurationStats::new()
    }
}

impl DurationStats {
    /// Empty collector with the live window.
    pub fn new() -> DurationStats {
        DurationStats::with_window(SAMPLE_WINDOW)
    }

    /// Empty collector keeping the most recent `window` samples (at least one).
    pub fn with_window(window: usize) -> DurationStats {
        DurationStats {
            window: window.max(1),
            ring: Vec::new(),
            next: 0,
            count: 0,
            sum: 0,
            max: 0,
            last: 0,
        }
    }

    /// Records one duration in nanoseconds.
    pub fn record(&mut self, nanoseconds: u64) {
        if self.ring.len() < self.window {
            self.ring.push(nanoseconds);
        } else {
            self.ring[self.next] = nanoseconds;
            self.next = (self.next + 1) % self.window;
        }
        self.count += 1;
        self.sum += u128::from(nanoseconds);
        self.max = self.max.max(nanoseconds);
        self.last = nanoseconds;
    }

    /// Summary of everything recorded, read as counts.
    pub fn count_summary(&self) -> CountStats {
        let time = self.summary();
        CountStats {
            count: time.count,
            p50: time.p50_ns,
            p99: time.p99_ns,
            max: time.max_ns,
            mean: time.mean_ns,
            last: time.last_ns,
        }
    }

    /// Summary of everything recorded.
    pub fn summary(&self) -> TimeStats {
        if self.count == 0 {
            return TimeStats::default();
        }
        let mut sorted = self.ring.clone();
        sorted.sort_unstable();
        TimeStats {
            count: self.count,
            p50_ns: nearest_rank(&sorted, 500),
            p99_ns: nearest_rank(&sorted, 990),
            max_ns: self.max,
            mean_ns: u64::try_from(self.sum / u128::from(self.count)).unwrap_or(u64::MAX),
            last_ns: self.last,
        }
    }
}

/// Nearest-rank percentile of a sorted, non-empty slice; `permille` is `500` for the median.
fn nearest_rank(sorted: &[u64], permille: u64) -> u64 {
    let len = sorted.len() as u64;
    let rank = (len * permille).div_ceil(1000).clamp(1, len);
    sorted[(rank - 1) as usize]
}

/// Time statistics of one stage of one system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemTimeStats {
    /// Registration id of the system.
    pub system: u32,
    /// Its name.
    pub name: &'static str,
    /// Which part of its work: deciding, applying its effects, or running exclusively.
    pub stage: Stage,
    /// Wall-clock time per run of the stage.
    pub time: TimeStats,
}

#[derive(Debug, Default)]
struct TimingsInner {
    window: usize,
    systems: BTreeMap<(u32, Stage), (&'static str, DurationStats)>,
}

/// Per-system timings, shared between the observer inside the simulation and
/// whoever reads them. Cheap to clone (a handle).
#[derive(Clone, Debug)]
pub struct SystemTimings {
    inner: Arc<Mutex<TimingsInner>>,
}

impl SystemTimings {
    /// Empty timings keeping the most recent `window` runs of every stage.
    pub fn new(window: usize) -> SystemTimings {
        SystemTimings {
            inner: Arc::new(Mutex::new(TimingsInner {
                window: window.max(1),
                systems: BTreeMap::new(),
            })),
        }
    }

    /// The observer to install in the simulation. Every observer made from one
    /// `SystemTimings` feeds the same statistics.
    pub fn observer(&self) -> SystemTimer {
        SystemTimer {
            timings: self.clone(),
            started: None,
            pending: Vec::new(),
        }
    }

    /// Statistics of every stage seen so far, by system id then stage. A tick
    /// still in progress is not included.
    pub fn summary(&self) -> Vec<SystemTimeStats> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .systems
            .iter()
            .map(|((system, stage), (name, stats))| SystemTimeStats {
                system: *system,
                name,
                stage: *stage,
                time: stats.summary(),
            })
            .collect()
    }

    fn merge(&self, pending: &mut Vec<(u32, &'static str, Stage, u64)>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let window = inner.window;
        for (system, name, stage, took) in pending.drain(..) {
            inner
                .systems
                .entry((system, stage))
                .or_insert_with(|| (name, DurationStats::with_window(window)))
                .1
                .record(took);
        }
    }
}

/// Times each system's stages. Installed in the simulation as a
/// [`TickObserver`]; it reads the host's clock at the boundaries it is told
/// about and takes the shared lock once per tick, not once per system.
#[derive(Debug)]
pub struct SystemTimer {
    timings: SystemTimings,
    started: Option<Stopwatch>,
    pending: Vec<(u32, &'static str, Stage, u64)>,
}

/// Most measurements kept before the shared lock is taken.
const FLUSH_AT: usize = 256;

impl TickObserver for SystemTimer {
    fn tick(&mut self, _tick: u64, boundary: Boundary) {
        // At the start too: the stages of a tick that failed never see its end.
        if boundary == Boundary::End || !self.pending.is_empty() {
            self.timings.merge(&mut self.pending);
        }
    }

    fn system(&mut self, system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        match boundary {
            Boundary::Begin => self.started = Some(Stopwatch::start()),
            Boundary::End => {
                if let Some(started) = self.started.take() {
                    self.pending
                        .push((system, name, stage, nanos(started.elapsed())));
                    if self.pending.len() >= FLUSH_AT {
                        self.timings.merge(&mut self.pending);
                    }
                }
            }
        }
    }

    fn decide_span(&mut self, system: u32, name: &'static str) -> Option<Box<dyn SystemSpan>> {
        Some(Box::new(DecideSpan {
            timer: self.timings.observer(),
            system,
            name,
        }))
    }
}

/// The time of one decide system on its worker thread: a timer of its own, whose
/// one measurement joins the shared statistics in system order.
struct DecideSpan {
    timer: SystemTimer,
    system: u32,
    name: &'static str,
}

impl SystemSpan for DecideSpan {
    fn boundary(&mut self, boundary: Boundary) {
        self.timer
            .system(self.system, self.name, Stage::Decide, boundary);
    }

    fn join(mut self: Box<Self>) {
        self.timer.timings.merge(&mut self.timer.pending);
    }
}

/// A copy of the metrics at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetricsSnapshot {
    /// Ticks run by this host.
    pub ticks: u64,
    /// Wall-clock time per tick.
    pub tick_time: TimeStats,
    /// Commands applied at tick boundaries.
    pub commands_applied: u64,
    /// Commands the authoritative check refused at a tick boundary.
    pub commands_rejected: u64,
    /// Scheduled events run.
    pub events_run: u64,
    /// Effects applied.
    pub effects_applied: u64,
    /// Commands waiting (host queue plus the simulation's own) at the last frame.
    pub queue_depth: u32,
    /// Highest `queue_depth` seen.
    pub queue_peak_depth: u32,
    /// Capacity of the host command queue.
    pub queue_capacity: u32,
    /// Commands the simulation refused when the host handed them over.
    pub submissions_refused: u64,
    /// Time per system stage, by system id then stage; empty when systems are not timed.
    pub systems: Vec<SystemTimeStats>,
    /// Chunks (over every canonical column) in the world at the last observation.
    pub chunks_total: u64,
    /// Chunks whose hash changed per observation: per publication in a host,
    /// per tick in a measured headless run. The dirty chunk count.
    pub chunks_changed: CountStats,
    /// Sum of the chunks changed over every observation.
    pub chunks_changed_total: u64,
    /// Tables whose hash changed in the last published tick batch.
    pub tables_changed_last: u32,
    /// Sum of `tables_changed_last` over every publication.
    pub tables_changed_total: u64,
    /// Frames the host loop ran.
    pub frames: u64,
    /// Frames that stopped early because the frame time budget was spent.
    pub frames_over_budget: u64,
    /// Ticks dropped by the catch-up limit.
    pub ticks_dropped: u64,
}

/// The live collector inside a host or a headless run.
#[derive(Clone, Debug)]
pub struct Metrics {
    tick_time: DurationStats,
    totals: MetricsSnapshot,
    previous_tables: Vec<(&'static str, u64)>,
    systems: Option<SystemTimings>,
    chunks_changed: DurationStats,
    previous_chunks: Option<ChunkHashes>,
}

impl Metrics {
    /// Empty collector for a live host whose queue holds `queue_capacity` commands.
    pub fn new(queue_capacity: u32) -> Metrics {
        Metrics {
            tick_time: DurationStats::new(),
            totals: MetricsSnapshot {
                queue_capacity,
                ..MetricsSnapshot::default()
            },
            previous_tables: Vec::new(),
            systems: None,
            chunks_changed: DurationStats::new(),
            previous_chunks: None,
        }
    }

    /// Empty collector for a measured run: a long sample window, no queue.
    pub fn for_run() -> Metrics {
        Metrics {
            tick_time: DurationStats::with_window(RUN_SAMPLE_WINDOW),
            totals: MetricsSnapshot::default(),
            previous_tables: Vec::new(),
            systems: None,
            chunks_changed: DurationStats::with_window(RUN_SAMPLE_WINDOW),
            previous_chunks: None,
        }
    }

    /// Reports the per-system timings of `timings` in every snapshot.
    pub fn with_systems(mut self, timings: SystemTimings) -> Metrics {
        self.systems = Some(timings);
        self
    }

    /// Takes `chunks` as the baseline the next [`record_chunks`](Metrics::record_chunks)
    /// compares with, without counting anything.
    pub fn prime_chunks(&mut self, chunks: ChunkHashes) {
        self.totals.chunks_total = chunks.total();
        self.previous_chunks = Some(chunks);
    }

    /// Records how many chunks changed since the previous observation. The first
    /// call without a baseline only sets it.
    pub fn record_chunks(&mut self, chunks: ChunkHashes) {
        self.totals.chunks_total = chunks.total();
        if let Some(previous) = &self.previous_chunks {
            let changed = chunks.changed_since(previous);
            self.chunks_changed.record(changed);
            self.totals.chunks_changed_total += changed;
        }
        self.previous_chunks = Some(chunks);
    }

    /// Records one tick and how long it took.
    pub fn record_tick(&mut self, report: &TickReport, took: Duration) {
        self.tick_time.record(nanos(took));
        self.record_tick_untimed(report);
    }

    /// Records one tick whose duration was not measured: the counters move, the
    /// tick-time statistics do not.
    pub fn record_tick_untimed(&mut self, report: &TickReport) {
        self.totals.ticks += 1;
        self.totals.commands_applied += u64::from(report.commands_applied);
        self.totals.commands_rejected += u64::from(report.commands_rejected);
        self.totals.events_run += u64::from(report.events_run);
        self.totals.effects_applied += u64::from(report.effects_applied);
    }

    /// Records the queue depth seen at the start of a frame.
    pub fn record_queue_depth(&mut self, depth: usize) {
        let depth = u32::try_from(depth).unwrap_or(u32::MAX);
        self.totals.queue_depth = depth;
        self.totals.queue_peak_depth = self.totals.queue_peak_depth.max(depth);
    }

    /// Records commands the simulation refused.
    pub fn record_refusals(&mut self, count: u64) {
        self.totals.submissions_refused += count;
    }

    /// Records a frame; `over_budget` when it stopped early.
    pub fn record_frame(&mut self, over_budget: bool, dropped_ticks: u64) {
        self.totals.frames += 1;
        self.totals.frames_over_budget += u64::from(over_budget);
        self.totals.ticks_dropped += dropped_ticks;
    }

    /// Remembers the tables of `snapshot` as the baseline without counting them
    /// as changes: the state a host starts from.
    pub fn prime_publication(&mut self, snapshot: &Snapshot) {
        self.previous_tables = snapshot.table_hashes();
        self.prime_chunks(snapshot.chunk_hashes());
    }

    /// Compares the tables of `snapshot` with the previous publication and
    /// records how many changed. The first call counts every table.
    pub fn record_publication(&mut self, snapshot: &Snapshot) {
        let tables = snapshot.table_hashes();
        let changed = tables
            .iter()
            .filter(|entry| !self.previous_tables.contains(entry))
            .count();
        let changed = u32::try_from(changed).unwrap_or(u32::MAX);
        self.totals.tables_changed_last = changed;
        self.totals.tables_changed_total += u64::from(changed);
        self.previous_tables = tables;
        self.record_chunks(snapshot.chunk_hashes());
    }

    /// A copy of the current values.
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            tick_time: self.tick_time.summary(),
            chunks_changed: self.chunks_changed.count_summary(),
            systems: self
                .systems
                .as_ref()
                .map(SystemTimings::summary)
                .unwrap_or_default(),
            ..self.totals.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_recorded_summarises_to_zero() {
        assert_eq!(DurationStats::new().summary(), TimeStats::default());
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let mut stats = DurationStats::new();
        for value in 1..=100u64 {
            stats.record(value);
        }
        let summary = stats.summary();
        assert_eq!(summary.count, 100);
        assert_eq!(summary.p50_ns, 50);
        assert_eq!(summary.p99_ns, 99);
        assert_eq!(summary.max_ns, 100);
        assert_eq!(summary.mean_ns, 50);
        assert_eq!(summary.last_ns, 100);
    }

    #[test]
    fn a_single_sample_is_every_percentile() {
        let mut stats = DurationStats::new();
        stats.record(7);
        let summary = stats.summary();
        assert_eq!((summary.p50_ns, summary.p99_ns, summary.max_ns), (7, 7, 7));
    }

    #[test]
    fn the_window_forgets_old_samples_but_not_the_maximum() {
        let mut stats = DurationStats::with_window(8);
        stats.record(1_000_000);
        for _ in 0..8 {
            stats.record(10);
        }
        let summary = stats.summary();
        assert_eq!(summary.p99_ns, 10, "the outlier left the window");
        assert_eq!(
            summary.max_ns, 1_000_000,
            "the maximum covers the whole run"
        );
        assert_eq!(summary.count, 9);
    }

    #[test]
    fn the_stopwatch_moves_forward() {
        let mut watch = Stopwatch::start();
        let first = watch.lap();
        let second = watch.lap();
        assert!(first <= Duration::from_secs(5) && second <= Duration::from_secs(5));
    }
}
