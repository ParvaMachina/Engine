//! The headless runner: run a simulation to a target tick without waiting for
//! any clock.
//!
//! [`run_headless`] steps the simulation back to back. It needs no window, no
//! pacing and, unless [`HeadlessOptions::measure`] asks for timings, no clock at
//! all. Its result is the simulation's own: the same seed, content and commands
//! give the same hash at the same tick whether they run here, in a [`Session`]
//! at 1 tick per second, or on another machine (ADR-010).
//!
//! Runs are independent: the function takes the simulation by `&mut` and keeps
//! no global state, so any number of them can run in one process, on any
//! number of threads.
//!
//! [`Session`]: crate::Session

use std::panic::{AssertUnwindSafe, catch_unwind};

use parva_sim::{Sim, TickError, TickReport};

use crate::metrics::{Metrics, MetricsSnapshot, RUN_SAMPLE_WINDOW, Stopwatch, SystemTimings};

/// Where a headless run stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Until {
    /// When the simulation is at this tick (ticks completed). A simulation
    /// already there runs nothing.
    Tick(u64),
    /// After this many more ticks.
    Ticks(u64),
}

/// Settings of a headless run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadlessOptions {
    /// Where to stop.
    pub until: Until,
    /// Whether to time every tick. Off, the run reads no clock at all.
    pub measure: bool,
}

impl HeadlessOptions {
    /// Run until `until`, untimed.
    pub fn new(until: Until) -> HeadlessOptions {
        HeadlessOptions {
            until,
            measure: false,
        }
    }

    /// The same options with timing switched on or off.
    #[must_use]
    pub fn measured(mut self, measure: bool) -> HeadlessOptions {
        self.measure = measure;
        self
    }
}

/// What a headless run did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessReport {
    /// The tick the run started at.
    pub start_tick: u64,
    /// The tick it ended at.
    pub end_tick: u64,
    /// Ticks run.
    pub ticks_run: u64,
    /// The world hash at the end.
    pub final_hash: u64,
    /// Counters of the run; `tick_time` is filled only when the run was measured.
    pub metrics: MetricsSnapshot,
}

/// Why a headless run stopped early. The simulation keeps its command and hash
/// logs, so the failure can be recorded as a replay.
#[derive(Debug, thiserror::Error)]
pub enum HeadlessError {
    /// A tick returned an error.
    #[error("tick {tick} failed: {source}")]
    Tick {
        /// The tick that failed.
        tick: u64,
        /// The error.
        source: TickError,
    },
    /// A tick panicked.
    #[error("tick {tick} panicked: {message}")]
    Panic {
        /// The tick that panicked.
        tick: u64,
        /// The panic message.
        message: String,
    },
}

impl HeadlessError {
    /// The tick the run failed at.
    pub fn tick(&self) -> u64 {
        match self {
            HeadlessError::Tick { tick, .. } | HeadlessError::Panic { tick, .. } => *tick,
        }
    }
}

/// Runs `sim` to the target of `options`.
pub fn run_headless(
    sim: &mut Sim,
    options: &HeadlessOptions,
) -> Result<HeadlessReport, HeadlessError> {
    run_headless_with(sim, options, |_, _| {})
}

/// As [`run_headless`], calling `after_tick` with the simulation and the report
/// of every tick: how a tool records a trace without a second pass.
pub fn run_headless_with<F>(
    sim: &mut Sim,
    options: &HeadlessOptions,
    mut after_tick: F,
) -> Result<HeadlessReport, HeadlessError>
where
    F: FnMut(&Sim, &TickReport),
{
    let start_tick = sim.tick();
    let target = match options.until {
        Until::Tick(tick) => tick,
        Until::Ticks(ticks) => start_tick.saturating_add(ticks),
    };
    let mut metrics = Metrics::for_run();
    // A measured run times every system stage and counts the chunks each tick
    // changes. The previous observer, if any, is put back afterwards.
    let mut previous_observer = None;
    if options.measure {
        let timings = SystemTimings::new(RUN_SAMPLE_WINDOW);
        previous_observer = sim.set_observer(Box::new(timings.observer()));
        metrics = metrics.with_systems(timings);
        metrics.prime_chunks(sim.world().chunk_hashes());
    }
    tracing::info!(
        start_tick,
        target,
        measure = options.measure,
        "headless run"
    );

    let outcome = step_to(sim, target, options.measure, &mut metrics, &mut after_tick);

    if options.measure {
        sim.take_observer();
        if let Some(previous) = previous_observer {
            sim.set_observer(previous);
        }
    }
    outcome?;
    Ok(HeadlessReport {
        start_tick,
        end_tick: sim.tick(),
        ticks_run: sim.tick() - start_tick,
        final_hash: sim.world().hash(),
        metrics: metrics.snapshot(),
    })
}

fn step_to<F>(
    sim: &mut Sim,
    target: u64,
    measure: bool,
    metrics: &mut Metrics,
    after_tick: &mut F,
) -> Result<(), HeadlessError>
where
    F: FnMut(&Sim, &TickReport),
{
    while sim.tick() < target {
        profiling::scope!("sim::step");
        let timer = measure.then(Stopwatch::start);
        let outcome = catch_unwind(AssertUnwindSafe(|| sim.step()));
        let took = timer.map(|timer| timer.elapsed());
        let tick = sim.tick();
        match outcome {
            Ok(Ok(report)) => {
                match took {
                    Some(took) => {
                        metrics.record_tick(&report, took);
                        metrics.record_chunks(sim.world().chunk_hashes());
                    }
                    None => metrics.record_tick_untimed(&report),
                }
                after_tick(sim, &report);
            }
            Ok(Err(source)) => {
                tracing::error!(tick, error = %source, "headless run failed");
                return Err(HeadlessError::Tick { tick, source });
            }
            Err(payload) => {
                let message = crate::session::panic_message(payload.as_ref());
                tracing::error!(tick, %message, "headless run panicked");
                return Err(HeadlessError::Panic { tick, message });
            }
        }
    }
    Ok(())
}
