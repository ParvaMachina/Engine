//! Hash-addressed build cache (ADR-017).
//!
//! Loading content is parsing, merging and validating text. When the text has
//! not changed, none of that needs to run again: a successful build stores its
//! merged, validated definitions under the *source fingerprint* of the input
//! (all layer files, the registered kinds' schemas and the rule schema), and the
//! next build with the same fingerprint reads them back instead of parsing.
//! Reference resolution and expression compilation still run on every load; they
//! are cheap and produce `Program` values that are not stored.
//!
//! An entry is trusted only as far as the local cache directory is: it carries
//! the content fingerprint of what it stores and a mismatch (truncation, bit
//! rot) makes it a miss, but anyone who can write the cache directory can write a
//! consistent forgery. Point it at a directory only the user owns.
//!
//! The same module holds [`DbCache`], an in-process cache of compiled
//! [`ContentDb`]s by content fingerprint, so a replay can get back to the content
//! it was recorded against after a reload. [`LiveContent`](crate::LiveContent)
//! owns one as the history of the databases that were in use.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use crate::db::ContentDb;
use crate::fingerprint::Fingerprint;

/// A cache operation failed. Build caches are an optimisation: a failure becomes
/// a warning and the build runs uncached.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("build cache: {0}")]
pub struct CacheError(pub String);

/// Where serialized builds are kept.
pub trait BuildStore: Send + Sync {
    /// The entry stored under `key`, if any. `limit` is the largest entry the
    /// caller will accept; a larger one is an error.
    ///
    /// # Errors
    ///
    /// Fails on an unreadable or oversized entry.
    fn get(&self, key: &Fingerprint, limit: u64) -> Result<Option<Vec<u8>>, CacheError>;

    /// Stores `bytes` under `key`, replacing an earlier entry.
    ///
    /// # Errors
    ///
    /// Fails if the entry cannot be written.
    fn put(&self, key: &Fingerprint, bytes: &[u8]) -> Result<(), CacheError>;
}

/// A cache in memory.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<Fingerprint, Vec<u8>>>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The keys of all entries, in order.
    pub fn keys(&self) -> Vec<Fingerprint> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect()
    }
}

impl BuildStore for MemoryStore {
    fn get(&self, key: &Fingerprint, limit: u64) -> Result<Option<Vec<u8>>, CacheError> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.get(key) {
            Some(bytes) if bytes.len() as u64 > limit => Err(CacheError(format!(
                "entry {key} is larger than {limit} bytes"
            ))),
            other => Ok(other.cloned()),
        }
    }

    fn put(&self, key: &Fingerprint, bytes: &[u8]) -> Result<(), CacheError> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(*key, bytes.to_vec());
        Ok(())
    }
}

/// A cache in a directory: one file `<fingerprint>.pcc` per entry, written to a
/// temporary name and renamed into place so a crash never leaves a torn entry.
#[derive(Clone, Debug)]
pub struct DiskStore {
    dir: PathBuf,
}

impl DiskStore {
    /// A store in `dir` (created on first write).
    pub fn new(dir: impl Into<PathBuf>) -> DiskStore {
        DiskStore { dir: dir.into() }
    }

    fn path(&self, key: &Fingerprint) -> PathBuf {
        self.dir.join(format!("{}.pcc", key.to_hex()))
    }
}

impl BuildStore for DiskStore {
    fn get(&self, key: &Fingerprint, limit: u64) -> Result<Option<Vec<u8>>, CacheError> {
        let path = self.path(key);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(CacheError(format!("{}: {error}", path.display()))),
        };
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| CacheError(format!("{}: {error}", path.display())))?;
        if bytes.len() as u64 > limit {
            return Err(CacheError(format!(
                "{} is larger than {limit} bytes",
                path.display()
            )));
        }
        Ok(Some(bytes))
    }

    fn put(&self, key: &Fingerprint, bytes: &[u8]) -> Result<(), CacheError> {
        let fail = |error: std::io::Error| CacheError(format!("{}: {error}", self.dir.display()));
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        let target = self.path(key);
        let temporary = self
            .dir
            .join(format!("{}.{}.tmp", key.to_hex(), std::process::id()));
        std::fs::write(&temporary, bytes).map_err(fail)?;
        std::fs::rename(&temporary, &target).map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            fail(error)
        })
    }
}

/// An in-process cache of compiled databases by content fingerprint.
///
/// Holds at most `capacity` databases; inserting beyond that drops the oldest.
#[derive(Debug)]
pub struct DbCache {
    capacity: usize,
    entries: Mutex<Vec<Arc<ContentDb>>>,
}

impl DbCache {
    /// A cache of up to `capacity` databases (at least one).
    pub fn new(capacity: usize) -> DbCache {
        DbCache {
            capacity: capacity.max(1),
            entries: Mutex::new(Vec::new()),
        }
    }

    /// The cached database with this content fingerprint.
    pub fn get(&self, fingerprint: &Fingerprint) -> Option<Arc<ContentDb>> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|db| db.fingerprint() == *fingerprint)
            .cloned()
    }

    /// Adds a database (or returns the equal one already cached).
    pub fn insert(&self, db: ContentDb) -> Arc<ContentDb> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = entries
            .iter()
            .find(|cached| cached.fingerprint() == db.fingerprint())
        {
            return Arc::clone(existing);
        }
        let db = Arc::new(db);
        entries.push(Arc::clone(&db));
        if entries.len() > self.capacity {
            entries.remove(0);
        }
        db
    }

    /// Number of cached databases.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
