//! Benchmark driver for prototype P1.
//!
//! ```text
//! cow_columns [--ticks N] [--seed S] [--out PATH] [--chunks 256,1024,4096]
//!             [--reps N] [--warmup N] [--small]
//! ```
//!
//! Runs every (chunk size, workload) combination: a discarded warm-up run of
//! each implementation, then `--reps` timed repetitions with the order of the
//! implementations rotated per repetition. Headline numbers are per-run p50
//! values, overheads are paired per repetition and reported as median and
//! min..max over the repetitions. Writes `results.json` and prints a table.
//! Exits non-zero if the implementations disagree on the final state hash.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use cow_columns::{Column, CowColumn, DoubleBufferColumn, VecColumn, Workload, World, WorldSpec};

/// Allocator wrapper that tracks live and peak heap bytes, so each run can
/// report its peak memory without OS-specific probes.
struct CountingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

fn track_add(size: usize) {
    let live = LIVE_BYTES.fetch_add(size, Relaxed) + size;
    PEAK_BYTES.fetch_max(live, Relaxed);
}

// SAFETY: every method forwards to `System` unchanged and only adds counting.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            track_add(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            track_add(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
            track_add(new_size);
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc;

const DEFAULT_SEED: u64 = 0x5EED_0001_C0DE_0001;

struct Config {
    ticks: u64,
    seed: u64,
    out: String,
    chunks: Vec<usize>,
    spec: WorldSpec,
    reps: usize,
    warmup_ticks: u64,
}

fn parse_args() -> Result<Config, String> {
    let mut config = Config {
        ticks: 365,
        seed: DEFAULT_SEED,
        out: "results.json".to_string(),
        chunks: vec![256, 1024, 4096],
        spec: WorldSpec::full(),
        reps: 5,
        warmup_ticks: 30,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--ticks" => {
                config.ticks = value("--ticks")?
                    .parse()
                    .map_err(|e| format!("--ticks: {e}"))?;
            }
            "--reps" => {
                config.reps = value("--reps")?
                    .parse()
                    .map_err(|e| format!("--reps: {e}"))?;
            }
            "--warmup" => {
                config.warmup_ticks = value("--warmup")?
                    .parse()
                    .map_err(|e| format!("--warmup: {e}"))?;
            }
            "--seed" => {
                let raw = value("--seed")?;
                config.seed = match raw.strip_prefix("0x") {
                    Some(hex) => u64::from_str_radix(hex, 16),
                    None => raw.parse(),
                }
                .map_err(|e| format!("--seed: {e}"))?;
            }
            "--out" => config.out = value("--out")?,
            "--chunks" => {
                config.chunks = value("--chunks")?
                    .split(',')
                    .map(|part| part.trim().parse::<usize>())
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("--chunks: {e}"))?;
                if config.chunks.is_empty() || config.chunks.contains(&0) {
                    return Err("--chunks: sizes must be positive".to_string());
                }
            }
            "--small" => config.spec = WorldSpec::small(),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if config.ticks == 0 || config.reps == 0 {
        return Err("--ticks and --reps must be positive".to_string());
    }
    Ok(config)
}

/// Summary of a series of nanosecond samples.
struct Stats {
    total: u64,
    mean: u64,
    p50: u64,
    p99: u64,
    max: u64,
}

fn stats(samples: &[u64]) -> Stats {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let total: u64 = sorted.iter().sum();
    let at = |per_mille: usize| sorted[((sorted.len() - 1) * per_mille).div_ceil(1000)];
    Stats {
        total,
        mean: total / sorted.len() as u64,
        p50: at(500),
        p99: at(990),
        max: *sorted.last().expect("at least one sample"),
    }
}

/// One timed run of one implementation (one repetition).
struct RunResult {
    chunk_rows: usize,
    workload: Workload,
    implementation: &'static str,
    /// Repetition index and the position this run had inside its repetition.
    rep: usize,
    position: usize,
    final_hash: u64,
    tick: Stats,
    snapshot: Stats,
    hash: Stats,
    hash_initial_ns: u64,
    leaves_total: u64,
    leaves_rehashed_in_ticks: u64,
    base_bytes: usize,
    peak_bytes: usize,
}

impl RunResult {
    /// Tick + snapshot + hash, using the per-tick medians: the full cost of a
    /// tick of a world that is snapshotted and hashed every tick.
    fn cycle_p50(&self) -> u64 {
        self.tick.p50 + self.snapshot.p50 + self.hash.p50
    }

    /// Hashing time per rehashed leaf (the root hash is included; for the
    /// baselines every leaf is rehashed every tick).
    fn hash_ns_per_rehashed_leaf(&self) -> u64 {
        self.hash.total / self.leaves_rehashed_in_ticks.max(1)
    }
}

fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn run<C: Column>(
    config: &Config,
    ticks: u64,
    workload: Workload,
    chunk_rows: usize,
    rep: usize,
    position: usize,
) -> RunResult {
    let live_before = LIVE_BYTES.load(Relaxed);
    PEAK_BYTES.store(live_before, Relaxed);
    let mut world = World::<C>::new(config.spec, chunk_rows, config.seed);
    let base_bytes = LIVE_BYTES.load(Relaxed) - live_before;

    // The first hash is a full build for every implementation: time it apart.
    let started = Instant::now();
    black_box(world.state_hash());
    let hash_initial_ns = nanos(started);
    let rehashed_before = world.leaves_rehashed();

    let capacity = ticks as usize;
    let mut tick_ns = Vec::with_capacity(capacity);
    let mut snapshot_ns = Vec::with_capacity(capacity);
    let mut hash_ns = Vec::with_capacity(capacity);
    // The consumer (renderer, save, undo) keeps the previous snapshot alive
    // while the next one is taken, so CoW chunks stay shared across a tick.
    let mut held = None;
    for tick in 0..ticks {
        let started = Instant::now();
        world.tick(tick, workload);
        tick_ns.push(nanos(started));

        let started = Instant::now();
        let snapshot = world.snapshot();
        snapshot_ns.push(nanos(started));
        black_box(&snapshot);
        held = Some(snapshot);

        let started = Instant::now();
        black_box(world.state_hash());
        hash_ns.push(nanos(started));
    }
    black_box(&held);
    let leaves_rehashed_in_ticks = world.leaves_rehashed() - rehashed_before;
    let final_hash = world.state_hash();
    let peak_bytes = PEAK_BYTES.load(Relaxed) - live_before;

    RunResult {
        chunk_rows,
        workload,
        implementation: C::NAME,
        rep,
        position,
        final_hash,
        tick: stats(&tick_ns),
        snapshot: stats(&snapshot_ns),
        hash: stats(&hash_ns),
        hash_initial_ns,
        leaves_total: world.leaf_count(),
        leaves_rehashed_in_ticks,
        base_bytes,
        peak_bytes,
    }
}

/// Runs implementation `index` (0 = vec, 1 = double buffer, 2 = cow).
fn run_index(
    config: &Config,
    ticks: u64,
    workload: Workload,
    chunk_rows: usize,
    index: usize,
    rep: usize,
    position: usize,
) -> RunResult {
    match index {
        0 => run::<VecColumn>(config, ticks, workload, chunk_rows, rep, position),
        1 => run::<DoubleBufferColumn>(config, ticks, workload, chunk_rows, rep, position),
        _ => run::<CowColumn>(config, ticks, workload, chunk_rows, rep, position),
    }
}

/// Every repetition of the three implementations for one (chunk, workload).
struct Cell {
    chunk_rows: usize,
    workload: Workload,
    /// `runs[implementation][rep]`, implementations in the order vec,
    /// double buffer, cow.
    runs: [Vec<RunResult>; 3],
}

impl Cell {
    fn all_runs(&self) -> impl Iterator<Item = &RunResult> {
        self.runs.iter().flatten()
    }

    fn hashes_match(&self) -> bool {
        let first = self.runs[0][0].final_hash;
        self.all_runs().all(|run| run.final_hash == first)
    }
}

/// Warm-up pass, then `reps` repetitions. The order of the three
/// implementations rotates every repetition, so no implementation always runs
/// right after the same neighbour (allocator and cache state carry over).
fn measure_cell(config: &Config, workload: Workload, chunk_rows: usize) -> Cell {
    for index in 0..3 {
        black_box(run_index(
            config,
            config.warmup_ticks.min(config.ticks),
            workload,
            chunk_rows,
            index,
            0,
            0,
        ));
    }
    let mut runs: [Vec<RunResult>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for rep in 0..config.reps {
        for position in 0..3 {
            let index = (rep + position) % 3;
            let result = run_index(
                config,
                config.ticks,
                workload,
                chunk_rows,
                index,
                rep,
                position,
            );
            runs[index].push(result);
        }
    }
    Cell {
        chunk_rows,
        workload,
        runs,
    }
}

/// Median of a non-empty slice (mean of the two middle values when even).
fn median(values: &[i64]) -> i64 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2
    }
}

/// Median, minimum and maximum of a series.
#[derive(Clone, Copy)]
struct Spread {
    median: i64,
    min: i64,
    max: i64,
}

fn spread(values: &[i64]) -> Spread {
    Spread {
        median: median(values),
        min: *values.iter().min().expect("at least one value"),
        max: *values.iter().max().expect("at least one value"),
    }
}

/// Per-repetition values of `pick` for one implementation.
fn series(runs: &[RunResult], pick: impl Fn(&RunResult) -> u64) -> Vec<i64> {
    runs.iter().map(|run| pick(run) as i64).collect()
}

/// `(a - b) / b` per repetition (a and b come from the same repetition), in
/// basis points; 10000 = +100%.
fn paired_overhead(a: &[RunResult], b: &[RunResult], pick: impl Fn(&RunResult) -> u64) -> Spread {
    let values: Vec<i64> = a
        .iter()
        .zip(b)
        .map(|(a, b)| overhead_bp(pick(a), pick(b)))
        .collect();
    spread(&values)
}

fn overhead_bp(a: u64, b: u64) -> i64 {
    if b == 0 {
        return 0;
    }
    ((i128::from(a) - i128::from(b)) * 10_000 / i128::from(b)) as i64
}

/// Minimal JSON writer: the prototype has no dependencies besides `parva_det`.
struct Json {
    text: String,
    first: Vec<bool>,
}

impl Json {
    fn new() -> Self {
        Json {
            text: String::new(),
            first: Vec::new(),
        }
    }

    fn separator(&mut self) {
        if let Some(first) = self.first.last_mut() {
            if !*first {
                self.text.push(',');
            }
            *first = false;
        }
    }

    fn open(&mut self, key: Option<&str>, bracket: char) {
        self.separator();
        if let Some(key) = key {
            let _ = write!(self.text, "\"{key}\":");
        }
        self.text.push(bracket);
        self.first.push(true);
    }

    fn close(&mut self, bracket: char) {
        self.first.pop();
        self.text.push(bracket);
    }

    fn object(&mut self, key: Option<&str>, body: impl FnOnce(&mut Self)) {
        self.open(key, '{');
        body(self);
        self.close('}');
    }

    fn array(&mut self, key: &str, body: impl FnOnce(&mut Self)) {
        self.open(Some(key), '[');
        body(self);
        self.close(']');
    }

    fn raw(&mut self, key: &str, value: impl std::fmt::Display) {
        self.separator();
        let _ = write!(self.text, "\"{key}\":{value}");
    }

    fn string(&mut self, key: &str, value: &str) {
        self.raw(key, format_args!("\"{value}\""));
    }

    fn stats(&mut self, key: &str, stats: &Stats) {
        self.object(Some(key), |j| {
            j.raw("total", stats.total);
            j.raw("mean", stats.mean);
            j.raw("p50", stats.p50);
            j.raw("p99", stats.p99);
            j.raw("max", stats.max);
        });
    }

    fn spread(&mut self, key: &str, spread: Spread) {
        self.object(Some(key), |j| {
            j.raw("median", spread.median);
            j.raw("min", spread.min);
            j.raw("max", spread.max);
        });
    }
}

fn fmt_pct(bp: i64) -> String {
    let sign = if bp < 0 { "-" } else { "+" };
    format!("{sign}{}", (bp.abs() + 50) / 100)
}

/// `+107% [+99..+120]`: median and range of a paired overhead.
fn fmt_overhead(spread: Spread) -> String {
    format!(
        "{}% [{}..{}]",
        fmt_pct(spread.median),
        fmt_pct(spread.min),
        fmt_pct(spread.max)
    )
}

fn fmt_ms(ns: i64) -> String {
    format!("{}.{:03}", ns / 1_000_000, (ns / 1_000) % 1_000)
}

fn fmt_us(ns: i64) -> String {
    format!("{}.{:01}", ns / 1_000, (ns / 100) % 10)
}

fn fmt_mib(bytes: i64) -> String {
    format!("{}.{:01}", bytes >> 20, ((bytes * 10) >> 20) % 10)
}

fn write_json(config: &Config, cells: &[Cell]) -> String {
    let mut json = Json::new();
    json.object(None, |j| {
        j.string("prototype", "cow_columns");
        j.raw("seed", config.seed);
        j.raw("ticks", config.ticks);
        j.raw("reps", config.reps);
        j.raw("warmup_ticks", config.warmup_ticks);
        j.string(
            "headline_method",
            "per run: p50 of the per-tick samples; overhead is paired per repetition \
             (cow vs baseline from the same repetition); summary gives median, min and max \
             over repetitions; implementation order rotates per repetition; one warm-up run \
             per implementation is discarded",
        );
        j.object(Some("world"), |j| {
            j.raw("static_rows", config.spec.static_rows);
            j.raw("static_cols", config.spec.static_cols);
            j.raw("dynamic_rows", config.spec.dynamic_rows);
            j.raw("dynamic_cols", config.spec.dynamic_cols);
        });
        j.string("time_unit", "ns");
        j.string("memory_unit", "bytes");
        j.string("overhead_unit", "basis points (10000 = +100%)");
        j.array("runs", |j| {
            for cell in cells {
                for run in cell.all_runs() {
                    j.object(None, |j| {
                        j.raw("chunk_rows", run.chunk_rows);
                        j.string("workload", run.workload.name());
                        j.string("implementation", run.implementation);
                        j.raw("rep", run.rep);
                        j.raw("order_position", run.position);
                        j.string("final_state_hash", &format!("{:016x}", run.final_hash));
                        j.stats("tick_ns", &run.tick);
                        j.stats("snapshot_ns", &run.snapshot);
                        j.stats("hash_ns", &run.hash);
                        j.raw("cycle_p50_ns", run.cycle_p50());
                        j.raw("hash_initial_ns", run.hash_initial_ns);
                        j.raw("leaves_total", run.leaves_total);
                        j.raw("leaves_rehashed_in_ticks", run.leaves_rehashed_in_ticks);
                        j.raw("hash_ns_per_rehashed_leaf", run.hash_ns_per_rehashed_leaf());
                        j.raw("base_bytes", run.base_bytes);
                        j.raw("peak_bytes", run.peak_bytes);
                    });
                }
            }
        });
        j.array("summary", |j| {
            for cell in cells {
                let [vec, double, cow] = &cell.runs;
                j.object(None, |j| {
                    j.raw("chunk_rows", cell.chunk_rows);
                    j.string("workload", cell.workload.name());
                    j.raw("hashes_match", cell.hashes_match());
                    j.object(Some("cow_overhead_vs_vec_bp"), |j| {
                        j.spread("tick", paired_overhead(cow, vec, |r| r.tick.p50));
                        j.spread("snapshot", paired_overhead(cow, vec, |r| r.snapshot.p50));
                        j.spread("hash", paired_overhead(cow, vec, |r| r.hash.p50));
                        j.spread("cycle", paired_overhead(cow, vec, RunResult::cycle_p50));
                        j.spread("peak", paired_overhead(cow, vec, |r| r.peak_bytes as u64));
                    });
                    j.object(Some("cow_overhead_vs_double_buffer_bp"), |j| {
                        j.spread("tick", paired_overhead(cow, double, |r| r.tick.p50));
                        j.spread("snapshot", paired_overhead(cow, double, |r| r.snapshot.p50));
                        j.spread("hash", paired_overhead(cow, double, |r| r.hash.p50));
                        j.spread("cycle", paired_overhead(cow, double, RunResult::cycle_p50));
                        j.spread(
                            "peak",
                            paired_overhead(cow, double, |r| r.peak_bytes as u64),
                        );
                    });
                    j.array("implementations", |j| {
                        for runs in &cell.runs {
                            j.object(None, |j| {
                                j.string("implementation", runs[0].implementation);
                                j.spread("tick_p50_ns", spread(&series(runs, |r| r.tick.p50)));
                                j.spread(
                                    "snapshot_p50_ns",
                                    spread(&series(runs, |r| r.snapshot.p50)),
                                );
                                j.spread("hash_p50_ns", spread(&series(runs, |r| r.hash.p50)));
                                j.spread(
                                    "cycle_p50_ns",
                                    spread(&series(runs, RunResult::cycle_p50)),
                                );
                                j.spread(
                                    "peak_bytes",
                                    spread(&series(runs, |r| r.peak_bytes as u64)),
                                );
                                j.spread(
                                    "hash_ns_per_rehashed_leaf",
                                    spread(&series(runs, RunResult::hash_ns_per_rehashed_leaf)),
                                );
                            });
                        }
                    });
                });
            }
        });
    });
    json.text.push('\n');
    json.text
}

fn print_table(config: &Config, cells: &[Cell]) {
    println!(
        "{} repetitions, median of per-run p50 [min..max over repetitions]; overheads are paired per repetition",
        config.reps
    );
    println!(
        "{:>6} {:<14} {:<14} {:>9} {:>9} {:>9} {:>9} {:>7} {:>8}  {:<22} {:<22}",
        "chunk",
        "workload",
        "impl",
        "tick ms",
        "snap us",
        "hash ms",
        "cycle ms",
        "leaf %",
        "peak MiB",
        "tick vs vec",
        "cycle vs vec"
    );
    for cell in cells {
        let [vec, _, cow] = &cell.runs;
        for (index, runs) in cell.runs.iter().enumerate() {
            let first = &runs[0];
            let leaf_updates = first.leaves_total * config.ticks;
            let leaf_pct_x100 = first.leaves_rehashed_in_ticks * 10_000 / leaf_updates.max(1);
            let (tick_vs, cycle_vs) = if index == 2 {
                (
                    fmt_overhead(paired_overhead(cow, vec, |r| r.tick.p50)),
                    fmt_overhead(paired_overhead(cow, vec, RunResult::cycle_p50)),
                )
            } else {
                (String::new(), String::new())
            };
            println!(
                "{:>6} {:<14} {:<14} {:>9} {:>9} {:>9} {:>9} {:>7} {:>8}  {:<22} {:<22}",
                first.chunk_rows,
                first.workload.name(),
                first.implementation,
                fmt_ms(median(&series(runs, |r| r.tick.p50))),
                fmt_us(median(&series(runs, |r| r.snapshot.p50))),
                fmt_ms(median(&series(runs, |r| r.hash.p50))),
                fmt_ms(median(&series(runs, RunResult::cycle_p50))),
                format!("{}.{:02}", leaf_pct_x100 / 100, leaf_pct_x100 % 100),
                fmt_mib(median(&series(runs, |r| r.peak_bytes as u64))),
                tick_vs,
                cycle_vs,
            );
        }
        println!("{:>6} hashes match: {}", "", cell.hashes_match());
    }
    println!("(cycle = tick + snapshot + hash per tick; only the cow rows carry overhead columns)");
}

fn main() -> ExitCode {
    let config = match parse_args() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("error: {message}");
            eprintln!(
                "usage: cow_columns [--ticks N] [--seed S] [--out PATH] [--chunks A,B,C] \
                 [--reps N] [--warmup N] [--small]"
            );
            return ExitCode::from(2);
        }
    };

    let mut cells = Vec::new();
    for &chunk_rows in &config.chunks {
        for workload in [Workload::P10, Workload::P10Scattered, Workload::P100] {
            eprintln!("chunk {chunk_rows}, workload {} ...", workload.name());
            cells.push(measure_cell(&config, workload, chunk_rows));
        }
    }

    let text = write_json(&config, &cells);
    if let Err(error) = std::fs::write(&config.out, text) {
        eprintln!("error: cannot write {}: {error}", config.out);
        return ExitCode::FAILURE;
    }
    print_table(&config, &cells);
    println!("results written to {}", config.out);
    if cells.iter().all(Cell::hashes_match) {
        ExitCode::SUCCESS
    } else {
        eprintln!("error: implementations disagree on the final state hash");
        ExitCode::FAILURE
    }
}
