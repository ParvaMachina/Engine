//! The worker threads of a parallel Decide phase (ADR-009, [`Sim::set_threads`]).
//!
//! Only decide systems run here, and the rows of row systems: they read the
//! tick's snapshot and write nothing but their own effect sink. Nothing that
//! depends on which of them finishes first is kept: the results come back in the
//! order the jobs were given.
//!
//! Handing work to the workers and waiting for it has a price of its own, so a
//! tick goes to them only when there is work to run beside the largest system
//! ([`worth_dispatching`]). That is judged from the state alone, never from a
//! clock, and either way gives the same results.
//!
//! The workers only ever **try** the phase. When a system fails or panics, the
//! results are thrown away and the tick runs the phase again on its own thread,
//! the sequential way. The error, the panic message (and whatever a panic hook
//! reads from the thread it runs on) and what the observer is told are therefore
//! those of a simulation on one thread, without a second copy of that logic.
//! The one exception is a row of a row system that panics outside strict mode:
//! the system catches it and goes on, so the worker reports it itself
//! ([`report_panics`]) and the phase does not run again.
//!
//! The rows of one run of a row system are split across the workers too
//! ([`worth_splitting`]), whether its system runs on a worker or on the caller's
//! thread, and what they emitted is put together in row order. In strict mode a
//! row that fails there runs again, so that the run ends at the first failing
//! row as on one thread: with its phase when the system is on a worker, and one
//! after the other with the other rows when it is on the caller's thread. A phase
//! that is run again splits nothing.
//!
//! [`Sim::set_threads`]: crate::Sim::set_threads

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};

/// What the name of every worker thread of a simulation begins with. A tool
/// that must keep its error stream quiet tells the workers' panics by it: a row
/// of a row system that panics on one is reported there, where it happens.
pub const WORKER_THREAD_PREFIX: &str = "parva-decide-";

/// The most threads [`Sim::set_threads`](crate::Sim::set_threads) takes.
pub const MAX_THREADS: u32 = 256;

/// The rows the workers need to be worth it (see [`worth_dispatching`] and
/// [`worth_splitting`]). Waiting for them costs tens to hundreds of
/// microseconds; reading this many rows costs about as much.
pub(crate) const MIN_SIDE_ROWS: u64 = 16_384;

/// Whether a tick goes to the workers. `rows` is, for every due decide system,
/// the rows of the tables it declares (its share of them when staggered). What
/// can run beside the largest system is what is left without it, and it has to
/// reach `threshold` ([`MIN_SIDE_ROWS`] unless a test lowered it). With one
/// system there is nothing beside it.
pub(crate) fn worth_dispatching(rows: impl Iterator<Item = u64>, threshold: u64) -> bool {
    let (systems, total, largest) =
        rows.fold((0usize, 0u64, 0u64), |(systems, total, largest), rows| {
            (systems + 1, total.saturating_add(rows), largest.max(rows))
        });
    systems > 1 && total - largest >= threshold
}

/// Whether the rows of one run of a row system are split across the workers.
/// Like [`worth_dispatching`] it counts rows and never reads a clock: `rows` are
/// the rows this run decides for, and `declared` the live rows of the tables the
/// system declares, all of them, whatever the run's share. What one row costs
/// grows with what it reads, so the rows of a system over small tables stay on
/// one thread.
pub(crate) fn worth_splitting(rows: usize, declared: u64, threshold: u64) -> bool {
    rows > 1 && declared >= threshold
}

/// The stack of a worker: what a main thread usually has, so that a system does
/// not run out of stack only because it runs on a worker.
const WORKER_STACK: usize = 8 * 1024 * 1024;

/// Why [`Sim::set_threads`](crate::Sim::set_threads) refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ThreadsError {
    /// The number is not in `1..=`[`MAX_THREADS`].
    #[error("{0} threads is outside 1..={MAX_THREADS}")]
    OutOfRange(u32),
    /// The operating system did not give the threads.
    #[error("the worker threads could not be started: {0}")]
    Spawn(String),
}

thread_local! {
    /// Whether this thread is trying a system whose panic will be raised again.
    static TRYING: Cell<bool> = const { Cell::new(false) };
}

static HOOK: Once = Once::new();

/// Keeps a panic of a tried system from being reported twice: the tick raises
/// it again on its own thread, where the report belongs.
fn silence_tries() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Without unwinding there is no second run: the report must be now.
            let again = cfg!(panic = "unwind") && TRYING.try_with(Cell::get).unwrap_or(false);
            if !again {
                previous(info);
            }
        }));
    });
}

/// Runs `run` with the panics it raises reported (`silent` false) or not.
fn trying<R>(silent: bool, run: impl FnOnce() -> R) -> R {
    let was = TRYING.replace(silent);
    let result = run();
    TRYING.set(was);
    result
}

/// Runs `run` with its panics reported where they are raised, on a worker too:
/// for a call that catches its own panics and is not run again.
pub(crate) fn report_panics<R>(run: impl FnOnce() -> R) -> R {
    trying(false, run)
}

/// Runs `run`; `None` when it fails or panics.
fn attempt<R>(run: impl FnOnce() -> Option<R>) -> Option<R> {
    let was = TRYING.replace(true);
    let result = catch_unwind(AssertUnwindSafe(run));
    TRYING.set(was);
    result.ok().flatten()
}

/// The pool of one simulation.
pub(crate) struct Workers {
    pool: ThreadPool,
}

impl Workers {
    /// A pool of `threads` threads.
    pub(crate) fn new(threads: u32) -> Result<Workers, ThreadsError> {
        silence_tries();
        let pool = ThreadPoolBuilder::new()
            .num_threads(usize::try_from(threads).unwrap_or(usize::MAX))
            .stack_size(WORKER_STACK)
            .thread_name(|index| format!("{WORKER_THREAD_PREFIX}{index}"))
            .build()
            .map_err(|error| ThreadsError::Spawn(error.to_string()))?;
        Ok(Workers { pool })
    }

    pub(crate) fn threads(&self) -> u32 {
        u32::try_from(self.pool.current_num_threads()).unwrap_or(u32::MAX)
    }

    /// Runs `run` on every job, each one a task of its own, and returns the
    /// results in the order of the jobs; `None` in the place of a job that
    /// failed or panicked.
    pub(crate) fn try_all<J: Send, R: Send>(
        &self,
        jobs: &mut [J],
        run: impl Fn(&mut J) -> Option<R> + Sync,
    ) -> Vec<Option<R>> {
        self.pool.install(|| {
            jobs.par_iter_mut()
                .with_max_len(1)
                .map(|job| attempt(|| run(job)))
                .collect()
        })
    }

    /// Runs `run` on every job, side by side, and returns the results in the
    /// order of the jobs. `run` catches what its jobs raise; with `silent` such a
    /// panic is not reported, because the caller runs the job again itself. It
    /// may be called on a worker of the pool, which then takes its share.
    pub(crate) fn run_all<J: Send, R: Send>(
        &self,
        jobs: Vec<J>,
        silent: bool,
        run: impl Fn(J) -> R + Sync,
    ) -> Vec<R> {
        self.pool.install(|| {
            jobs.into_par_iter()
                .with_max_len(1)
                .map(|job| trying(silent, || run(job)))
                .collect()
        })
    }
}

/// Where a row system may split its rows, and from which size
/// ([`worth_splitting`]).
#[derive(Clone, Copy)]
pub(crate) struct RowSplit<'a> {
    pub(crate) workers: &'a Workers,
    pub(crate) threshold: u64,
    /// Whether the system is itself tried on a worker: a failure then runs the
    /// whole phase again, and its rows need no second run of their own.
    pub(crate) tried: bool,
}
