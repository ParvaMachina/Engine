//! Snapshot publication.
//!
//! The simulation thread publishes a [`Published`] after the ticks of a frame;
//! any number of readers (a UI, an AI, the command pre-validator) call
//! [`SnapshotReader::latest`] and get the newest one without ever blocking the
//! simulation. A snapshot is a pointer copy of the world, so a slow reader only
//! keeps old chunks alive; the simulation does not wait for it (ADR-008).

use std::sync::Arc;

use arc_swap::ArcSwap;
use parva_sim::{Notification, NotificationBatch, Snapshot};

/// One published state of the world.
#[derive(Clone, Debug)]
pub struct Published {
    /// The state, at a tick boundary.
    pub snapshot: Snapshot,
    /// The tick the world is at (ticks completed).
    pub tick: u64,
    /// The world hash at that tick.
    pub hash: u64,
    /// Number of publications before this one; readers use it to tell whether
    /// anything new arrived.
    pub sequence: u64,
    /// The notifications the simulation raised since the previous publication,
    /// oldest first. They are not state: they are in no hash and no save, and
    /// only this publication carries them, so a reader that skips one misses its
    /// notifications (compare [`sequence`](Published::sequence) to tell).
    pub notifications: Vec<Notification>,
    /// Notifications dropped (oldest first) because more were raised since the
    /// previous publication than the simulation keeps
    /// ([`SimConfig::max_notifications`](parva_sim::SimConfig::max_notifications)).
    pub dropped_notifications: u64,
}

/// The writing end, owned by the host loop.
#[derive(Debug)]
pub(crate) struct Publisher {
    cell: Arc<ArcSwap<Published>>,
    next_sequence: u64,
}

impl Publisher {
    pub(crate) fn new(first: Snapshot, hash: u64) -> Publisher {
        let tick = first.tick();
        Publisher {
            cell: Arc::new(ArcSwap::from_pointee(Published {
                snapshot: first,
                tick,
                hash,
                sequence: 0,
                notifications: Vec::new(),
                dropped_notifications: 0,
            })),
            next_sequence: 1,
        }
    }

    pub(crate) fn reader(&self) -> SnapshotReader {
        SnapshotReader {
            cell: Arc::clone(&self.cell),
        }
    }

    pub(crate) fn publish(&mut self, snapshot: Snapshot, hash: u64, batch: NotificationBatch) {
        let tick = snapshot.tick();
        self.cell.store(Arc::new(Published {
            snapshot,
            tick,
            hash,
            sequence: self.next_sequence,
            notifications: batch.items,
            dropped_notifications: batch.dropped,
        }));
        self.next_sequence += 1;
    }
}

/// The reading end. Cheap to clone, free to share between threads.
#[derive(Clone, Debug)]
pub struct SnapshotReader {
    cell: Arc<ArcSwap<Published>>,
}

impl SnapshotReader {
    /// The newest published state.
    pub fn latest(&self) -> Arc<Published> {
        self.cell.load_full()
    }
}
