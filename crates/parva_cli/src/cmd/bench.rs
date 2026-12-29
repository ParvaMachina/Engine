//! `bench`: time the simulation tick by tick.
//!
//! Runs the simulation headlessly, times every tick, and reports the median,
//! the 99th percentile, the longest tick and the throughput. With
//! `--budget-p99-ns` it fails (exit 8) when the 99th percentile is above the
//! budget: the regression gate for CI. Every phase of the tick and every system
//! stage is timed too (the per-tick numbers include the cost of that timing,
//! which is two clock reads per phase and stage), the effects each tick applies
//! and the chunks it changes are counted, and the memory the state and the logs
//! hold at the end is reported.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use clap::Args;
use parva_host::metrics::{
    DurationStats, Metrics, MetricsSnapshot, RUN_SAMPLE_WINDOW, SystemTimer, SystemTimings, nanos,
};
use parva_host::{HeadlessOptions, Stopwatch, Until, run_headless, run_headless_with};
use parva_sim::{Boundary, Sim, Stage, SystemSpan, TickObserver, TickPhase};
use schemars::JsonSchema;
use serde::Serialize;

use super::memory::MemoryOut;
use super::run::{
    ChunksOut, MAX_TICKS, MAX_YEARS, RowFailuresOut, SystemTimeOut, TickTimeOut, add_row_failures,
    chunks_out, length, render_row_failures, row_failures, sim_error, systems_out,
};
use super::{ContentArgs, ContentInfo, GameInfo, ThreadsArgs, hash, load_content};
use crate::codes;
use crate::game::{DEFAULT_SCENARIO, Game, SimStart};
use crate::output::{CliError, Done, Render};

/// Arguments of `bench`.
#[derive(Args, Clone, Debug)]
pub struct BenchArgs {
    /// Simulated years to time (at most 10000).
    #[arg(
        long,
        conflicts_with = "ticks",
        required_unless_present = "ticks",
        value_parser = clap::value_parser!(u32).range(..=i64::from(MAX_YEARS))
    )]
    pub years: Option<u32>,
    /// Ticks to time (at most 4000000).
    #[arg(long, value_parser = clap::value_parser!(u64).range(..=MAX_TICKS))]
    pub ticks: Option<u64>,
    /// Ticks to run first, untimed (caches, allocator); at most 4000000.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(..=MAX_TICKS))]
    pub warmup_ticks: u64,
    /// World seed.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Scenario to start from.
    #[arg(long)]
    pub scenario: Option<String>,
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// The threads of the decide systems.
    #[command(flatten)]
    pub threads: ThreadsArgs,
    /// Fail when the 99th percentile tick time is above this many nanoseconds.
    #[arg(long, value_name = "NS")]
    pub budget_p99_ns: Option<u64>,
}

/// Result of `bench`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BenchResult {
    /// The game.
    pub game: GameInfo,
    /// The content the run used.
    pub content: ContentInfo,
    /// World seed.
    pub seed: u64,
    /// Scenario.
    pub scenario: String,
    /// Untimed ticks run first.
    pub warmup_ticks: u64,
    /// Ticks timed.
    pub ticks: u64,
    /// Wall time of the timed ticks, nanoseconds.
    pub total_ns: u64,
    /// Throughput of the timed ticks.
    pub ticks_per_second: u64,
    /// Tick time statistics.
    pub tick_time: TickTimeOut,
    /// Time per phase of the tick, in the order a tick runs them.
    pub phases: Vec<PhaseTimeOut>,
    /// Time per system stage, by system id then stage.
    pub systems: Vec<SystemTimeOut>,
    /// Effects applied per tick.
    pub effects: EffectsOut,
    /// How many chunks of simulation state each tick changed.
    pub chunks: ChunksOut,
    /// Memory at the end of the run (warm-up included).
    pub memory: MemoryOut,
    /// World hash at the end (warm-up included).
    pub final_hash: String,
    /// The budget and whether it held; absent without `--budget-p99-ns`.
    pub budget: Option<BudgetOut>,
    /// The row systems with rows that failed and were left out of their tick
    /// (warm-up included); empty when none did.
    pub row_failures: Vec<RowFailuresOut>,
}

/// Time statistics of one phase of the tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PhaseTimeOut {
    /// `commands`, `events`, `decide` (the snapshot and every decide system),
    /// `apply` (their effects), `exclusive`, `queue` (their commands queued),
    /// `invariants` or `hash`.
    pub phase: String,
    /// Ticks it ran in.
    pub runs: u64,
    /// Median, nanoseconds.
    pub p50_ns: u64,
    /// 99th percentile, nanoseconds.
    pub p99_ns: u64,
    /// Longest, nanoseconds.
    pub max_ns: u64,
    /// Mean, nanoseconds.
    pub mean_ns: u64,
}

/// Effects applied per tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EffectsOut {
    /// Effects applied over the whole run.
    pub total: u64,
    /// Median per tick.
    pub p50: u64,
    /// 99th percentile per tick.
    pub p99: u64,
    /// Most in one tick.
    pub max: u64,
    /// Mean per tick.
    pub mean: u64,
}

/// A performance budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BudgetOut {
    /// The limit on the 99th percentile, nanoseconds.
    pub p99_ns: u64,
    /// Whether the measured 99th percentile is above it.
    pub exceeded: bool,
}

impl Render for BenchResult {
    fn text(&self) -> String {
        let mut text = format!(
            "{} tick(s) in {} ns ({} ticks/s)\ntick time: p50 {} ns, p99 {} ns, max {} ns, mean {} ns\nfinal hash {}",
            self.ticks,
            self.total_ns,
            self.ticks_per_second,
            self.tick_time.p50_ns,
            self.tick_time.p99_ns,
            self.tick_time.max_ns,
            self.tick_time.mean_ns,
            self.final_hash,
        );
        for phase in &self.phases {
            text.push_str(&format!(
                "\n  phase {}: p50 {} ns, p99 {} ns, max {} ns",
                phase.phase, phase.p50_ns, phase.p99_ns, phase.max_ns
            ));
        }
        for system in &self.systems {
            text.push_str(&format!(
                "\n  {} {}: p50 {} ns, p99 {} ns, max {} ns ({} runs)",
                system.name, system.stage, system.p50_ns, system.p99_ns, system.max_ns, system.runs
            ));
        }
        text.push_str(&format!(
            "\nchunks changed per tick: p50 {}, p99 {}, max {} of {}",
            self.chunks.p50, self.chunks.p99, self.chunks.max, self.chunks.total
        ));
        text.push_str(&format!(
            "\neffects per tick: p50 {}, p99 {}, max {} ({} in all)",
            self.effects.p50, self.effects.p99, self.effects.max, self.effects.total
        ));
        text.push_str(&self.memory.text());
        if let Some(budget) = &self.budget {
            text.push_str(&format!(
                "\nbudget p99 <= {} ns: {}",
                budget.p99_ns,
                if budget.exceeded { "EXCEEDED" } else { "held" }
            ));
        }
        render_row_failures(&self.row_failures, &mut text);
        text
    }
}

/// What the observer hands back to the run.
#[derive(Debug)]
struct Phases {
    /// One collector per [`TickPhase::ALL`] entry.
    stats: Vec<DurationStats>,
    /// Wall time of the latest tick that completed, nanoseconds.
    last_tick_ns: u64,
}

/// Times the ticks and their phases, and passes the system boundaries on to the
/// host's timer. The simulation takes one observer, so this one does both.
struct BenchTimer {
    systems: SystemTimer,
    phases: Arc<Mutex<Phases>>,
    tick: Option<Stopwatch>,
    phase: Option<Stopwatch>,
    /// The phases of the running tick, taken into `phases` when it completes.
    pending: Vec<(TickPhase, u64)>,
}

impl TickObserver for BenchTimer {
    fn tick(&mut self, tick: u64, boundary: Boundary) {
        match boundary {
            Boundary::Begin => {
                self.pending.clear();
                self.systems.tick(tick, boundary);
                self.tick = Some(Stopwatch::start());
            }
            Boundary::End => {
                let took = self.tick.take().map(|watch| nanos(watch.elapsed()));
                self.systems.tick(tick, boundary);
                let mut phases = self.phases.lock().unwrap_or_else(PoisonError::into_inner);
                phases.last_tick_ns = took.unwrap_or(0);
                for (phase, took) in self.pending.drain(..) {
                    // `ALL` lists the phases in the order of the enum.
                    if let Some(stats) = phases.stats.get_mut(phase as usize) {
                        stats.record(took);
                    }
                }
            }
        }
    }

    fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
        match boundary {
            Boundary::Begin => self.phase = Some(Stopwatch::start()),
            Boundary::End => {
                if let Some(watch) = self.phase.take() {
                    self.pending.push((phase, nanos(watch.elapsed())));
                }
            }
        }
    }

    fn system(&mut self, system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        self.systems.system(system, name, stage, boundary);
    }

    fn decide_span(&mut self, system: u32, name: &'static str) -> Option<Box<dyn SystemSpan>> {
        self.systems.decide_span(system, name)
    }
}

/// What the timed part of a run measured.
struct Measured {
    ticks_run: u64,
    final_hash: u64,
    total_ns: u64,
    metrics: MetricsSnapshot,
    phases: Vec<PhaseTimeOut>,
    effects: EffectsOut,
}

/// Runs `ticks` timed ticks.
fn measure(sim: &mut Sim, ticks: u64) -> Result<Measured, CliError> {
    let timings = SystemTimings::new(RUN_SAMPLE_WINDOW);
    let phases = Arc::new(Mutex::new(Phases {
        stats: vec![DurationStats::with_window(RUN_SAMPLE_WINDOW); TickPhase::ALL.len()],
        last_tick_ns: 0,
    }));
    let mut metrics = Metrics::for_run().with_systems(timings.clone());
    metrics.prime_chunks(sim.world().chunk_hashes());
    sim.set_observer(Box::new(BenchTimer {
        systems: timings.observer(),
        phases: Arc::clone(&phases),
        tick: None,
        phase: None,
        pending: Vec::new(),
    }));
    let mut effects = DurationStats::with_window(RUN_SAMPLE_WINDOW);
    let mut effects_total = 0u64;
    let watch = Stopwatch::start();
    let report = run_headless_with(
        sim,
        &HeadlessOptions::new(Until::Ticks(ticks)),
        |sim, report| {
            let took = phases
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_tick_ns;
            metrics.record_tick(report, Duration::from_nanos(took));
            metrics.record_chunks(sim.world().chunk_hashes());
            effects.record(u64::from(report.effects_applied));
            effects_total += u64::from(report.effects_applied);
        },
    );
    let total_ns = nanos(watch.elapsed());
    sim.take_observer();
    let report = report.map_err(|error| sim_error(&error))?;
    let phases = phases.lock().unwrap_or_else(PoisonError::into_inner);
    let effects = effects.count_summary();
    Ok(Measured {
        ticks_run: report.ticks_run,
        final_hash: report.final_hash,
        total_ns,
        metrics: metrics.snapshot(),
        phases: TickPhase::ALL
            .iter()
            .zip(&phases.stats)
            .map(|(phase, stats)| {
                let time = stats.summary();
                PhaseTimeOut {
                    phase: phase.name().to_owned(),
                    runs: time.count,
                    p50_ns: time.p50_ns,
                    p99_ns: time.p99_ns,
                    max_ns: time.max_ns,
                    mean_ns: time.mean_ns,
                }
            })
            .collect(),
        effects: EffectsOut {
            total: effects_total,
            p50: effects.p50,
            p99: effects.p99,
            max: effects.max,
            mean: effects.mean,
        },
    })
}

/// Runs `bench`.
pub fn run(game: &dyn Game, args: &BenchArgs) -> Done<BenchResult> {
    match execute(game, args) {
        Ok((result, error)) => match error {
            Some(error) => Done::failed_with(result, error),
            None => Done::ok(result),
        },
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &BenchArgs) -> Result<(BenchResult, Option<CliError>), CliError> {
    let loaded = load_content(game, &args.content)?;
    let scenario = args.scenario.as_deref().unwrap_or(DEFAULT_SCENARIO);
    let mut sim = game
        .build_sim(&loaded.db, args.seed, SimStart::New { scenario })
        .map_err(|error| {
            CliError::new(
                codes::GAME_SETUP,
                format!("building the simulation: {error}"),
            )
        })?;
    let ticks = length(&sim, args.years, args.ticks)?;
    args.threads.apply_to(&mut sim)?;

    // A benchmark that fails has no result: its error says which rows failed.
    let failed = |sim: &Sim, mut error: CliError| {
        add_row_failures(&mut error, &row_failures(sim));
        error
    };
    if args.warmup_ticks > 0 {
        let options = HeadlessOptions::new(Until::Ticks(args.warmup_ticks));
        if let Err(error) = run_headless(&mut sim, &options) {
            return Err(failed(&sim, sim_error(&error)));
        }
    }
    let measured = match measure(&mut sim, ticks) {
        Ok(measured) => measured,
        Err(error) => return Err(failed(&sim, error)),
    };
    let total_ns = measured.total_ns;
    let time = measured.metrics.tick_time;
    let ticks_per_second = if total_ns == 0 {
        0
    } else {
        u64::try_from(u128::from(measured.ticks_run) * 1_000_000_000 / u128::from(total_ns))
            .unwrap_or(u64::MAX)
    };
    let budget = args.budget_p99_ns.map(|limit| BudgetOut {
        p99_ns: limit,
        exceeded: time.p99_ns > limit,
    });
    let error = budget.filter(|budget| budget.exceeded).map(|budget| {
        CliError::new(
            codes::BENCH_BUDGET,
            format!(
                "the 99th percentile tick time is {} ns, above the budget of {} ns",
                time.p99_ns, budget.p99_ns
            ),
        )
    });
    Ok((
        BenchResult {
            game: GameInfo::of(game),
            content: ContentInfo::of(&loaded.db),
            seed: args.seed,
            scenario: scenario.to_owned(),
            warmup_ticks: args.warmup_ticks,
            ticks: measured.ticks_run,
            total_ns,
            ticks_per_second,
            tick_time: TickTimeOut {
                p50_ns: time.p50_ns,
                p99_ns: time.p99_ns,
                max_ns: time.max_ns,
                mean_ns: time.mean_ns,
            },
            phases: measured.phases,
            systems: systems_out(&measured.metrics),
            effects: measured.effects,
            chunks: chunks_out(&measured.metrics),
            memory: MemoryOut::of_sim(&sim.memory()),
            final_hash: hash(measured.final_hash),
            budget,
            row_failures: row_failures(&sim),
        },
        error,
    ))
}
