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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use arc_swap::ArcSwap;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use parva_sim::{Command, CommandOutcome, CommandRecord, Issuer, Sim, TickReport};

use crate::metrics::{Metrics, MetricsSnapshot, SAMPLE_WINDOW, Stopwatch, SystemTimings};
use crate::publish::{Published, Publisher, SnapshotReader};
use crate::queue::{CommandSender, QueuedCommand, Receipt, Refusal, SubmitError, queue};
use crate::speed::{MAX_TICKS_PER_SECOND, Pacer, PacerLimits, Speed};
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
    refusals: Mutex<VecDeque<Refusal>>,
    /// What the last [`Session::seek`] came to, until somebody takes it.
    seek: Mutex<Option<Result<SeekReport, SeekError>>>,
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

    /// Takes what the last [`Session::seek`] came to (`None` while it has not
    /// finished, or when there was none).
    pub fn take_seek_result(&self) -> Option<Result<SeekReport, SeekError>> {
        self.shared
            .seek
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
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
    sim: Sim,
    config: HostConfig,
    pacer: Pacer,
    steps_pending: u64,
    commands: Receiver<QueuedCommand>,
    publisher: Publisher,
    metrics: Metrics,
    shared: Arc<Shared>,
    halted: Arc<AtomicBool>,
    view: HostView,
    /// Whether the simulation's observer is this host's own.
    timed: bool,
    timeline: Option<Timeline>,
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
        let (sender, commands) = queue(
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
        let shared = Arc::new(Shared {
            metrics: ArcSwap::from_pointee(metrics.snapshot()),
            status: ArcSwap::from_pointee(status),
            refusals: Mutex::new(VecDeque::new()),
            seek: Mutex::new(None),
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
        })
    }

    /// Starts a [`Timeline`] at the simulation's current state, replacing one
    /// that was running. From now on every tick is observed and
    /// [`Host::seek`] works back to the state this call found, and on from it.
    ///
    /// # Errors
    ///
    /// The configuration must be valid ([`TimelineError`]).
    pub fn enable_timeline(&mut self, config: TimelineConfig) -> Result<(), HostError> {
        self.timeline = Some(Timeline::new(&self.sim, config)?);
        Ok(())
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
                self.set_status(Status::Paused);
                self.metrics.prime_publication(&self.sim.snapshot());
                self.publish();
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
    pub fn into_sim(mut self) -> Sim {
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
        self.pacer.set_speed(speed);
        if !self.is_halted() {
            self.set_status(if speed.is_paused() {
                Status::Paused
            } else {
                Status::Running
            });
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
            self.halt(HaltReason::TickFailed {
                tick,
                message: format!("the timeline could not feed a recorded command: {error}"),
            });
            return false;
        }
        let timer = Stopwatch::start();
        let outcome = catch_unwind(AssertUnwindSafe(|| self.sim.step()));
        let took = timer.elapsed();
        let tick = self.sim.tick();
        match outcome {
            Ok(Ok(report)) => {
                self.record_tick(&report, took);
                if let Some(timeline) = self.timeline.as_mut() {
                    timeline.observe(&self.sim);
                }
                true
            }
            Ok(Err(error)) => {
                tracing::error!(tick, %error, "tick failed; the host halts");
                self.halt(HaltReason::TickFailed {
                    tick,
                    message: error.to_string(),
                });
                false
            }
            Err(payload) => {
                let message = panic_message(payload.as_ref());
                tracing::error!(tick, %message, "tick panicked; the host halts");
                self.halt(HaltReason::Panicked { tick, message });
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
        self.set_status(Status::Halted(reason));
    }

    fn set_status(&self, status: Status) {
        self.shared.status.store(Arc::new(status));
    }

    fn publish(&mut self) {
        profiling::scope!("host::publish");
        let snapshot = self.sim.snapshot();
        self.metrics.record_publication(&snapshot);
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

/// What a [`Session`] tells its thread.
#[derive(Debug)]
enum Control {
    SetSpeed(Speed),
    Step(u64),
    Seek(u64),
    Stop,
}

/// A [`Host`] on its own thread, paced by wall time.
///
/// Dropping a session stops its thread and discards the simulation; call
/// [`Session::stop`] to get the simulation back.
#[derive(Debug)]
pub struct Session {
    view: HostView,
    control: Sender<Control>,
    thread: Option<JoinHandle<Sim>>,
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
        self.control
            .send(Control::SetSpeed(speed))
            .map_err(|_| HostError::Closed)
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

    /// Whether the session's thread has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the simulation, with its logs.
    pub fn stop(mut self) -> Result<Sim, HostError> {
        let thread = self.thread.take().ok_or(HostError::Closed)?;
        // A dead thread has dropped its inbox; the join below reports why.
        let _ = self.control.send(Control::Stop);
        thread.join().map_err(|_| HostError::ThreadPanicked)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.control.send(Control::Stop);
            let _ = thread.join();
        }
    }
}

fn run_thread(mut host: Host, inbox: &Receiver<Control>) -> Sim {
    let mut clock = Stopwatch::start();
    'frames: loop {
        let wait = if host.has_work() {
            host.config.frame_interval
        } else {
            IDLE_WAIT
        };
        match inbox.recv_timeout(wait) {
            Ok(message) => {
                if !apply(&mut host, message) {
                    break 'frames;
                }
                while let Ok(message) = inbox.try_recv() {
                    if !apply(&mut host, message) {
                        break 'frames;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break 'frames,
        }
        let elapsed = clock.lap();
        host.frame(elapsed);
    }
    tracing::info!(tick = host.sim().tick(), "session stopped");
    host.into_sim()
}

/// Applies a control message; `false` to stop.
fn apply(host: &mut Host, message: Control) -> bool {
    match message {
        Control::SetSpeed(speed) => host.set_speed(speed),
        Control::Step(ticks) => host.step(ticks),
        Control::Seek(tick) => {
            let outcome = host.seek(tick);
            *host
                .shared
                .seek
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        }
        Control::Stop => return false,
    }
    true
}
