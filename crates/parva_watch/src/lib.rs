//! Polling file watcher for development-mode reload.
//!
//! The watcher walks a set of roots on a fixed interval and reports a file as changed once its
//! length and modification time have stayed the same for one further interval, so an editor's
//! save-and-rename noise is reported once. It uses the standard library only, behaves the same
//! on every operating system and works on bind mounts where file system events are lost.
//!
//! This crate sits outside the simulation layers on purpose: it reads wall-clock file times,
//! which must never reach deterministic code, so `cargo xtask check-layers` rejects any layer
//! 0-3 crate that depends on it. The layer 4 crates wire it to shader, UI and content reload.
//!
//! # Using it
//!
//! [`Poller::poll`] does one pass on the calling thread and returns what changed;
//! [`Poller::spawn`] runs the passes on a background thread every [`Poller::interval`] and hands
//! the changes over a bounded channel (dropping the [`Watcher`] stops the thread). The first pass only records the starting state, so a
//! watcher never reports the files that were already there.
//!
//! ```no_run
//! use std::time::Duration;
//! use parva_watch::Poller;
//!
//! let watcher = Poller::new(["shaders"], Duration::from_millis(250)).spawn()?;
//! while let Ok(batch) = watcher.recv() {
//!     for change in batch {
//!         println!("{:?}: {}", change.kind, change.path.display());
//!     }
//! }
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # Rules
//!
//! * A file is reported when two consecutive passes saw the same `(length, modification time)`
//!   and that pair differs from the one last reported. A file that changes on every pass is not
//!   reported until it rests. The detection limit is the file system's time resolution: a
//!   rewrite that keeps the length and lands in the same timestamp tick goes unseen.
//! * Symbolic links are not followed, so the walk never leaves a root.
//! * A root that does not exist (or vanishes) gives one [`ChangeKind::RootMissing`] and the
//!   watcher keeps going; when it comes back its files are reported as [`ChangeKind::Created`].
//! * A path that cannot be read is skipped and reported once as [`ChangeKind::Unreadable`]
//!   (again only after it became readable and failed again).
//! * With a slow consumer the changes of several passes merge into one batch instead of
//!   piling up; nothing is lost, and a file created and removed in between disappears.
//!
//! The directory depth is limited to [`MAX_DEPTH`] and the number of tracked files to
//! [`MAX_FILES`]; the walk stops descending past either and reports the path once as
//! [`ChangeKind::Unreadable`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TrySendError};
use std::time::{Duration, SystemTime};

/// Deepest directory nesting the walk follows below a root.
pub const MAX_DEPTH: usize = 32;

/// Most files tracked at once, summed over all roots.
pub const MAX_FILES: usize = 200_000;

/// What happened to a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// The file appeared (and has been stable for one pass).
    Created,
    /// The file's length or modification time changed (and has been stable for one pass).
    Modified,
    /// The file is gone.
    Removed,
    /// A watched root does not exist. Reported once when it goes missing.
    RootMissing,
    /// The path could not be read, or the walk limits were reached there. Reported once.
    Unreadable,
}

/// One reported change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The path, as the walk built it from the root.
    pub path: PathBuf,
    /// What happened.
    pub kind: ChangeKind,
}

/// What the file system said about a file: the pair the watcher compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

/// The watcher's memory of one file.
#[derive(Clone, Copy, Debug)]
struct Tracked {
    /// The stamp of the latest pass.
    seen: Stamp,
    /// The stamp last handed out (`None`: not reported yet, or part of the starting state).
    reported: Option<Stamp>,
}

/// A polling watcher. See the [crate documentation](crate).
#[derive(Debug)]
pub struct Poller {
    roots: Vec<PathBuf>,
    interval: Duration,
    files: BTreeMap<PathBuf, Tracked>,
    /// Whether each root existed on the last pass (`None` before the first pass).
    root_present: BTreeMap<PathBuf, bool>,
    /// Paths currently reported as unreadable, so each is reported once.
    unreadable: BTreeSet<PathBuf>,
    started: bool,
}

impl Poller {
    /// A watcher over `roots` (files or directories). `interval` is the pause between passes
    /// of [`Poller::spawn`]; [`Poller::poll`] ignores it.
    pub fn new<I, P>(roots: I, interval: Duration) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            roots: roots.into_iter().map(Into::into).collect(),
            interval,
            files: BTreeMap::new(),
            root_present: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            started: false,
        }
    }

    /// The pause between passes of [`Poller::spawn`].
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The watched roots.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Number of files currently tracked.
    pub fn tracked_files(&self) -> usize {
        self.files.len()
    }

    /// One pass over every root. The first call records the starting state and reports only
    /// missing roots; later calls report changes in path order.
    pub fn poll(&mut self) -> Vec<Change> {
        let baseline = !self.started;
        self.started = true;
        let mut found: BTreeMap<PathBuf, Stamp> = BTreeMap::new();
        let mut changes = Vec::new();
        let mut unreadable_now: BTreeSet<PathBuf> = BTreeSet::new();
        let mut missing_roots: Vec<PathBuf> = Vec::new();

        for root in &self.roots {
            let mut walk = Walk {
                found: &mut found,
                unreadable: &mut unreadable_now,
            };
            match fs::symlink_metadata(root) {
                Ok(meta) if meta.is_dir() => walk.directory(root, 0),
                Ok(meta) if meta.is_file() => walk.file(root, &meta),
                // A symbolic link or special file as a root: nothing to watch below it.
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing_roots.push(root.clone());
                }
                Err(_) => {
                    walk.unreadable.insert(root.clone());
                }
            }
        }

        // Roots that went missing or came back.
        for root in &self.roots {
            let present = !missing_roots.contains(root);
            let before = self.root_present.insert(root.clone(), present);
            if !present && before != Some(false) {
                changes.push(Change {
                    path: root.clone(),
                    kind: ChangeKind::RootMissing,
                });
            }
        }
        // The files of a missing root vanish without one `Removed` each: the root says it all.
        if !missing_roots.is_empty() {
            self.files
                .retain(|path, _| !missing_roots.iter().any(|root| path.starts_with(root)));
        }

        // Paths that cannot be read: reported once, and kept out of the removal logic below.
        for path in &unreadable_now {
            if self.unreadable.insert(path.clone()) && !baseline {
                changes.push(Change {
                    path: path.clone(),
                    kind: ChangeKind::Unreadable,
                });
            }
        }
        self.unreadable.retain(|path| unreadable_now.contains(path));

        // Files that were there and are not any more. A file below a path the walk could not
        // read is not "gone": the walk could not look.
        let gone: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|path| {
                !found.contains_key(*path)
                    && !unreadable_now
                        .iter()
                        .any(|blocked| path.starts_with(blocked))
            })
            .cloned()
            .collect();

        for (path, stamp) in found {
            match self.files.get_mut(&path) {
                None => {
                    // The starting state counts as already reported.
                    let reported = baseline.then_some(stamp);
                    self.files.insert(
                        path,
                        Tracked {
                            seen: stamp,
                            reported,
                        },
                    );
                }
                Some(tracked) => {
                    if tracked.seen != stamp {
                        tracked.seen = stamp;
                    } else if tracked.reported != Some(stamp) {
                        let kind = if tracked.reported.is_some() {
                            ChangeKind::Modified
                        } else {
                            ChangeKind::Created
                        };
                        tracked.reported = Some(stamp);
                        changes.push(Change { path, kind });
                    }
                }
            }
        }
        for path in gone {
            if let Some(tracked) = self.files.remove(&path)
                && tracked.reported.is_some()
            {
                changes.push(Change {
                    path,
                    kind: ChangeKind::Removed,
                });
            }
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes
    }

    /// Runs [`Poller::poll`] on a background thread every [`Poller::interval`] and sends the
    /// non-empty results over a channel of capacity one. Changes the consumer has not taken
    /// yet merge into the next batch. Dropping the returned [`Watcher`] stops the thread.
    ///
    /// # Errors
    ///
    /// The operating system could not start the thread.
    pub fn spawn(self) -> std::io::Result<Watcher> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (stop, stopped) = mpsc::channel::<()>();
        let mut poller = self;
        std::thread::Builder::new()
            .name("parva_watch".to_owned())
            .spawn(move || {
                let mut pending: BTreeMap<PathBuf, ChangeKind> = BTreeMap::new();
                loop {
                    for change in poller.poll() {
                        merge(&mut pending, change);
                    }
                    if !pending.is_empty() {
                        let batch: Vec<Change> = pending
                            .iter()
                            .map(|(path, kind)| Change {
                                path: path.clone(),
                                kind: *kind,
                            })
                            .collect();
                        match sender.try_send(batch) {
                            Ok(()) => pending.clear(),
                            // The consumer is behind: keep merging.
                            Err(TrySendError::Full(_)) => {}
                            Err(TrySendError::Disconnected(_)) => return,
                        }
                    }
                    // Sleeps one interval, or ends at once when the `Watcher` is dropped.
                    if !matches!(
                        stopped.recv_timeout(poller.interval),
                        Err(RecvTimeoutError::Timeout)
                    ) {
                        return;
                    }
                }
            })?;
        Ok(Watcher {
            receiver,
            _stop: stop,
        })
    }
}

/// The receiving end of [`Poller::spawn`]. Dropping it stops the watcher thread.
#[derive(Debug)]
pub struct Watcher {
    receiver: Receiver<Vec<Change>>,
    /// Dropped with the watcher; the thread sees the disconnect and ends.
    _stop: mpsc::Sender<()>,
}

impl Watcher {
    /// Waits for the next batch of changes. Fails only when the thread has ended.
    pub fn recv(&self) -> Result<Vec<Change>, mpsc::RecvError> {
        self.receiver.recv()
    }

    /// The next batch if one is waiting.
    pub fn try_recv(&self) -> Result<Vec<Change>, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }

    /// Waits up to `timeout` for the next batch.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Change>, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }
}

/// Folds `new` into what is already pending for the same path.
fn merge(pending: &mut BTreeMap<PathBuf, ChangeKind>, new: Change) {
    use ChangeKind::{Created, Modified, Removed};
    let Some(old) = pending.get(&new.path).copied() else {
        pending.insert(new.path, new.kind);
        return;
    };
    let merged = match (old, new.kind) {
        // Appeared and changed again: still new to the consumer.
        (Created, Modified) => Some(Created),
        // Appeared and vanished before anyone looked.
        (Created, Removed) => None,
        // Changed and vanished.
        (Modified, Removed) => Some(Removed),
        // Vanished and came back: the consumer last saw the old file.
        (Removed, Created) => Some(Modified),
        (_, kind) => Some(kind),
    };
    match merged {
        Some(kind) => {
            pending.insert(new.path, kind);
        }
        None => {
            pending.remove(&new.path);
        }
    }
}

/// One pass over a directory tree.
struct Walk<'a> {
    found: &'a mut BTreeMap<PathBuf, Stamp>,
    unreadable: &'a mut BTreeSet<PathBuf>,
}

impl Walk<'_> {
    fn directory(&mut self, dir: &Path, depth: usize) {
        if depth >= MAX_DEPTH {
            self.unreadable.insert(dir.to_path_buf());
            return;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                self.unreadable.insert(dir.to_path_buf());
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.unreadable.insert(dir.to_path_buf());
                continue;
            };
            let path = entry.path();
            // `DirEntry::metadata` does not follow symbolic links.
            let Ok(meta) = entry.metadata() else {
                self.unreadable.insert(path);
                continue;
            };
            if meta.is_dir() {
                self.directory(&path, depth + 1);
            } else if meta.is_file() {
                self.file(&path, &meta);
            }
        }
    }

    fn file(&mut self, path: &Path, meta: &fs::Metadata) {
        if self.found.len() >= MAX_FILES {
            self.unreadable.insert(path.to_path_buf());
            return;
        }
        self.found.insert(
            path.to_path_buf(),
            Stamp {
                len: meta.len(),
                modified: meta.modified().ok(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(kinds: &[ChangeKind]) -> Option<ChangeKind> {
        let mut pending = BTreeMap::new();
        for kind in kinds {
            merge(
                &mut pending,
                Change {
                    path: PathBuf::from("f"),
                    kind: *kind,
                },
            );
        }
        pending.get(Path::new("f")).copied()
    }

    #[test]
    fn batches_merge_by_what_the_consumer_last_saw() {
        use ChangeKind::{Created, Modified, Removed};
        assert_eq!(fold(&[Created, Modified]), Some(Created));
        assert_eq!(fold(&[Created, Removed]), None);
        assert_eq!(fold(&[Modified, Modified]), Some(Modified));
        assert_eq!(fold(&[Modified, Removed]), Some(Removed));
        assert_eq!(fold(&[Removed, Created]), Some(Modified));
        assert_eq!(fold(&[Created, Modified, Removed]), None);
    }
}
