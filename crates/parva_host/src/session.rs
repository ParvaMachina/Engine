//! The run host: [`Host`] drives a simulation frame by frame, [`Session`] runs a
//! host on its own thread.
//!
//! # One frame
//!
//! A frame is the unit of host work and the only place where wall time enters:
//! the caller says how much time passed ([`Host::frame`]), nothing else reads a
//! clock for pacing. In a frame the host
//!
//! 1. hands the queued commands to the simulation (they apply at the next tick
//!    boundary, in `(tick, issuer, seq)` order);
//! 2. asks the [`Pacer`] how many ticks the elapsed time is worth, plus any
//!    explicit [`Host::step`] requests, and runs at most
//!    [`HostConfig::max_ticks_per_frame`] of them, stopping early when
//!    [`HostConfig::frame_budget`] of wall time is spent;
//! 3. publishes a snapshot and the metrics.
//!
//! The simulation never learns how long a frame took. A session at any speed,
//! and a [`run_headless`](crate::run_headless) run, give the same hash at the
//! same tick.
//!
//! # Failure
//!
//! A tick error or a panic inside a tick halts the host ([`Status::Halted`]):
//! no more ticks run and submissions answer [`SubmitError::Halted`]. A failed
//! tick leaves the world half-applied, so the frame that halted publishes
//! nothing: readers keep the last published snapshot, a complete tick boundary
//! at most one frame (`max_ticks_per_frame`) behind the failure. The process
//! survives (D1 of the architecture); the command and hash logs of the
//! simulation reproduce the failure and are reachable through [`Session::stop`].
//!
//! The host keeps no copy of the world to go back to. A halted simulation is
//! neither published nor saved; recovery uses the last state that was
//! published, a complete boundary, plus the commands the simulation ran after
//! it. With [`Host::enable_recovery`] the host writes that as a crash bundle
//! (see [`recovery`](crate::recovery)) the moment a tick fails.
//!
//! # Pausing for the player
//!
//! A host with a [`PauseCondition`] ([`Host::set_pause_condition`]) pauses itself at the tick
//! something new waits in the world, and runs none after it; see [`pause`](crate::pause).
//!
//! # Saving
//!
//! With a [`SaveContext`] ([`Host::set_save_context`]) a host writes files:
//! autosaves with rotation ([`Host::enable_autosave`]), a save on request that
//! a thread of its own writes while the simulation runs on
//! ([`Host::save_in_background`]), and the exit save of a clean shutdown
//! ([`Session::exit`]); see [`autosave`](crate::autosave).
//!
//! # The timeline
//!
//! A host can keep a [`Timeline`] ([`Host::enable_timeline`]), a development
//! tool: keyframes and the commands that ran, so that [`Host::seek`] (or
//! [`Session::seek`]) puts the simulation at any earlier tick, pauses it, and
//! publishes the state it reached. Seeking also recovers from a halt: the
//! simulation is put back at a consistent state and the host runs again. Running
//! on from a rewound state re-lives the recorded history; a new command ends it
//! (the timeline forks). Without a timeline none of this costs anything.

use std::collections::{BTreeSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use arc_swap::ArcSwap;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use parva_save::SimResume;
use parva_sim::{Command, CommandOutcome, CommandRecord, Issuer, Sim, TickReport};

use crate::autosave::{
    AutosaveConfig, AutosaveState, BackgroundSaver, Outcomes, SaveJob, SaveKind, SaveOutcome,
    autosave_file_name, exit_save_path, push_outcome,
};
use crate::build_id::BuildId;
use crate::config::EngineConfig;
use crate::dirs::UserDirs;
use crate::mode::{Mode, ModeError};
use crate::pause::{Hold, PauseCondition, PauseMemory};
use crate::persist::{PersistError, SaveContext};
use crate::recovery::{self, Boundary, CrashBundle, RecoveryConfig};

use crate::fault::{FaultKind, FaultPlan, FaultSlot, SaveStall};
use crate::metrics::{Metrics, MetricsSnapshot, SAMPLE_WINDOW, Stopwatch, SystemTimings};
use crate::publish::{Published, Publisher, SnapshotReader};
use crate::queue::{CommandSender, Gate, QueuedCommand, Receipt, Refusal, SubmitError, queue};
use crate::speed::{MAX_TICKS_PER_SECOND, Pacer, PacerLimits, Speed};
use crate::swap::{SwapError, SwapLog, SwapReport, SwapRequest};
use crate::timeline::{SeekError, SeekReport, Timeline, TimelineConfig, TimelineError};

/// How long an idle (paused or halted) session thread sleeps between frames.
const IDLE_WAIT: Duration = Duration::from_millis(50);

/// Settings of a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    /// Speed at the start.
    pub speed: Speed,
    /// Time between frames of a [`Session`] thread while it runs.
    pub frame_interval: Duration,
    /// Wall time one frame may spend running ticks before it yields.
    pub frame_budget: Duration,
    /// Most ticks one frame runs.
    pub max_ticks_per_frame: u32,
    /// Most owed ticks kept when the host falls behind; the rest are dropped.
    pub max_catch_up_ticks: u32,
    /// Commands the queue holds before submissions answer `Busy`.
    pub command_capacity: usize,
    /// Refusals kept for [`HostView::take_refusals`]; the oldest are dropped.
    pub refusal_log_capacity: usize,
    /// Whether to time every system stage (two clock reads per stage per tick).
    pub time_systems: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        HostConfig {
            speed: Speed::Paused,
            frame_interval: Duration::from_millis(4),
            frame_budget: Duration::from_millis(8),
            max_ticks_per_frame: 16,
            max_catch_up_ticks: 64,
            command_capacity: 1024,
            refusal_log_capacity: 256,
            time_systems: true,
        }
    }
}

impl HostConfig {
    fn check(&self) -> Result<(), HostError> {
        let invalid = |reason: &'static str| Err(HostError::InvalidConfig(reason));
        if self.command_capacity == 0 {
            return invalid("command_capacity must be at least 1");
        }
        if self.max_ticks_per_frame == 0 {
            return invalid("max_ticks_per_frame must be at least 1");
        }
        if self.max_catch_up_ticks == 0 {
            return invalid("max_catch_up_ticks must be at least 1");
        }
        if let Speed::Running { ticks_per_second } = self.speed
            && !(1..=MAX_TICKS_PER_SECOND).contains(&ticks_per_second)
        {
            return invalid("speed is outside 1..=MAX_TICKS_PER_SECOND ticks per second");
        }
        if self.frame_interval.is_zero() {
            return invalid("frame_interval must not be zero");
        }
        Ok(())
    }
}

/// Errors of starting, controlling or stopping a host.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// A setting is out of range.
    #[error("invalid host configuration: {0}")]
    InvalidConfig(&'static str),
    /// The simulation thread could not be started.
    #[error("could not start the simulation thread: {0}")]
    Spawn(#[source] std::io::Error),
    /// The session's thread is gone, so the request had no effect.
    #[error("the session is shut down")]
    Closed,
    /// The session's thread died outside a tick, so the simulation is lost.
    #[error("the simulation thread panicked outside a tick")]
    ThreadPanicked,
    /// The timeline could not be set up.
    #[error(transparent)]
    Timeline(#[from] TimelineError),
    /// Saving or recovery could not be set up.
    #[error(transparent)]
    Persist(#[from] PersistError),
    /// A development tool was asked for in release mode.
    #[error(transparent)]
    DevOnly(#[from] ModeError),
    /// A read of the running host ([`Session::inspect`]) did not give an answer: the thread did not
    /// get to it in time, or the reading code panicked. The session itself is unaffected.
    #[error("a read of the host failed: {0}")]
    Inspect(String),
}

/// Why a host halted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HaltReason {
    /// A tick returned an error.
    TickFailed {
        /// The tick that failed.
        tick: u64,
        /// The error, as text.
        message: String,
    },
    /// A tick panicked.
    Panicked {
        /// The tick that panicked.
        tick: u64,
        /// The panic message.
        message: String,
    },
}

/// What a host is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Waiting: no ticks run unless stepped.
    Paused,
    /// Running ticks at the configured speed.
    Running,
    /// Paused by the host itself because something new waits ([`PauseCondition`]); setting
    /// the speed ends it.
    Held(Hold),
    /// Stopped by an error; see [`HaltReason`].
    Halted(HaltReason),
}

/// What one [`Host::frame`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameReport {
    /// Ticks run.
    pub ticks_run: u32,
    /// Whether a new snapshot was published.
    pub published: bool,
    /// Whether the frame stopped early because its time budget was spent.
    pub over_budget: bool,
    /// Ticks dropped by the catch-up limit.
    pub dropped_ticks: u64,
}

#[derive(Debug)]
struct Shared {
    metrics: ArcSwap<MetricsSnapshot>,
    status: ArcSwap<Status>,
    /// The speed in force, see [`HostView::speed`].
    speed: ArcSwap<Speed>,
    refusals: Mutex<VecDeque<Refusal>>,
    /// What the last [`Session::seek`] came to, until somebody takes it.
    seek: Mutex<Option<Result<SeekReport, SeekError>>>,
    /// What became of the last crash bundle, until somebody takes it.
    crash: Mutex<Option<Result<CrashBundle, PersistError>>>,
    /// The background saves that finished and have not been taken.
    saves: Outcomes,
    /// What became of the content swaps asked of the thread, until somebody takes them.
    swaps: Mutex<VecDeque<Result<SwapReport, SwapError>>>,
}

/// Everything a thread other than the host's can do with a running host:
/// submit commands, read snapshots, metrics, status and refusals. Cheap to clone.
#[derive(Clone, Debug)]
pub struct HostView {
    sender: CommandSender,
    reader: SnapshotReader,
    shared: Arc<Shared>,
}

impl HostView {
    /// The command sender.
    pub fn sender(&self) -> &CommandSender {
        &self.sender
    }

    /// Pre-validates `command` and queues it for the next tick boundary.
    pub fn submit<C: Command>(
        &self,
        issuer: Issuer,
        seq: u64,
        command: C,
    ) -> Result<Receipt, SubmitError> {
        self.sender.submit(issuer, seq, command)
    }

    /// Checks `command` against the latest snapshot without queueing it.
    pub fn can_submit<C: Command>(&self, issuer: Issuer, command: &C) -> Result<(), SubmitError> {
        self.sender.can_submit(issuer, command)
    }

    /// The newest published state.
    pub fn latest(&self) -> Arc<Published> {
        self.reader.latest()
    }

    /// A reader of published snapshots, for handing to a UI thread.
    pub fn reader(&self) -> SnapshotReader {
        self.reader.clone()
    }

    /// The metrics of the last frame.
    pub fn metrics(&self) -> MetricsSnapshot {
        (**self.shared.metrics.load()).clone()
    }

    /// What the host is doing.
    pub fn status(&self) -> Status {
        (**self.shared.status.load()).clone()
    }

    /// The speed the host is set to: what [`Host::set_speed`] or [`Session::set_speed`] asked for
    /// last, or [`Speed::Paused`] once a seek has landed or the host has held itself
    /// ([`Status::Held`]), since both pause the host. A halted host keeps the speed it was set
    /// to. A [`Session::set_speed`] shows here as soon as it returns, while [`HostView::status`]
    /// may still say [`Status::Held`] until the thread has carried it out; a seek and a hold show
    /// when the thread has carried them out.
    pub fn speed(&self) -> Speed {
        **self.shared.speed.load()
    }

    /// Takes what the last [`Session::seek`] came to (`None` while it has not
    /// finished, or when there was none).
    pub fn take_seek_result(&self) -> Option<Result<SeekReport, SeekError>> {
        self.shared
            .seek
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Takes what became of the content swaps asked of the session
    /// ([`Session::swap_content`]), oldest first: the report of each one that was
    /// applied, or why it was not.
    pub fn take_swap_results(&self) -> Vec<Result<SwapReport, SwapError>> {
        self.shared
            .swaps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Takes what became of the crash bundle of a failed tick: the bundle that
    /// was written, or why none could be (`None` when no tick failed since the
    /// last call, or the host has no recovery, see [`Host::enable_recovery`]).
    pub fn take_crash_report(&self) -> Option<Result<CrashBundle, PersistError>> {
        self.shared
            .crash
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Takes the background saves that finished since the last call (written or
    /// failed), oldest first.
    pub fn take_save_outcomes(&self) -> Vec<SaveOutcome> {
        self.shared
            .saves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Takes the commands the simulation refused after the host accepted them
    /// (duplicate or stale `(issuer, seq)`, its own queue full), oldest first.
    pub fn take_refusals(&self) -> Vec<Refusal> {
        let mut log = self
            .shared
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        log.drain(..).collect()
    }
}

/// Drives a simulation frame by frame. See the [module docs](self).
pub struct Host {
    pub(crate) sim: Sim,
    config: HostConfig,
    pacer: Pacer,
    steps_pending: u64,
    commands: Receiver<QueuedCommand>,
    gate: Gate,
    publisher: Publisher,
    metrics: Metrics,
    shared: Arc<Shared>,
    halted: Arc<AtomicBool>,
    view: HostView,
    /// Whether the simulation's observer is this host's own.
    timed: bool,
    pub(crate) timeline: Option<Timeline>,
    fault: FaultSlot,
    pub(crate) context: Option<Arc<SaveContext>>,
    recovery: Option<RecoveryState>,
    autosave: Option<AutosaveState>,
    saver: BackgroundSaver,
    save_stall: Option<SaveStall>,
    pub(crate) mode: Mode,
    pub(crate) swaps: SwapLog,
    pub(crate) build_id: Option<String>,
    pause: Option<PauseCondition>,
    pause_memory: PauseMemory,
}

/// Crash bundles: their settings and the last complete boundary to recover from.
#[derive(Debug)]
struct RecoveryState {
    config: RecoveryConfig,
    boundary: Boundary,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("sim", &self.sim)
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// A host around `sim`. The first snapshot is published right away, so
    /// readers never see an empty cell.
    pub fn new(mut sim: Sim, config: HostConfig) -> Result<Host, HostError> {
        config.check()?;
        let config_time_systems = config.time_systems;
        let snapshot = sim.snapshot();
        let hash = snapshot.hash();
        let publisher = Publisher::new(snapshot.clone(), hash);
        let reader = publisher.reader();
        let halted = Arc::new(AtomicBool::new(false));
        let kinds: BTreeSet<&'static str> = sim.command_registry().kinds().collect();
        let (sender, commands, gate) = queue(
            config.command_capacity,
            kinds,
            reader.clone(),
            Arc::clone(&halted),
        );
        let capacity = u32::try_from(config.command_capacity).unwrap_or(u32::MAX);
        let mut metrics = Metrics::new(capacity);
        if config.time_systems && sim.has_observer() {
            return Err(HostError::InvalidConfig(
                "the simulation already has an observer; set time_systems to false to keep it",
            ));
        }
        if config.time_systems {
            let timings = SystemTimings::new(SAMPLE_WINDOW);
            sim.set_observer(Box::new(timings.observer()));
            metrics = metrics.with_systems(timings);
        }
        metrics.prime_publication(&snapshot);
        let status = if config.speed.is_paused() {
            Status::Paused
        } else {
            Status::Running
        };
        let saves = Outcomes::default();
        let shared = Arc::new(Shared {
            metrics: ArcSwap::from_pointee(metrics.snapshot()),
            status: ArcSwap::from_pointee(status),
            speed: ArcSwap::from_pointee(config.speed),
            refusals: Mutex::new(VecDeque::new()),
            seek: Mutex::new(None),
            crash: Mutex::new(None),
            saves: Arc::clone(&saves),
            swaps: Mutex::new(VecDeque::new()),
        });
        let pacer = Pacer::new(
            config.speed,
            PacerLimits {
                max_ticks_per_frame: config.max_ticks_per_frame,
                max_catch_up_ticks: config.max_catch_up_ticks,
            },
        );
        tracing::info!(tick = sim.tick(), "host created");
        Ok(Host {
            sim,
            config,
            pacer,
            steps_pending: 0,
            commands,
            gate,
            publisher,
            metrics,
            view: HostView {
                sender,
                reader,
                shared: Arc::clone(&shared),
            },
            shared,
            halted,
            timed: config_time_systems,
            timeline: None,
            fault: FaultSlot::default(),
            context: None,
            recovery: None,
            autosave: None,
            saver: BackgroundSaver::new(saves),
            save_stall: None,
            mode: Mode::for_build(),
            swaps: SwapLog::default(),
            build_id: None,
            pause: None,
            pause_memory: PauseMemory::default(),
        })
    }

    /// The run mode. A host starts in the mode of the build ([`Mode::for_build`]:
    /// development with debug assertions, release without); [`Host::configure`]
    /// and [`Host::set_mode`] change it.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Sets the run mode. In [`Mode::Release`] the host refuses the development
    /// tools that can fail ([`Host::enable_timeline`], [`Host::configure`]);
    /// tools that were running keep running. Call [`Host::require_dev`] before
    /// [`Host::inject_fault`], which has no way to refuse.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// `Ok` in development mode; in release mode a [`ModeError`] naming `feature`.
    pub fn require_dev(&self, feature: &'static str) -> Result<(), ModeError> {
        self.mode.require_dev(feature)
    }

    /// Applies the parts of `config` that belong to a running host: the run
    /// mode, crash bundles, autosave, the timeline (switched on when asked for,
    /// never off) and the development tools of the simulation (set to exactly
    /// what `config` says). The pacing settings are those of [`Host::new`]
    /// ([`EngineConfig::host_config`]); call [`Host::set_save_context`] first.
    ///
    /// Directories come from `dirs`; `build` is named in crash bundle manifests.
    /// Nothing is switched on unless the whole of `config` can be applied: the
    /// mode and the save context are checked first. A failure while a feature is
    /// being set up (an autosave directory that cannot be made) leaves the ones
    /// before it on.
    ///
    /// # Errors
    ///
    /// [`HostError::DevOnly`] for a development tool in release mode;
    /// [`HostError::InvalidConfig`] when autosave or recovery is on and the host
    /// has no save context, or recovery is on and the host is halted;
    /// [`HostError::Persist`] and [`HostError::Timeline`] from setting them up.
    pub fn configure(
        &mut self,
        config: &EngineConfig,
        dirs: &UserDirs,
        build: &BuildId,
    ) -> Result<(), HostError> {
        config.check_mode()?;
        if (config.autosave.enabled || config.recovery.enabled) && self.context.is_none() {
            return Err(HostError::InvalidConfig(
                "autosave and recovery need a save context; call set_save_context first",
            ));
        }
        if config.recovery.enabled && self.is_halted() {
            return Err(HostError::InvalidConfig(
                "recovery cannot start on a halted host",
            ));
        }
        self.mode = config.mode;
        self.build_id = Some(build.to_string());
        self.swaps.policy = config.dev.replay_content;
        self.sim.set_attribution(config.dev.attribution);
        self.sim.set_causality(match config.dev.causality {
            0 => None,
            capacity => Some(usize::try_from(capacity).unwrap_or(usize::MAX)),
        });
        self.sim
            .set_cache_verification(config.dev.cache_verification_every);
        self.sim.set_shuffle(config.shuffle());
        if config.recovery.enabled {
            self.enable_recovery(config.recovery_config(dirs, build))?;
        }
        if config.autosave.enabled {
            self.enable_autosave(config.autosave_config(dirs))?;
        }
        if config.timeline.enabled {
            self.enable_timeline(config.timeline_config())?;
        }
        Ok(())
    }

    /// Starts a [`Timeline`] at the simulation's current state, replacing one
    /// that was running. From now on every tick is observed and
    /// [`Host::seek`] works back to the state this call found, and on from it.
    ///
    /// # Errors
    ///
    /// The configuration must be valid ([`TimelineError`]), and the host must be
    /// in development mode ([`HostError::DevOnly`]).
    pub fn enable_timeline(&mut self, config: TimelineConfig) -> Result<(), HostError> {
        self.mode.require_dev("the timeline")?;
        self.timeline = Some(Timeline::new(&self.sim, config)?);
        Ok(())
    }

    /// Sets or removes the rule the host pauses itself by (see [`pause`](crate::pause)).
    /// `memory` is what a host before this one remembered around the same simulation
    /// ([`Host::pause_memory`]), or empty for a simulation that is new to the caller. When the
    /// host runs and something waits that `memory` has not seen, it pauses at once, before
    /// another tick.
    pub fn set_pause_condition(&mut self, condition: Option<PauseCondition>, memory: PauseMemory) {
        self.pause = condition;
        let was_held = matches!(**self.shared.status.load(), Status::Held(_));
        self.pause_memory = if self.pause.is_some() {
            memory
        } else {
            PauseMemory::default()
        };
        if self.is_halted() {
            return;
        }
        match &self.pause_memory.hold {
            Some(hold) if self.pacer.speed().is_paused() => {
                self.set_status(Status::Held(hold.clone()));
            }
            _ => {
                self.pause_memory.hold = None;
                if was_held {
                    self.set_status(Status::Paused);
                }
            }
        }
        let running = !self.pacer.speed().is_paused();
        let new = self.look();
        if running {
            self.hold_for(new);
        }
    }

    /// What the host remembers of its [`PauseCondition`]; empty without one.
    pub fn pause_memory(&self) -> &PauseMemory {
        &self.pause_memory
    }

    /// Asks the pause condition what waits now, remembers it and returns what was not there at
    /// the last look. A condition that panics is removed.
    fn look(&mut self) -> Vec<u64> {
        let Some(condition) = &self.pause else {
            return Vec::new();
        };
        match catch_unwind(AssertUnwindSafe(|| condition.waiting(self.sim.world()))) {
            Ok(waiting) => {
                let new = waiting
                    .difference(&self.pause_memory.seen)
                    .copied()
                    .collect();
                self.pause_memory.seen = waiting;
                new
            }
            Err(payload) => {
                let message = panic_message(payload.as_ref());
                tracing::error!(%message, "the pause condition panicked and is removed");
                self.pause = None;
                Vec::new()
            }
        }
    }

    /// Pauses the host for `new`, when there is something in it. `true` when it did.
    fn hold_for(&mut self, new: Vec<u64>) -> bool {
        if new.is_empty() {
            return false;
        }
        let speed = self.pacer.speed();
        // A hold that is still in force keeps its speed to go back to, and its first tick.
        let hold = match self.pause_memory.hold.take() {
            Some(mut hold) => {
                hold.keys.extend(new);
                hold.keys.sort_unstable();
                hold.keys.dedup();
                hold
            }
            None => Hold {
                tick: self.sim.tick(),
                keys: new,
                resume: speed,
            },
        };
        tracing::info!(tick = self.sim.tick(), "the host pauses: something waits");
        self.pause_memory.hold = Some(hold.clone());
        self.steps_pending = 0;
        self.pacer.set_speed(Speed::Paused);
        self.shared.speed.store(Arc::new(Speed::Paused));
        self.set_status(Status::Held(hold));
        true
    }

    /// The timeline, when one is running.
    pub fn timeline(&self) -> Option<&Timeline> {
        self.timeline.as_ref()
    }

    /// Puts the simulation at `tick` (see [`Timeline::seek`]), pauses the host
    /// and publishes the state it reached. A halted host that seeks
    /// successfully runs again, paused. A failure that leaves the simulation
    /// part way along a replay halts the host.
    ///
    /// # Errors
    ///
    /// [`SeekError`]; `NoTimeline` when [`Host::enable_timeline`] was not called.
    pub fn seek(&mut self, tick: u64) -> Result<SeekReport, SeekError> {
        profiling::scope!("host::seek");
        let Some(timeline) = self.timeline.as_mut() else {
            return Err(SeekError::NoTimeline);
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| timeline.seek(&mut self.sim, tick)))
            .unwrap_or_else(|payload| Err(SeekError::Panicked(panic_message(payload.as_ref()))));
        match &outcome {
            Ok(report) => {
                tracing::info!(
                    from = report.from_tick,
                    to = report.to_tick,
                    replayed_ticks = report.replayed_ticks,
                    "seek complete"
                );
                self.halted.store(false, Ordering::Release);
                self.steps_pending = 0;
                self.pacer.set_speed(Speed::Paused);
                self.shared.speed.store(Arc::new(Speed::Paused));
                self.set_status(Status::Paused);
                // What waits at the tick reached is not news when the game runs on from it.
                self.pause_memory.hold = None;
                self.look();
                self.metrics.prime_publication(&self.sim.snapshot());
                self.publish();
                let tick = self.sim.tick();
                if let Some(autosave) = self.autosave.as_mut() {
                    autosave.next_tick = tick.saturating_add(autosave.config.interval_ticks);
                }
            }
            Err(error) if error.leaves_state_intact() => {}
            Err(error) => {
                let tick = self.sim.tick();
                tracing::error!(tick, %error, "seek failed part way; the host halts");
                self.halt(HaltReason::TickFailed {
                    tick,
                    message: error.to_string(),
                });
            }
        }
        outcome
    }

    /// The handle other threads use to submit commands and read results.
    pub fn view(&self) -> HostView {
        self.view.clone()
    }

    /// The simulation, read-only.
    pub fn sim(&self) -> &Sim {
        &self.sim
    }

    /// Consumes the host and returns the simulation, with its command and hash logs.
    ///
    /// The command queue is closed first (later submissions answer
    /// [`SubmitError::Closed`]) and every command accepted before that is handed
    /// to the simulation, which holds it for its tick boundary
    /// ([`Sim::pending_commands`]). Nothing a submitter was told was accepted is
    /// lost with the host.
    pub fn into_sim(mut self) -> Sim {
        self.gate.close();
        self.hand_over_commands();
        self.saver.wait();
        if self.timed {
            // The host's own timer goes; the simulation is handed back as it came.
            self.sim.take_observer();
        }
        self.sim
    }

    /// What the host is doing.
    pub fn status(&self) -> Status {
        (**self.shared.status.load()).clone()
    }

    /// The metrics, right now.
    pub fn metrics(&self) -> MetricsSnapshot {
        self.metrics.snapshot()
    }

    /// Sets the speed. A halted host stays halted.
    pub fn set_speed(&mut self, speed: Speed) {
        self.pause_memory.hold = None;
        self.pacer.set_speed(speed);
        self.shared.speed.store(Arc::new(speed));
        if !self.is_halted() {
            self.set_status(if speed.is_paused() {
                Status::Paused
            } else {
                Status::Running
            });
        }
    }

    /// Sets the speed as somebody asks for it who was last shown the hold `shown` (`None`: was
    /// shown none). That is [`Host::set_speed`], unless a hold is in force that they have not
    /// seen (of another tick or other keys): then the hold stands, and the host stays paused
    /// with `speed` as the one the hold goes back to. So a key pressed at a game that still
    /// looks as running cannot run past what the host stopped for.
    pub fn request_speed(&mut self, speed: Speed, shown: Option<&Hold>) {
        let unseen = self.pause_memory.hold.as_ref().is_some_and(|hold| {
            self.pacer.speed().is_paused() && !shown.is_some_and(|shown| hold.same_as(shown))
        });
        if !unseen || self.is_halted() {
            self.set_speed(speed);
            return;
        }
        if let Some(mut hold) = self.pause_memory.hold.take() {
            hold.resume = speed;
            self.pause_memory.hold = Some(hold.clone());
            // A `Session` may have stored the requested speed already.
            self.shared.speed.store(Arc::new(Speed::Paused));
            self.set_status(Status::Held(hold));
        }
    }

    /// Asks for `ticks` more ticks, whatever the speed; they run over the next
    /// frames, [`HostConfig::max_ticks_per_frame`] at a time.
    pub fn step(&mut self, ticks: u64) {
        if !self.is_halted() {
            self.steps_pending = self.steps_pending.saturating_add(ticks);
        }
    }

    /// Whether an error or a panic stopped the host.
    pub fn is_halted(&self) -> bool {
        self.halted.load(Ordering::Acquire)
    }

    /// Whether the next frame has work: ticks owed or requested.
    pub fn has_work(&self) -> bool {
        !self.is_halted() && (self.steps_pending > 0 || !self.pacer.speed().is_paused())
    }

    /// Schedules a failure: when the tick `plan` names is about to run, the host
    /// fails it on purpose (see [`FaultPlan`]). A development tool for testing
    /// what follows a halt; a later call replaces an earlier plan, and the plan
    /// is spent when it fires.
    pub fn inject_fault(&mut self, plan: FaultPlan) {
        self.fault.set(plan);
    }

    /// Drops a plan that has not fired.
    pub fn clear_fault(&mut self) {
        self.fault.clear();
    }

    /// The plan that has not fired yet.
    pub fn pending_fault(&self) -> Option<FaultPlan> {
        self.fault.pending()
    }

    /// Gives the host what it needs to write files: the identity of the game,
    /// the registry of its tables and the ceilings of a container. Saving,
    /// autosave and recovery need it; call it first, and again when the content
    /// changes (a new fingerprint).
    pub fn set_save_context(&mut self, context: SaveContext) {
        self.context = Some(Arc::new(context));
    }

    /// Switches crash bundles on (see [`recovery`](crate::recovery)): when a tick
    /// fails, the host writes the bundle of the failure into
    /// [`RecoveryConfig::directory`] and says so through
    /// [`HostView::take_crash_report`]. The host remembers the state it
    /// publishes from now on, as the point a bundle recovers to.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidConfig`] without a save context
    /// ([`Host::set_save_context`]) or on a halted host (it has no state to recover to).
    pub fn enable_recovery(&mut self, config: RecoveryConfig) -> Result<(), HostError> {
        if self.context.is_none() {
            return Err(HostError::InvalidConfig(
                "recovery needs a save context; call set_save_context first",
            ));
        }
        if self.is_halted() {
            return Err(HostError::InvalidConfig(
                "recovery cannot start on a halted host",
            ));
        }
        let snapshot = self.sim.snapshot();
        self.recovery = Some(RecoveryState {
            config,
            boundary: Boundary::of(&self.sim, snapshot),
        });
        Ok(())
    }

    /// Switches the autosave on (see [`autosave`](crate::autosave)): every
    /// [`AutosaveConfig::interval_ticks`] ticks a numbered file is written in the
    /// background, and only the newest [`AutosaveConfig::keep`] stay.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidConfig`] for a setting out of range or without a save
    /// context; [`HostError::Persist`] when the directory cannot be made.
    pub fn enable_autosave(&mut self, config: AutosaveConfig) -> Result<(), HostError> {
        if self.context.is_none() {
            return Err(HostError::InvalidConfig(
                "autosave needs a save context; call set_save_context first",
            ));
        }
        config.check().map_err(HostError::InvalidConfig)?;
        self.autosave = Some(AutosaveState::start(config, self.sim.tick())?);
        Ok(())
    }

    /// Saves the state the simulation is in now to `path`, on a thread of its own:
    /// the simulation runs on while the file is written, and the file holds the
    /// tick and hash of this moment. The result arrives through
    /// [`HostView::take_save_outcomes`].
    ///
    /// # Errors
    ///
    /// [`PersistError::InProgress`] while another background save runs,
    /// [`PersistError::Halted`] on a halted host (a stopped simulation is not
    /// saved), [`PersistError::NoContext`] without [`Host::set_save_context`].
    pub fn save_in_background(&mut self, path: impl Into<PathBuf>) -> Result<(), PersistError> {
        self.start_save(SaveKind::Manual, path.into(), None)
    }

    /// Whether a background save is running.
    pub fn is_saving(&self) -> bool {
        self.saver.is_busy()
    }

    /// Waits for the background save in flight, if any.
    pub fn wait_for_saves(&mut self) {
        self.saver.wait();
    }

    /// Holds every later background save at `stall` until it is released: a
    /// development tool for tests (see [`SaveStall`]).
    pub fn stall_saves(&mut self, stall: SaveStall) {
        self.save_stall = Some(stall);
    }

    /// Writes the save of a clean shutdown, `exit.prvs` in the autosave
    /// directory, and returns its path. It waits for a background save in flight
    /// and writes on the calling thread. Commands accepted but not yet at their
    /// tick boundary are not part of the world and are not in the file.
    ///
    /// # Errors
    ///
    /// [`PersistError::NotEnabled`] without [`Host::enable_autosave`],
    /// [`PersistError::Halted`] on a halted host.
    pub fn write_exit_save(&mut self) -> Result<PathBuf, PersistError> {
        if self.is_halted() {
            return Err(PersistError::Halted);
        }
        let directory = self
            .autosave
            .as_ref()
            .ok_or(PersistError::NotEnabled("autosave"))?
            .config
            .directory
            .clone();
        let context = self.context.clone().ok_or(PersistError::NoContext)?;
        self.saver.wait();
        let waiting = self.commands.len() + self.sim.pending_commands();
        if waiting > 0 {
            tracing::warn!(
                waiting,
                "commands still waiting for their tick are not in the exit save"
            );
        }
        let path = exit_save_path(&directory);
        let job = SaveJob {
            kind: SaveKind::Exit,
            snapshot: self.sim.snapshot(),
            resume: SimResume::of(&self.sim),
            context,
            path: path.clone(),
            rotate_to: None,
            stall: None,
        };
        job.write()?;
        Ok(path)
    }

    fn start_save(
        &mut self,
        kind: SaveKind,
        path: PathBuf,
        rotate_to: Option<usize>,
    ) -> Result<(), PersistError> {
        if self.is_halted() {
            return Err(PersistError::Halted);
        }
        let context = self.context.clone().ok_or(PersistError::NoContext)?;
        if self.saver.is_busy() {
            return Err(PersistError::InProgress);
        }
        let job = SaveJob {
            kind,
            snapshot: self.sim.snapshot(),
            resume: SimResume::of(&self.sim),
            context,
            path,
            rotate_to,
            stall: self.save_stall.clone(),
        };
        self.saver.start(job)
    }

    /// Starts an autosave when one is due. At a tick boundary, after the frame's
    /// ticks; never on a halted host.
    fn autosave_if_due(&mut self) {
        if self.is_halted() {
            return;
        }
        let tick = self.sim.tick();
        let Some(state) = self.autosave.as_ref() else {
            return;
        };
        if tick < state.next_tick {
            return;
        }
        let path = state
            .config
            .directory
            .join(autosave_file_name(state.next_number));
        let keep = state.config.keep;
        match self.start_save(SaveKind::Autosave, path.clone(), Some(keep)) {
            Ok(()) => {
                if let Some(state) = self.autosave.as_mut() {
                    state.next_number = state.next_number.saturating_add(1);
                    state.next_tick = tick.saturating_add(state.config.interval_ticks);
                }
            }
            // The thread is still writing the last one: ask again next frame.
            Err(PersistError::InProgress) => {}
            Err(error) => {
                tracing::error!(tick, %error, "an autosave could not start");
                if let Some(state) = self.autosave.as_mut() {
                    state.next_tick = tick.saturating_add(state.config.interval_ticks);
                }
                push_outcome(
                    &self.shared.saves,
                    SaveOutcome {
                        kind: SaveKind::Autosave,
                        path,
                        tick,
                        world_hash: self.sim.world().hash(),
                        result: Err(error),
                    },
                );
            }
        }
    }

    /// Records the bundle of a failed tick, when the host has recovery.
    fn record_crash(&mut self, reason: &HaltReason, backtrace: Option<&str>) {
        let (Some(recovery), Some(context)) = (self.recovery.as_ref(), self.context.as_ref())
        else {
            return;
        };
        let result = recovery::write_host_bundle(
            &recovery.config,
            context,
            &recovery.boundary,
            &self.sim,
            reason,
            backtrace,
            &self.metrics.snapshot(),
            self.swaps.bundles(),
        );
        if let Err(error) = &result {
            tracing::error!(%error, "the crash bundle could not be written");
        }
        *self
            .shared
            .crash
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(result);
    }

    /// Halts the host and writes the crash bundle.
    fn fail(&mut self, reason: HaltReason, backtrace: Option<String>) {
        self.halt(reason.clone());
        self.record_crash(&reason, backtrace.as_deref());
    }

    /// Runs one frame, `elapsed` after the previous one.
    pub fn frame(&mut self, elapsed: Duration) -> FrameReport {
        profiling::scope!("host::frame");
        let started = Stopwatch::start();
        let mut report = FrameReport::default();

        self.metrics
            .record_queue_depth(self.commands.len() + self.sim.pending_commands());
        self.hand_over_commands();

        if !self.is_halted() {
            report.dropped_ticks = self.pacer.advance(elapsed);
            self.run_ticks(&started, &mut report);
        }
        // A failed tick leaves the world half-applied, so a frame that halted
        // publishes nothing: readers keep the last complete tick boundary.
        if report.ticks_run > 0 && !self.is_halted() {
            self.publish();
            report.published = true;
            self.autosave_if_due();
        }
        self.metrics
            .record_frame(report.over_budget, report.dropped_ticks);
        self.shared.metrics.store(Arc::new(self.metrics.snapshot()));
        report
    }

    fn run_ticks(&mut self, started: &Stopwatch, report: &mut FrameReport) {
        let allowance = u64::from(self.config.max_ticks_per_frame);
        while u64::from(report.ticks_run) < allowance
            && (self.steps_pending > 0 || self.pacer.owed() > 0)
            && !self.is_halted()
        {
            if report.ticks_run > 0 && started.elapsed() >= self.config.frame_budget {
                report.over_budget = true;
                break;
            }
            if !self.run_one_tick() {
                break;
            }
            report.ticks_run += 1;
            if self.steps_pending > 0 {
                self.steps_pending -= 1;
            } else {
                self.pacer.consume(1);
            }
            let new = self.look();
            if self.hold_for(new) {
                break;
            }
        }
    }

    /// Runs one tick, catching a panic. `false` when the host halted.
    fn run_one_tick(&mut self) -> bool {
        profiling::scope!("sim::step");
        if let Some(timeline) = self.timeline.as_mut()
            && let Err(error) = timeline.before_tick(&mut self.sim)
        {
            let tick = self.sim.tick();
            tracing::error!(tick, %error, "the timeline could not feed a recorded command; the host halts");
            self.fail(
                HaltReason::TickFailed {
                    tick,
                    message: format!("the timeline could not feed a recorded command: {error}"),
                },
                None,
            );
            return false;
        }
        let fault = self.fault.take_for(self.sim.tick());
        let capture_backtrace = self
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.config.capture_backtrace);
        if capture_backtrace {
            recovery::arm_backtrace();
        }
        let timer = Stopwatch::start();
        let outcome = catch_unwind(AssertUnwindSafe(|| match fault {
            Some(plan) if plan.kind() == FaultKind::Panic => panic!("{}", plan.message()),
            Some(plan) => Err(plan.message()),
            None => self.sim.step().map_err(|error| error.to_string()),
        }));
        let took = timer.elapsed();
        let backtrace = if capture_backtrace {
            recovery::take_backtrace()
        } else {
            None
        };
        let tick = self.sim.tick();
        match outcome {
            Ok(Ok(report)) => {
                self.record_tick(&report, took);
                if let Some(timeline) = self.timeline.as_mut() {
                    timeline.observe(&self.sim);
                }
                true
            }
            Ok(Err(message)) => {
                tracing::error!(tick, %message, "tick failed; the host halts");
                self.fail(HaltReason::TickFailed { tick, message }, None);
                false
            }
            Err(payload) => {
                let message = panic_message(payload.as_ref());
                tracing::error!(tick, %message, "tick panicked; the host halts");
                self.fail(HaltReason::Panicked { tick, message }, backtrace);
                false
            }
        }
    }

    fn record_tick(&mut self, report: &TickReport, took: Duration) {
        self.metrics.record_tick(report, took);
    }

    fn halt(&mut self, reason: HaltReason) {
        self.halted.store(true, Ordering::Release);
        self.steps_pending = 0;
        self.pause_memory.hold = None;
        self.set_status(Status::Halted(reason));
    }

    fn set_status(&self, status: Status) {
        self.shared.status.store(Arc::new(status));
    }

    pub(crate) fn publish(&mut self) {
        profiling::scope!("host::publish");
        let snapshot = self.sim.snapshot();
        self.metrics.record_publication(&snapshot);
        if self.recovery.is_some() {
            let boundary = Boundary::of(&self.sim, snapshot.clone());
            if let Some(recovery) = self.recovery.as_mut() {
                recovery.boundary = boundary;
            }
        }
        let hash = snapshot.hash();
        let notifications = self.sim.drain_notifications();
        self.publisher.publish(snapshot, hash, notifications);
    }

    /// Moves the queued commands into the simulation, which queues them for its
    /// next tick boundary. At most one queue's worth per frame, so a producer
    /// that never stops cannot starve the ticks.
    fn hand_over_commands(&mut self) {
        let mut refused = 0u64;
        for _ in 0..self.config.command_capacity {
            let Ok(queued) = self.commands.try_recv() else {
                break;
            };
            let record = CommandRecord {
                tick: self.sim.tick(),
                issuer: queued.issuer,
                seq: queued.seq,
                kind: queued.kind.to_owned(),
                payload: queued.payload,
                // Ignored by `submit_record`; the real outcome is logged at the boundary.
                outcome: CommandOutcome::Applied,
            };
            match self.sim.submit_record(&record) {
                // A new command ends a rewound timeline's recorded history.
                Ok(_) => {
                    if let Some(timeline) = self.timeline.as_mut() {
                        timeline.fork(self.sim.tick());
                    }
                }
                Err(error) => {
                    refused += 1;
                    tracing::warn!(
                        issuer = record.issuer.0,
                        seq = record.seq,
                        kind = %record.kind,
                        %error,
                        "the simulation refused a queued command"
                    );
                    self.log_refusal(Refusal {
                        issuer: record.issuer,
                        seq: record.seq,
                        kind: record.kind,
                        error,
                    });
                }
            }
        }
        if refused > 0 {
            self.metrics.record_refusals(refused);
        }
    }

    fn log_refusal(&self, refusal: Refusal) {
        let mut log = self
            .shared
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while log.len() >= self.config.refusal_log_capacity.max(1) {
            log.pop_front();
        }
        log.push_back(refusal);
    }
}

pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic with a non-text payload".to_owned()
    }
}

/// A content swap on its way to the thread of a session.
struct SwapJob {
    request: SwapRequest,
    commit: Box<dyn FnOnce() -> Result<(), SwapError> + Send>,
}

impl std::fmt::Debug for SwapJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwapJob")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// A read-only look at the host, on its way to the thread of a session.
struct InspectJob(Box<dyn FnOnce(&Host) + Send>);

impl std::fmt::Debug for InspectJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InspectJob").finish_non_exhaustive()
    }
}

/// How long [`Session::inspect`] waits for the thread to get to a read. The thread answers between
/// frames, so this is far more than a frame; a long wait means the thread is stuck in a tick.
const INSPECT_WAIT: Duration = Duration::from_secs(5);

/// How many swap results are kept for [`HostView::take_swap_results`].
const SWAP_RESULTS_KEPT: usize = 32;

/// What a [`Session`] tells its thread.
#[derive(Debug)]
enum Control {
    SwapContent(SwapJob),
    SetSpeed(Speed),
    RequestSpeed(Speed, Option<Hold>),
    Step(u64),
    Seek(u64),
    Inspect(InspectJob),
    InjectFault(FaultPlan),
    PauseCondition(Option<PauseCondition>),
    Save(PathBuf),
    Stop { save_exit: bool },
}

/// What a stopped session hands back.
#[derive(Debug)]
pub struct Stopped {
    /// The simulation, with its logs.
    pub sim: Sim,
    /// What became of the exit save, when one was asked for
    /// ([`Session::exit`]).
    pub exit_save: Option<Result<PathBuf, PersistError>>,
    /// What the host remembered of its pause condition ([`Host::pause_memory`]), for a host
    /// that takes its place around the same simulation.
    pub pause: PauseMemory,
}

/// A [`Host`] on its own thread, paced by wall time.
///
/// Dropping a session stops its thread and discards the simulation; call
/// [`Session::stop`] to get the simulation back.
#[derive(Debug)]
pub struct Session {
    view: HostView,
    control: Sender<Control>,
    thread: Option<JoinHandle<Stopped>>,
}

impl Session {
    /// Starts a thread that runs `sim` under `config`.
    pub fn spawn(sim: Sim, config: HostConfig) -> Result<Session, HostError> {
        Session::spawn_host(Host::new(sim, config)?)
    }

    /// Starts a thread that runs `host`, set up beforehand (a timeline, say,
    /// with [`Host::enable_timeline`]).
    pub fn spawn_host(host: Host) -> Result<Session, HostError> {
        let view = host.view();
        let (control, inbox) = unbounded();
        let thread = std::thread::Builder::new()
            .name("parva-sim".to_owned())
            .spawn(move || run_thread(host, &inbox))
            .map_err(HostError::Spawn)?;
        Ok(Session {
            view,
            control,
            thread: Some(thread),
        })
    }

    /// The handle for submitting commands and reading results; clone it for
    /// other threads.
    pub fn view(&self) -> &HostView {
        &self.view
    }

    /// Pre-validates `command` and queues it for the next tick boundary.
    pub fn submit<C: Command>(
        &self,
        issuer: Issuer,
        seq: u64,
        command: C,
    ) -> Result<Receipt, SubmitError> {
        self.view.submit(issuer, seq, command)
    }

    /// The newest published state.
    pub fn latest(&self) -> Arc<Published> {
        self.view.latest()
    }

    /// The metrics of the last frame.
    pub fn metrics(&self) -> MetricsSnapshot {
        self.view.metrics()
    }

    /// What the session is doing.
    pub fn status(&self) -> Status {
        self.view.status()
    }

    /// Sets the speed.
    pub fn set_speed(&self, speed: Speed) -> Result<(), HostError> {
        // Stored before it is sent, so that the caller reads its own request at once and whatever
        // the thread stores, for this request or for a seek another thread queued, comes after:
        // the last word is what the host does.
        let before = self.view.shared.speed.swap(Arc::new(speed));
        self.control.send(Control::SetSpeed(speed)).map_err(|_| {
            self.view.shared.speed.store(before);
            HostError::Closed
        })
    }

    /// Sets the speed as somebody asks for it who was last shown the hold `shown`; a hold they
    /// have not seen stands (see [`Host::request_speed`]). What [`HostView::speed`] reads right
    /// after is the request, or still paused when such a hold is in force already.
    ///
    /// # Errors
    ///
    /// [`HostError::Closed`] when the thread is gone.
    pub fn request_speed(&self, speed: Speed, shown: Option<Hold>) -> Result<(), HostError> {
        let unseen = matches!(
            &**self.view.shared.status.load(),
            Status::Held(hold) if !shown.as_ref().is_some_and(|shown| hold.same_as(shown))
        ) && self.view.shared.speed.load().is_paused();
        let before = if unseen {
            None
        } else {
            Some(self.view.shared.speed.swap(Arc::new(speed)))
        };
        self.control
            .send(Control::RequestSpeed(speed, shown))
            .map_err(|_| {
                if let Some(before) = before {
                    self.view.shared.speed.store(before);
                }
                HostError::Closed
            })
    }

    /// Pauses: no ticks run on their own.
    pub fn pause(&self) -> Result<(), HostError> {
        self.set_speed(Speed::Paused)
    }

    /// Runs `ticks` more ticks whatever the speed, a few per frame.
    pub fn step(&self, ticks: u64) -> Result<(), HostError> {
        self.control
            .send(Control::Step(ticks))
            .map_err(|_| HostError::Closed)
    }

    /// Seeks the simulation to `tick` (see [`Host::seek`]), pausing it. The
    /// request returns at once; [`HostView::take_seek_result`] says what came
    /// of it.
    pub fn seek(&self, tick: u64) -> Result<(), HostError> {
        self.control
            .send(Control::Seek(tick))
            .map_err(|_| HostError::Closed)
    }

    /// Reads the running host without stopping it: `read` runs on the session's thread, between two
    /// frames, with a shared reference to the [`Host`], and what it returns comes back here. This
    /// is how a tool looks at what only the simulation holds (its command log, causality log and
    /// write attribution through [`Host::sim`], the timeline through [`Host::timeline`]).
    ///
    /// The read cannot change anything: it gets `&Host`, so the simulation, the queue, the logs and
    /// the world hash are as they were, the session does not restart and no command is sent. It does
    /// take the thread's time while it runs (no tick runs meanwhile) and this call waits for it, so
    /// ask for anything large on demand, and never wait like this once per rendered frame
    /// ([`Session::post_read`] does not wait).
    ///
    /// # Errors
    ///
    /// [`HostError::Closed`] when the thread is gone; [`HostError::Inspect`] when it did not get to
    /// the read in time or `read` panicked (the session carries on).
    pub fn inspect<R: Send + 'static>(
        &self,
        read: impl FnOnce(&Host) -> R + Send + 'static,
    ) -> Result<R, HostError> {
        let (reply, answer) = bounded(1);
        self.post_read(move |host| {
            let outcome = catch_unwind(AssertUnwindSafe(|| read(host)))
                .map_err(|p| panic_message(p.as_ref()));
            // The asker may have given up waiting; nobody needs the answer then.
            let _ = reply.send(outcome);
        })?;
        match answer.recv_timeout(INSPECT_WAIT) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(message)) => Err(HostError::Inspect(format!("the read panicked: {message}"))),
            Err(RecvTimeoutError::Timeout) => Err(HostError::Inspect(format!(
                "the simulation thread did not answer within {} s",
                INSPECT_WAIT.as_secs()
            ))),
            Err(RecvTimeoutError::Disconnected) => Err(HostError::Closed),
        }
    }

    /// Queues `read` for the session's thread and returns at once: [`Session::inspect`] without
    /// the wait, for a caller that must not block (a render thread, while a tick or a seek takes
    /// long). `read` runs between two frames with a shared reference to the [`Host`] and sends
    /// what it finds through a channel it captured.
    ///
    /// A read that panics is caught and logged, and the session carries on. `read` is dropped
    /// without having sent anything then, and also when the session stops before it got to it, so
    /// a receiver sees its channel disconnect.
    ///
    /// # Errors
    ///
    /// [`HostError::Closed`] when the thread is gone.
    pub fn post_read(&self, read: impl FnOnce(&Host) + Send + 'static) -> Result<(), HostError> {
        let job = InspectJob(Box::new(move |host| {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| read(host))) {
                let message = panic_message(payload.as_ref());
                tracing::warn!(%message, "a read of the host panicked");
            }
        }));
        self.control
            .send(Control::Inspect(job))
            .map_err(|_| HostError::Closed)
    }

    /// Swaps content in the session's host (see [`Host::swap_content`]). The
    /// request returns at once; the swap happens at the next tick boundary the
    /// thread reaches and [`HostView::take_swap_results`] says what came of it.
    pub fn swap_content(
        &self,
        live: Arc<parva_content::LiveContent>,
        pending: crate::swap::PendingSwap,
    ) -> Result<(), HostError> {
        let (request, prepared) = pending.into_parts();
        self.swap_content_with(request, move || {
            live.commit(prepared)?;
            Ok(())
        })
    }

    /// As [`Session::swap_content`], for a game that keeps its content somewhere
    /// else: `commit` makes it current (see [`Host::swap_content_with`]).
    pub fn swap_content_with(
        &self,
        request: SwapRequest,
        commit: impl FnOnce() -> Result<(), SwapError> + Send + 'static,
    ) -> Result<(), HostError> {
        self.control
            .send(Control::SwapContent(SwapJob {
                request,
                commit: Box::new(commit),
            }))
            .map_err(|_| HostError::Closed)
    }

    /// Sets or removes the pause condition of the session's host (see
    /// [`Host::set_pause_condition`]), forgetting what an earlier one had seen. A host that is to
    /// remember is set up with [`Host::set_pause_condition`] before [`Session::spawn_host`].
    ///
    /// # Errors
    ///
    /// [`HostError::Closed`] when the thread is gone.
    pub fn set_pause_condition(&self, condition: Option<PauseCondition>) -> Result<(), HostError> {
        self.control
            .send(Control::PauseCondition(condition))
            .map_err(|_| HostError::Closed)
    }

    /// Schedules a failure in the session's host (see [`Host::inject_fault`]).
    pub fn inject_fault(&self, plan: FaultPlan) -> Result<(), HostError> {
        self.control
            .send(Control::InjectFault(plan))
            .map_err(|_| HostError::Closed)
    }

    /// Saves the simulation to `path` in the background (see
    /// [`Host::save_in_background`]). The request returns at once;
    /// [`HostView::take_save_outcomes`] says what came of it, a refusal (a save
    /// already running, a halted host) included.
    pub fn save_in_background(&self, path: impl Into<PathBuf>) -> Result<(), HostError> {
        self.control
            .send(Control::Save(path.into()))
            .map_err(|_| HostError::Closed)
    }

    /// Whether the session's thread has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the simulation, with its logs.
    ///
    /// The command queue is closed first and every command accepted before that
    /// waits in the returned simulation for its tick boundary; a submission after
    /// the close answers [`SubmitError::Closed`] (see [`Host::into_sim`]).
    pub fn stop(self) -> Result<Sim, HostError> {
        self.finish(false).map(|stopped| stopped.sim)
    }

    /// Stops the thread as [`Session::stop`] does, and returns with the simulation what a host
    /// that goes on with it has to know ([`Stopped::pause`]).
    ///
    /// # Errors
    ///
    /// As [`Session::stop`].
    pub fn stop_for_restart(self) -> Result<Stopped, HostError> {
        self.finish(false)
    }

    /// Stops the thread as [`Session::stop`] does, after it has written the exit
    /// save ([`Host::write_exit_save`]): the way a game closes cleanly. The
    /// result of the save is in [`Stopped::exit_save`]; a failed save does not
    /// keep the session from stopping.
    pub fn exit(self) -> Result<Stopped, HostError> {
        self.finish(true)
    }

    fn finish(mut self, save_exit: bool) -> Result<Stopped, HostError> {
        let thread = self.thread.take().ok_or(HostError::Closed)?;
        // A dead thread has dropped its inbox; the join below reports why.
        let _ = self.control.send(Control::Stop { save_exit });
        thread.join().map_err(|_| HostError::ThreadPanicked)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.control.send(Control::Stop { save_exit: false });
            let _ = thread.join();
        }
    }
}

fn run_thread(mut host: Host, inbox: &Receiver<Control>) -> Stopped {
    let mut clock = Stopwatch::start();
    let save_exit = 'frames: loop {
        let wait = if host.has_work() {
            host.config.frame_interval
        } else {
            IDLE_WAIT
        };
        match inbox.recv_timeout(wait) {
            Ok(message) => {
                if let Flow::Stop { save_exit } = apply(&mut host, message) {
                    break 'frames save_exit;
                }
                while let Ok(message) = inbox.try_recv() {
                    if let Flow::Stop { save_exit } = apply(&mut host, message) {
                        break 'frames save_exit;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break 'frames false,
        }
        let elapsed = clock.lap();
        host.frame(elapsed);
    };
    tracing::info!(tick = host.sim().tick(), "session stopped");
    let exit_save = save_exit.then(|| host.write_exit_save());
    if let Some(Err(error)) = &exit_save {
        tracing::error!(%error, "the exit save failed");
    }
    let pause = host.pause_memory().clone();
    Stopped {
        sim: host.into_sim(),
        exit_save,
        pause,
    }
}

/// What a control message means for the thread.
enum Flow {
    Continue,
    Stop { save_exit: bool },
}

/// Applies a control message.
fn apply(host: &mut Host, message: Control) -> Flow {
    match message {
        Control::SetSpeed(speed) => host.set_speed(speed),
        Control::RequestSpeed(speed, shown) => host.request_speed(speed, shown.as_ref()),
        Control::Step(ticks) => host.step(ticks),
        Control::Seek(tick) => {
            let outcome = host.seek(tick);
            *host
                .shared
                .seek
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        }
        Control::Inspect(job) => (job.0)(&*host),
        Control::InjectFault(plan) => host.inject_fault(plan),
        Control::PauseCondition(condition) => {
            host.set_pause_condition(condition, PauseMemory::default());
        }
        Control::SwapContent(job) => {
            let outcome = host.swap_content_with(job.request, job.commit);
            if let Err(error) = &outcome {
                tracing::warn!(code = error.code(), %error, "a content swap was refused");
            }
            let mut results = host
                .shared
                .swaps
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while results.len() >= SWAP_RESULTS_KEPT {
                results.pop_front();
            }
            results.push_back(outcome);
        }
        Control::Save(path) => {
            if let Err(error) = host.save_in_background(path.clone()) {
                push_outcome(
                    &host.shared.saves,
                    SaveOutcome {
                        kind: SaveKind::Manual,
                        path,
                        tick: host.sim.tick(),
                        world_hash: host.sim.world().hash(),
                        result: Err(error),
                    },
                );
            }
        }
        Control::Stop { save_exit } => return Flow::Stop { save_exit },
    }
    Flow::Continue
}
