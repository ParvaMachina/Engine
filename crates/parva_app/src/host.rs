//! The simulation as the client holds it: a [`Session`] that can be stopped and restarted.
//!
//! The frame loop reads published snapshots and submits commands through [`HostHandle::view`];
//! nothing else touches the simulation while it runs. Saving and loading need the simulation
//! itself, so the handle can stop the session, lend the [`Sim`] to a closure and start a session
//! again ([`HostHandle::swap`], [`HostHandle::replace`]). Every restart raises
//! [`HostHandle::generation`], which is how a module notices that its cached view of the world is
//! from before the swap.

use std::sync::Arc;

use parva_host::{
    HostConfig, HostError, HostView, MetricsSnapshot, Published, Session, Speed, Status,
};
use parva_sim::Sim;

use crate::AppError;

/// A running simulation session and what the client needs to restart it.
pub struct HostHandle {
    session: Option<Session>,
    view: HostView,
    config: HostConfig,
    generation: u64,
}

impl HostHandle {
    /// Starts a session around `sim` under `config`.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is invalid or the thread cannot start.
    pub fn spawn(sim: Sim, config: HostConfig) -> Result<HostHandle, AppError> {
        let session = Session::spawn(sim, config.clone())?;
        let view = session.view().clone();
        Ok(HostHandle {
            session: Some(session),
            view,
            config,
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

    /// The speed the session runs at.
    pub fn speed(&self) -> Speed {
        self.config.speed
    }

    /// Whether the session is running (it is not after a failed swap).
    pub fn is_alive(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.is_finished())
    }

    /// Sets the speed.
    ///
    /// # Errors
    ///
    /// Fails when the session is gone.
    pub fn set_speed(&mut self, speed: Speed) -> Result<(), AppError> {
        let session = self.session.as_ref().ok_or(HostError::Closed)?;
        session.set_speed(speed)?;
        self.config.speed = speed;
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
        let mut sim = session.stop()?;
        let result = f(&mut sim);
        self.restart(sim)?;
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
        self.restart(sim)
    }

    fn restart(&mut self, sim: Sim) -> Result<(), AppError> {
        let session = Session::spawn(sim, self.config.clone())?;
        self.view = session.view().clone();
        self.session = Some(session);
        self.generation += 1;
        Ok(())
    }
}
