//! `bench`: time the simulation tick by tick.
//!
//! Runs the simulation headlessly, times every tick, and reports the median,
//! the 99th percentile, the longest tick and the throughput. With
//! `--budget-p99-ns` it fails (exit 8) when the 99th percentile is above the
//! budget: the regression gate for CI. Every system stage is timed too (the
//! per-tick numbers include the cost of that timing, which is two clock reads
//! per stage), and the chunks each tick changes are counted.

use clap::Args;
use parva_host::{HeadlessOptions, Stopwatch, Until, run_headless};
use schemars::JsonSchema;
use serde::Serialize;

use super::run::{
    ChunksOut, MAX_TICKS, MAX_YEARS, SystemTimeOut, TickTimeOut, chunks_out, length, sim_error,
    systems_out,
};
use super::{ContentArgs, ContentInfo, GameInfo, hash, load_content};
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
    /// Time per system stage, by system id then stage.
    pub systems: Vec<SystemTimeOut>,
    /// How many chunks of simulation state each tick changed.
    pub chunks: ChunksOut,
    /// World hash at the end (warm-up included).
    pub final_hash: String,
    /// The budget and whether it held; absent without `--budget-p99-ns`.
    pub budget: Option<BudgetOut>,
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
        if let Some(budget) = &self.budget {
            text.push_str(&format!(
                "\nbudget p99 <= {} ns: {}",
                budget.p99_ns,
                if budget.exceeded { "EXCEEDED" } else { "held" }
            ));
        }
        text
    }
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

    if args.warmup_ticks > 0 {
        run_headless(
            &mut sim,
            &HeadlessOptions::new(Until::Ticks(args.warmup_ticks)),
        )
        .map_err(|error| sim_error(&error))?;
    }
    let watch = Stopwatch::start();
    let report = run_headless(
        &mut sim,
        &HeadlessOptions::new(Until::Ticks(ticks)).measured(true),
    )
    .map_err(|error| sim_error(&error))?;
    let total_ns = parva_host::metrics::nanos(watch.elapsed());
    let time = report.metrics.tick_time;
    let ticks_per_second = if total_ns == 0 {
        0
    } else {
        u64::try_from(u128::from(report.ticks_run) * 1_000_000_000 / u128::from(total_ns))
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
            ticks: report.ticks_run,
            total_ns,
            ticks_per_second,
            tick_time: TickTimeOut {
                p50_ns: time.p50_ns,
                p99_ns: time.p99_ns,
                max_ns: time.max_ns,
                mean_ns: time.mean_ns,
            },
            systems: systems_out(&report.metrics),
            chunks: chunks_out(&report.metrics),
            final_hash: hash(report.final_hash),
            budget,
        },
        error,
    ))
}
