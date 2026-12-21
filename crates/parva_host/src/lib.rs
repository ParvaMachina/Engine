//! Run host: simulation thread, command queue, speed control, snapshot publishing and the headless runner (layer 3).
//!
//! The host is what runs a simulation. It owns no game rules; it takes a
//! finished [`Sim`](parva_sim::Sim) and drives it.
//!
//! - [`Host`] runs frames: it moves queued commands into the simulation, runs
//!   the ticks the elapsed time is worth within a per-frame tick budget and a
//!   catch-up limit ([`speed`]), and publishes a snapshot ([`publish`]) and
//!   metrics ([`metrics`]).
//! - [`Session`] is a host on its own thread, paced by wall time. Its
//!   [`HostView`] is what a UI or an AI holds: it submits commands
//!   ([`queue`]: `Busy` when the queue is full, `Denied` with an explanation
//!   when pre-validation refuses), reads the newest snapshot without ever
//!   blocking the simulation, and sees metrics and status.
//! - [`run_headless`] steps a simulation to a target tick without waiting for a
//!   clock: the batch runner for tools, tests and the command line.
//!
//! - [`Timeline`] (a development tool) keeps keyframes and the commands that ran,
//!   so [`Host::seek`] can put the simulation at an earlier tick and replay forward
//!   to the same hash a direct run reaches.
//!
//! None of these lets wall time reach the simulation. Pacing, metrics and
//! budgets are host concerns; the state hash depends only on the seed, the
//! content and the commands (ADR-010).
//!
//! Logging goes through `tracing`; scopes for a profiler go through `profiling`
//! (`host::frame`, `sim::step`, `host::publish`).
//!
//! The crate root enforces the determinism rules of ADR-010 for arithmetic;
//! the only clock lives in [`metrics::Stopwatch`].
//!
//! # Metrics
//!
//! Tick time, time per system stage ([`SystemTimings`], fed by a
//! [`TickObserver`](parva_sim::TickObserver) the host installs), queue depth and
//! the number of chunks that changed ([`CountStats`], from
//! [`ChunkHashes`](parva_sim::ChunkHashes)) are all measured by the host. The
//! simulation only reports where each system's work begins and ends.

#![deny(clippy::float_arithmetic)]

pub mod headless;
pub mod metrics;
pub mod publish;
pub mod queue;
pub mod session;
pub mod speed;
pub mod timeline;

pub use headless::{
    HeadlessError, HeadlessOptions, HeadlessReport, Until, run_headless, run_headless_with,
};
pub use metrics::{
    CountStats, DurationStats, Metrics, MetricsSnapshot, Stopwatch, SystemTimeStats, SystemTimer,
    SystemTimings, TimeStats,
};
pub use publish::{Published, SnapshotReader};
pub use queue::{CommandSender, Receipt, Refusal, SubmitError};
pub use session::{
    FrameReport, HaltReason, Host, HostConfig, HostError, HostView, Session, Status,
};
pub use speed::{MAX_TICKS_PER_SECOND, Pacer, PacerLimits, Speed};
pub use timeline::{
    DEFAULT_KEYFRAME_BUDGET, DEFAULT_KEYFRAME_INTERVAL, DEFAULT_RECENT_WINDOW, SeekError,
    SeekReport, Timeline, TimelineConfig, TimelineError, TimelineStats,
};
