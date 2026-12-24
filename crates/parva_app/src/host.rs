//! The simulation as the client holds it: a [`Session`] that can be stopped and restarted.
//!
//! The frame loop reads published snapshots and submits commands through [`HostHandle::view`];
//! nothing else touches the simulation while it runs. Saving and loading need the simulation
//! itself, so the handle can stop the session, lend the [`Sim`] to a closure and start a session
//! again ([`HostHandle::swap`], [`HostHandle::replace`]). Every restart raises
//! [`HostHandle::generation`], which is how a module notices that its cached view of the world is
//! from before the swap.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use parva_host::{
    Hold, Host, HostConfig, HostError, HostView, MetricsSnapshot, PauseCondition, PauseMemory,
    Published, Session, Speed, Status, TimelineConfig, TimelineStats,
};
use parva_sim::Sim;

use crate::AppError;

/// A running simulation session and what the client needs to restart it.
pub struct HostHandle {
    session: Option<Session>,
    view: HostView,
    config: HostConfig,
    timeline: Option<TimelineConfig>,
    pause: Option<PauseCondition>,
    generation: u64,
}

impl HostHandle {
    /// Starts a session around `sim` under `config`.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is invalid or the thread cannot start.
    pub fn spawn(sim: Sim, config: HostConfig) -> Result<HostHandle, AppError> {
        HostHandle::spawn_with_timeline(sim, config, None)
    }

    /// Starts a session around `sim` under `config`, with a timeline that keeps keyframes of the
    /// world and the commands that ran when `timeline` is `Some` (a development tool: the host
    /// must be in development mode). [`HostHandle::seek`] works on a session that has one.
    ///
    /// A restart of the session ([`HostHandle::swap`], [`HostHandle::replace`]) starts a new
    /// timeline at the tick it finds: after a content swap there is no seeking to before it.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is invalid, the timeline cannot start (release mode, a bad
    /// interval) or the thread cannot start.
    pub fn spawn_with_timeline(
        sim: Sim,
        config: HostConfig,
        timeline: Option<TimelineConfig>,
    ) -> Result<HostHandle, AppError> {
        let session = start(sim, &config, timeline, None, PauseMemory::default())?;
        let view = session.view().clone();
        Ok(HostHandle {
            session: Some(session),
            view,
            config,
            timeline,
            pause: None,
            generation: 0,
        })
    }

    /// The handle for submitting commands and reading snapshots, metrics and status.
    pub fn view(&self) -> &HostView {
        &self.view
    }

    /// The newest published state.
    pub fn latest(&self) -> Arc<Published> {
        self.view.latest()
    }

    /// The metrics of the last host frame.
    pub fn metrics(&self) -> MetricsSnapshot {
        self.view.metrics()
    }

    /// What the host is doing.
    pub fn status(&self) -> Status {
        self.view.status()
    }

    /// How many times the session was restarted. A cached view of the world is stale when this
    /// differs from the value it was taken at.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The speed the session is set to ([`HostView::speed`]): the last one asked for, or
    /// [`Speed::Paused`] once a seek has landed or the host has held itself. A restart of the
    /// session keeps it.
    pub fn speed(&self) -> Speed {
        self.view.speed()
    }

    /// Whether the session is running (it is not after a failed swap).
    pub fn is_alive(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.is_finished())
    }

    /// Reads the running host without stopping it: `read` runs on the simulation's thread between
    /// two frames and gets a shared reference to the [`Host`], so it can look at the command log,
    /// the causality log, the write attribution ([`Host::sim`]) and the timeline
    /// ([`Host::timeline`]) and change none of them. The session does not restart, and
    /// [`HostHandle::generation`] stays. See [`Session::inspect`] for what it costs.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone or does not answer.
    pub fn inspect<R: Send + 'static>(
        &self,
        read: impl FnOnce(&Host) -> R + Send + 'static,
    ) -> Result<R, AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        Ok(session.inspect(read)?)
    }

    /// [`HostHandle::inspect`] without the wait: queues `read` for the simulation's thread and
    /// returns the channel its result arrives on, to be polled with `try_recv` (the render thread
    /// must not wait out a slow tick or a seek). The channel disconnects without a result when
    /// `read` panicked or the session stopped before it got to it.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn inspect_later<R: Send + 'static>(
        &self,
        read: impl FnOnce(&Host) -> R + Send + 'static,
    ) -> Result<Receiver<R>, AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        let (reply, answer) = mpsc::channel();
        session.post_read(move |host| {
            // The asker may have dropped the receiver; nobody needs the answer then.
            let _ = reply.send(read(host));
        })?;
        Ok(answer)
    }

    /// What the session's timeline holds: its totals and the ticks that have a keyframe, ascending.
    /// `None` when the session records no timeline ([`HostHandle::spawn_with_timeline`]).
    ///
    /// # Errors
    ///
    /// Fails when the session is gone or does not answer.
    pub fn timeline_info(&self) -> Result<Option<(TimelineStats, Vec<u64>)>, AppError> {
        self.inspect(|host| {
            host.timeline()
                .map(|timeline| (timeline.stats(), timeline.keyframe_ticks().collect()))
        })
    }

    /// Asks the host to seek the simulation to `tick` and returns at once; what came of it is in
    /// [`HostView::take_seek_result`].
    ///
    /// A seek is a host operation, not a command: it puts the simulation at that tick, **drops the
    /// commands that wait for a tick boundary**, **pauses** the host and publishes the state it
    /// reached. Running on from a tick behind the newest one re-lives the recorded history until a
    /// new command forks it.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn seek(&self, tick: u64) -> Result<(), AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.seek(tick)?;
        Ok(())
    }

    /// Sets the speed.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn set_speed(&mut self, speed: Speed) -> Result<(), AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.set_speed(speed)?;
        Ok(())
    }

    /// Sets the speed as the player asks for it, who was last shown the hold `shown`; a hold
    /// they have not seen stands ([`Host::request_speed`]).
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn request_speed(&mut self, speed: Speed, shown: Option<Hold>) -> Result<(), AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.request_speed(speed, shown)?;
        Ok(())
    }

    /// Runs `ticks` more ticks whatever the speed.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn step(&self, ticks: u64) -> Result<(), AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.step(ticks)?;
        Ok(())
    }

    /// Sets or removes the rule by which the host pauses itself when something new waits in the
    /// world ([`parva_host::pause`]). It stays across restarts of the session:
    /// [`HostHandle::swap`] also keeps what the host had seen and a hold in force, and
    /// [`HostHandle::replace`] starts over, so that a loaded game pauses for what waits in it.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn set_pause_condition(
        &mut self,
        condition: Option<PauseCondition>,
    ) -> Result<(), AppError> {
        self.pause.clone_from(&condition);
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.set_pause_condition(condition)?;
        Ok(())
    }

    /// Stops the session, lends the simulation to `f`, and starts a session around the same
    /// simulation at the speed it had.
    ///
    /// No accepted command is lost: stopping the session closes its queue and hands every
    /// command accepted before that to the simulation, which keeps it for its next tick
    /// boundary (`Sim::pending_commands`; the new session runs it). A sender that still holds
    /// the old session's view gets `SubmitError::Closed` from then on and must take the new
    /// view ([`HostHandle::view`]); [`HostHandle::generation`] says when that happened.
    ///
    /// # Errors
    ///
    /// Fails when the session cannot be stopped (its thread died) or cannot be restarted. The
    /// handle is then dead: [`HostHandle::is_alive`] is false.
    pub fn swap<R>(&mut self, f: impl FnOnce(&mut Sim) -> R) -> Result<R, AppError> {
        let session = self.session.take().ok_or(HostError::Closed)?;
        let stopped = session.stop_for_restart()?;
        let mut sim = stopped.sim;
        let result = f(&mut sim);
        self.restart(sim, stopped.pause)?;
        Ok(result)
    }

    /// Replaces the simulation by `sim` (a loaded game) and starts it at the current speed.
    ///
    /// # Errors
    ///
    /// Fails when the old session cannot be stopped or the new one cannot start.
    pub fn replace(&mut self, sim: Sim) -> Result<(), AppError> {
        if let Some(session) = self.session.take() {
            // The old simulation is discarded; a thread that died has nothing to give back.
            let _ = session.stop();
        }
        self.restart(sim, PauseMemory::default())
    }

    fn restart(&mut self, sim: Sim, memory: PauseMemory) -> Result<(), AppError> {
        // The old thread has applied everything that was asked of it before it stopped, so this is
        // the speed it ended at: paused after a seek or a hold.
        self.config.speed = self.view.speed();
        let session = start(sim, &self.config, self.timeline, self.pause.clone(), memory)?;
        self.view = session.view().clone();
        self.session = Some(session);
        self.generation += 1;
        Ok(())
    }
}

/// A session around `sim`, with a timeline and a pause condition when they are asked for.
fn start(
    sim: Sim,
    config: &HostConfig,
    timeline: Option<TimelineConfig>,
    pause: Option<PauseCondition>,
    memory: PauseMemory,
) -> Result<Session, HostError> {
    let mut host = Host::new(sim, config.clone())?;
    if let Some(timeline) = timeline {
        host.enable_timeline(timeline)?;
    }
    if pause.is_some() {
        host.set_pause_condition(pause, memory);
    }
    Session::spawn_host(host)
}
