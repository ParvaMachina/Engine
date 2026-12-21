//! The command queue between submitters and the simulation thread.
//!
//! Any thread that holds a [`CommandSender`] can submit a command. The sender
//! does what can be done without touching the simulation:
//!
//! 1. refuses a command type the simulation does not know
//!    ([`SubmitError::UnregisteredKind`]);
//! 2. **pre-validates** it against the latest published snapshot and returns the
//!    [`Denial`] with its explanation ([`SubmitError::Denied`]), so a UI can say
//!    why a button is disabled (ADR-011);
//! 3. puts the command's canonical bytes on a bounded queue, or answers
//!    [`SubmitError::Busy`] when the queue is full. A command is never dropped
//!    silently: it is either queued or refused with a reason.
//!
//! The authoritative validation still happens at the tick boundary, against the
//! state of that moment. What the simulation refuses *after* accepting the bytes
//! (a duplicate `(issuer, seq)`, a stale sequence number, its own queue being
//! full) cannot be returned to the submitter, which has long returned; those end
//! up in the host's refusal log ([`Refusal`]).
//!
//! # Closing
//!
//! When a host stops (a session restarted around its simulation, say), the
//! queue is closed first, through a gate every submission passes: from then on a submission
//! answers [`SubmitError::Closed`], and the host hands everything accepted
//! before the close to the simulation. The gate makes "accepted" and "will be
//! handed over" the same set: no submission can slip onto the queue after the
//! host has looked at it for the last time.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parva_sim::{Command, Denial, DynCommand, Issuer, Snapshot, SubmitError as SimSubmitError};

use crate::publish::SnapshotReader;

/// Why a submission was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    /// Pre-validation against the latest snapshot refused the command.
    #[error(transparent)]
    Denied(#[from] Denial),
    /// The queue is full; try again after the next frame.
    #[error("the command queue is full")]
    Busy,
    /// The simulation has no command of this kind.
    #[error("command kind `{0}` is not registered")]
    UnregisteredKind(String),
    /// The simulation stopped after an error or a panic; it takes no commands.
    #[error("the simulation is halted")]
    Halted,
    /// The host is gone.
    #[error("the host is shut down")]
    Closed,
}

/// Receipt of an accepted submission. It says the command is on the queue, not
/// that it will apply: the tick boundary decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// Who issued it.
    pub issuer: Issuer,
    /// The issuer's sequence number.
    pub seq: u64,
}

/// A command the simulation refused after the host accepted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// Who issued it.
    pub issuer: Issuer,
    /// The issuer's sequence number.
    pub seq: u64,
    /// The command's kind.
    pub kind: String,
    /// Why the simulation refused it.
    pub error: SimSubmitError,
}

/// A command on its way to the simulation: its kind and canonical bytes.
#[derive(Debug)]
pub(crate) struct QueuedCommand {
    pub(crate) issuer: Issuer,
    pub(crate) seq: u64,
    pub(crate) kind: &'static str,
    pub(crate) payload: Vec<u8>,
}

/// Whether the queue still takes submissions. Submitters hold it shared while
/// they check and send; closing takes it exclusively, so once [`Gate::close`]
/// returns, no submission is in flight and none will start.
#[derive(Clone, Debug, Default)]
pub(crate) struct Gate(Arc<RwLock<bool>>);

impl Gate {
    /// Refuses every later submission, after waiting for the ones in flight.
    pub(crate) fn close(&self) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = true;
    }
}

/// The submitting end of the queue. Cheap to clone; shared by every thread
/// that issues commands.
#[derive(Clone, Debug)]
pub struct CommandSender {
    tx: Sender<QueuedCommand>,
    kinds: Arc<BTreeSet<&'static str>>,
    reader: SnapshotReader,
    halted: Arc<AtomicBool>,
    gate: Gate,
}

impl CommandSender {
    /// Checks `command` against the latest published snapshot without queueing
    /// it: what a UI calls to disable a button and explain why.
    pub fn can_submit<C: Command>(&self, issuer: Issuer, command: &C) -> Result<(), SubmitError> {
        self.check_kind::<C>()?;
        self.check_state(issuer, command, &self.reader.latest().snapshot)
    }

    /// Pre-validates `command` and queues it for the next tick boundary.
    pub fn submit<C: Command>(
        &self,
        issuer: Issuer,
        seq: u64,
        command: C,
    ) -> Result<Receipt, SubmitError> {
        self.check_kind::<C>()?;
        if self.halted.load(Ordering::Acquire) {
            return Err(SubmitError::Halted);
        }
        self.check_state(issuer, &command, &self.reader.latest().snapshot)?;
        let queued = QueuedCommand {
            issuer,
            seq,
            kind: C::KIND,
            payload: DynCommand::dyn_payload(&command),
        };
        // Held across the send: see [`Gate`].
        let closed = self.gate.0.read().unwrap_or_else(PoisonError::into_inner);
        if *closed {
            return Err(SubmitError::Closed);
        }
        let sent = self.tx.try_send(queued);
        drop(closed);
        match sent {
            Ok(()) => Ok(Receipt { issuer, seq }),
            Err(TrySendError::Full(_)) => Err(SubmitError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(SubmitError::Closed),
        }
    }

    /// Commands waiting on the queue.
    pub fn depth(&self) -> usize {
        self.tx.len()
    }

    /// Most commands the queue holds.
    pub fn capacity(&self) -> usize {
        self.tx.capacity().unwrap_or(usize::MAX)
    }

    fn check_kind<C: Command>(&self) -> Result<(), SubmitError> {
        if self.kinds.contains(C::KIND) {
            Ok(())
        } else {
            Err(SubmitError::UnregisteredKind(C::KIND.to_owned()))
        }
    }

    fn check_state<C: Command>(
        &self,
        issuer: Issuer,
        command: &C,
        snapshot: &Snapshot,
    ) -> Result<(), SubmitError> {
        command
            .validate(snapshot, issuer)
            .map_err(SubmitError::Denied)
    }
}

/// Builds the queue: the sender side, the receiving side the host loop drains
/// and the gate that closes the sender side.
pub(crate) fn queue(
    capacity: usize,
    kinds: BTreeSet<&'static str>,
    reader: SnapshotReader,
    halted: Arc<AtomicBool>,
) -> (CommandSender, Receiver<QueuedCommand>, Gate) {
    let (tx, rx) = bounded(capacity);
    let gate = Gate::default();
    (
        CommandSender {
            tx,
            kinds: Arc::new(kinds),
            reader,
            halted,
            gate: gate.clone(),
        },
        rx,
        gate,
    )
}
